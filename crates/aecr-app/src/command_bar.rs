//! Rhino-style deterministic command-line parser and executor for the `aecr-app` workbench.

use std::path::PathBuf;

use aecr_ai::AiToolCall;
use aecr_sync::CdeState;

use crate::ai_bridge::{list_mcp_tools, run_ai_boq_summary, run_ai_tool_call, run_ai_tool_json};
use crate::error::AppError;
use crate::io::{
    SheetExportFormat, export_bbs_csv, export_bcf3_file, export_boq_csv, export_boq_xlsx,
    export_dossier_pdf, export_ifc_file, export_saf_file, export_sheet_file, export_sld_svg_file,
    import_ifc_file, open_project_store, save_project_store,
};
use crate::live_mcp::live_studio_mcp_tools;
use crate::state::{AppState, WorkspaceRole};

const DEFAULT_WALL_THICKNESS_M: f64 = 0.2;

const HELP_TEXT: &str = "Commands: help | undo | redo | fit | section | verify | \
role <arch|struct|civil|mep|qs|codes> | level <name> <elev_m> | \
box <name> <x,y,z> <dx,dy,dz> | cyl <name> <x,y,z> <r> <h> | \
wall <name> <x0,y0> <x1,y1> <h> [t] | delete | \
borrow | release | promote <shared|published> [waiver] | sync-url <url> | \
ai-tools | mcp-tools | ai-failing | ai-boq | ai-endpoint <url> [model] | ai <json> | \
save <path> | open <path> | export-ifc <path> | import-ifc <path> | \
export-svg <path> | export-pdf <path> | export-dxf <path> | export-boq <path> | \
export-xlsx <path> | export-dossier <path> | export-bbs <path> | export-saf <path> | \
export-sld <path> | clash-run | export-bcf <path>";

/// Parsed workbench command emitted by [`parse_command_line`].
#[derive(Debug, Clone, PartialEq)]
pub enum ParsedCommand {
    /// Display command syntax help.
    Help,
    /// Undo the latest committed Command Bus transaction.
    Undo,
    /// Redo the most recently undone Command Bus transaction.
    Redo,
    /// Fit the orbit camera to active scene bounds.
    Fit,
    /// Toggle the 6-face section clipping box.
    Section,
    /// Run live Tier 2 multi-physics verification (`femr`/`electr`/`mepr`).
    Verify,
    /// Switch the active [`WorkspaceRole`].
    Role(WorkspaceRole),
    /// Author a new `Level` datum node.
    Level {
        /// Level display name.
        name: String,
        /// Level elevation in meters.
        elevation_m: f64,
    },
    /// Author a new `BoxSolid` node.
    Box {
        /// Solid name.
        name: String,
        /// Box origin `[x, y, z]` in meters.
        origin: [f64; 3],
        /// Box extents `[dx, dy, dz]` in meters.
        size: [f64; 3],
    },
    /// Author a new vertical `CylinderSolid` node.
    Cylinder {
        /// Solid name.
        name: String,
        /// Base center `[x, y, z]` in meters.
        origin: [f64; 3],
        /// Cylinder radius in meters.
        radius: f64,
        /// Cylinder height in meters.
        height: f64,
    },
    /// Author a new parametric wall anchored to the lowest level datum.
    Wall {
        /// Wall name / identifier.
        name: String,
        /// Centerline start `[x, y]` in meters.
        start: [f64; 2],
        /// Centerline end `[x, y]` in meters.
        end: [f64; 2],
        /// Wall height in meters.
        height_m: f64,
        /// Wall thickness in meters.
        thickness_m: f64,
    },
    /// Delete the currently selected PIG nodes.
    Delete,
    /// Acquire ISO 19650 workset borrow locks on currently selected nodes.
    Borrow,
    /// Release ISO 19650 workset borrow locks on selected nodes (or all owned locks).
    Release,
    /// Promote the ISO 19650 CDE container to `target`, optionally recording a waiver reason.
    Promote {
        /// Target ISO 19650 lifecycle state (`Shared`, `Published`, or `Archived`).
        target: CdeState,
        /// Optional signed waiver justification for `WIP -> Shared`.
        waiver: Option<String>,
    },
    /// Configure the remote `aecr-sync` HTTP synchronization server base URL.
    SyncUrl(String),
    /// List canonical Sovereign AI MCP tool names.
    AiTools,
    /// List live open-session Studio MCP tools (session controls + canonical `aecr-ai` tools).
    McpTools,
    /// Query failing verification checks through the Sovereign AI MCP router.
    AiFailing,
    /// Query the live 5D BOQ summary through the Sovereign AI bridge.
    AiBoq,
    /// Configure the Sovereign AI (`blazr` / OpenAI-compatible) endpoint URL and optional model.
    AiEndpoint {
        /// Base URL of the OpenAI-compatible API (for example, `http://127.0.0.1:8080/v1`).
        base_url: String,
        /// Optional model name override.
        model: Option<String>,
    },
    /// Execute a raw JSON-encoded [`AiToolCall`] through the Sovereign AI MCP router.
    AiJson(String),
    /// Save the active project to an `.aecr` store file.
    Save(PathBuf),
    /// Open an `.aecr` project store file, replacing the active workbench state.
    Open(PathBuf),
    /// Export the active PIG graph to an IFC4.3 STEP file.
    ExportIfc(PathBuf),
    /// Import an IFC4 / IFC4.3 STEP file into the active Command Bus.
    ImportIfc(PathBuf),
    /// Export a 2D plan sheet as SVG.
    ExportSvg(PathBuf),
    /// Export a 2D plan sheet as PDF/A-2b.
    ExportPdf(PathBuf),
    /// Export a 2D plan sheet as AutoCAD DXF R2000.
    ExportDxf(PathBuf),
    /// Export the live 5D Bill of Quantities as RFC 4180 CSV.
    ExportBoq(PathBuf),
    /// Export the live 5D Bill of Quantities as a multi-sheet OOXML `.xlsx` workbook.
    ExportXlsx(PathBuf),
    /// Export the engineering calculation dossier as ISO 19005-2 PDF/A-2b.
    ExportDossier(PathBuf),
    /// Export the BS 8666:2020 Bar Bending Schedule as RFC 4180 CSV.
    ExportBbs(PathBuf),
    /// Export the structural analytical model as SAF 2.x JSON.
    ExportSaf(PathBuf),
    /// Export the electrical distribution Single-Line Diagram as IEC 60617 SVG.
    ExportSld(PathBuf),
    /// Run 3D multi-discipline clash detection and revision reconciliation.
    ClashRun,
    /// Export tracked clashes as a buildingSMART BCF 3.0 `.bcfzip` archive.
    ExportBcf(PathBuf),
}

/// Parses a single Rhino-style command bar string into a [`ParsedCommand`].
pub fn parse_command_line(input: &str) -> Result<ParsedCommand, AppError> {
    let trimmed = input.trim();
    if let Some(raw_json) = strip_raw_verb(trimmed, "ai") {
        let payload = raw_json.trim();
        if payload.is_empty() {
            return Err(AppError::InvalidInput("usage: ai <json>".to_owned()));
        }
        return Ok(ParsedCommand::AiJson(payload.to_owned()));
    }

    let tokens = tokenize(input)?;
    let Some((verb, args)) = tokens.split_first() else {
        return Err(AppError::InvalidInput(
            "empty command; type 'help' for available commands".to_owned(),
        ));
    };

    match verb.to_ascii_lowercase().as_str() {
        "help" | "?" => {
            expect_args::<0>(verb, args)?;
            Ok(ParsedCommand::Help)
        }
        "undo" => {
            expect_args::<0>(verb, args)?;
            Ok(ParsedCommand::Undo)
        }
        "redo" => {
            expect_args::<0>(verb, args)?;
            Ok(ParsedCommand::Redo)
        }
        "fit" => {
            expect_args::<0>(verb, args)?;
            Ok(ParsedCommand::Fit)
        }
        "section" => {
            expect_args::<0>(verb, args)?;
            Ok(ParsedCommand::Section)
        }
        "verify" => {
            expect_args::<0>(verb, args)?;
            Ok(ParsedCommand::Verify)
        }
        "delete" | "del" => {
            expect_args::<0>(verb, args)?;
            Ok(ParsedCommand::Delete)
        }
        "borrow" => {
            expect_args::<0>(verb, args)?;
            Ok(ParsedCommand::Borrow)
        }
        "release" => {
            expect_args::<0>(verb, args)?;
            Ok(ParsedCommand::Release)
        }
        "promote" => {
            let Some((raw_target, rest)) = args.split_first() else {
                return Err(AppError::InvalidInput(
                    "usage: promote <shared|published> [waiver]".to_owned(),
                ));
            };
            let target = match raw_target.to_ascii_lowercase().as_str() {
                "shared" => CdeState::Shared,
                "published" | "publish" => CdeState::Published,
                "archived" | "archive" => CdeState::Archived,
                _ => {
                    return Err(AppError::InvalidInput(format!(
                        "unknown CDE state '{raw_target}'; expected shared|published|archived"
                    )));
                }
            };
            let waiver = if rest.is_empty() {
                None
            } else {
                Some(rest.join(" "))
            };
            Ok(ParsedCommand::Promote { target, waiver })
        }
        "sync-url" => {
            let [url] = expect_args(verb, args)?;
            Ok(ParsedCommand::SyncUrl(url.to_owned()))
        }
        "ai-tools" => {
            expect_args::<0>(verb, args)?;
            Ok(ParsedCommand::AiTools)
        }
        "mcp-tools" => {
            expect_args::<0>(verb, args)?;
            Ok(ParsedCommand::McpTools)
        }
        "ai-failing" => {
            expect_args::<0>(verb, args)?;
            Ok(ParsedCommand::AiFailing)
        }
        "ai-boq" => {
            expect_args::<0>(verb, args)?;
            Ok(ParsedCommand::AiBoq)
        }
        "ai-endpoint" => match args {
            [base_url] => Ok(ParsedCommand::AiEndpoint {
                base_url: base_url.clone(),
                model: None,
            }),
            [base_url, model] => Ok(ParsedCommand::AiEndpoint {
                base_url: base_url.clone(),
                model: Some(model.clone()),
            }),
            _ => Err(AppError::InvalidInput(
                "usage: ai-endpoint <url> [model]".to_owned(),
            )),
        },
        "role" => {
            let [raw_role] = expect_args(verb, args)?;
            let role = WorkspaceRole::parse_slug(raw_role).ok_or_else(|| {
                AppError::InvalidInput(format!(
                    "unknown workspace role '{raw_role}'; expected arch|struct|civil|mep|qs|codes",
                ))
            })?;
            Ok(ParsedCommand::Role(role))
        }
        "level" => {
            let [name, raw_elev] = expect_args(verb, args)?;
            let elevation_m = parse_f64(raw_elev, "elevation_m")?;
            Ok(ParsedCommand::Level {
                name: name.to_owned(),
                elevation_m,
            })
        }
        "box" => {
            let [name, raw_origin, raw_size] = expect_args(verb, args)?;
            let origin = parse_tuple::<3>(raw_origin, "origin", "x,y,z")?;
            let size = parse_tuple::<3>(raw_size, "size", "x,y,z")?;
            Ok(ParsedCommand::Box {
                name: name.to_owned(),
                origin,
                size,
            })
        }
        "cyl" | "cylinder" => {
            let [name, raw_origin, raw_radius, raw_height] = expect_args(verb, args)?;
            let origin = parse_tuple::<3>(raw_origin, "origin", "x,y,z")?;
            let radius = parse_f64(raw_radius, "radius")?;
            let height = parse_f64(raw_height, "height")?;
            Ok(ParsedCommand::Cylinder {
                name: name.to_owned(),
                origin,
                radius,
                height,
            })
        }
        "wall" => {
            let (name, raw_start, raw_end, raw_height, raw_thickness) = match args {
                [name, start, end, height] => (name, start, end, height, None),
                [name, start, end, height, thickness] => {
                    (name, start, end, height, Some(thickness.as_str()))
                }
                _ => {
                    return Err(AppError::InvalidInput(
                        "usage: wall <name> <x0>,<y0> <x1>,<y1> <height_m> [thickness_m]"
                            .to_owned(),
                    ));
                }
            };
            let start = parse_tuple::<2>(raw_start, "start", "x,y")?;
            let end = parse_tuple::<2>(raw_end, "end", "x,y")?;
            let height_m = parse_f64(raw_height, "height_m")?;
            let thickness_m = match raw_thickness {
                Some(raw) => parse_f64(raw, "thickness_m")?,
                None => DEFAULT_WALL_THICKNESS_M,
            };
            Ok(ParsedCommand::Wall {
                name: name.to_owned(),
                start,
                end,
                height_m,
                thickness_m,
            })
        }
        "save" => {
            let [path] = expect_args(verb, args)?;
            Ok(ParsedCommand::Save(PathBuf::from(path)))
        }
        "open" => {
            let [path] = expect_args(verb, args)?;
            Ok(ParsedCommand::Open(PathBuf::from(path)))
        }
        "export-ifc" => {
            let [path] = expect_args(verb, args)?;
            Ok(ParsedCommand::ExportIfc(PathBuf::from(path)))
        }
        "import-ifc" => {
            let [path] = expect_args(verb, args)?;
            Ok(ParsedCommand::ImportIfc(PathBuf::from(path)))
        }
        "export-svg" => {
            let [path] = expect_args(verb, args)?;
            Ok(ParsedCommand::ExportSvg(PathBuf::from(path)))
        }
        "export-pdf" => {
            let [path] = expect_args(verb, args)?;
            Ok(ParsedCommand::ExportPdf(PathBuf::from(path)))
        }
        "export-dxf" => {
            let [path] = expect_args(verb, args)?;
            Ok(ParsedCommand::ExportDxf(PathBuf::from(path)))
        }
        "export-boq" => {
            let [path] = expect_args(verb, args)?;
            Ok(ParsedCommand::ExportBoq(PathBuf::from(path)))
        }
        "export-xlsx" => {
            let [path] = expect_args(verb, args)?;
            Ok(ParsedCommand::ExportXlsx(PathBuf::from(path)))
        }
        "export-dossier" => {
            let [path] = expect_args(verb, args)?;
            Ok(ParsedCommand::ExportDossier(PathBuf::from(path)))
        }
        "export-bbs" => {
            let [path] = expect_args(verb, args)?;
            Ok(ParsedCommand::ExportBbs(PathBuf::from(path)))
        }
        "export-saf" => {
            let [path] = expect_args(verb, args)?;
            Ok(ParsedCommand::ExportSaf(PathBuf::from(path)))
        }
        "export-sld" => {
            let [path] = expect_args(verb, args)?;
            Ok(ParsedCommand::ExportSld(PathBuf::from(path)))
        }
        "clash-run" => {
            expect_args::<0>(verb, args)?;
            Ok(ParsedCommand::ClashRun)
        }
        "export-bcf" => {
            let [path] = expect_args(verb, args)?;
            Ok(ParsedCommand::ExportBcf(PathBuf::from(path)))
        }
        other => Err(AppError::InvalidInput(format!(
            "unknown command '{other}'; type 'help' for available commands"
        ))),
    }
}

/// Parses and executes a command bar line against `state`, returning a concise status response.
pub fn execute_command_line(state: &mut AppState, input: &str) -> Result<String, AppError> {
    let cmd = parse_command_line(input)?;
    let msg = match cmd {
        ParsedCommand::Help => HELP_TEXT.to_owned(),
        ParsedCommand::Undo => {
            state.undo()?;
            state.status_message.clone()
        }
        ParsedCommand::Redo => {
            state.redo()?;
            state.status_message.clone()
        }
        ParsedCommand::Fit => {
            state.fit_view()?;
            state.status_message.clone()
        }
        ParsedCommand::Section => {
            state.toggle_section_box();
            state.status_message.clone()
        }
        ParsedCommand::Verify => {
            let _ = state.run_tier2_verification()?;
            state.status_message.clone()
        }
        ParsedCommand::Role(role) => {
            state.set_workspace_role(role);
            state.status_message.clone()
        }
        ParsedCommand::Level { name, elevation_m } => {
            let id = state.create_level(&name, elevation_m)?;
            format!(
                "Created level '{name}' at {elevation_m:.2} m (#{})",
                id.get()
            )
        }
        ParsedCommand::Box { name, origin, size } => {
            let id = state.create_box_solid(&name, origin, size)?;
            format!("Created box '{name}' (#{})", id.get())
        }
        ParsedCommand::Cylinder {
            name,
            origin,
            radius,
            height,
        } => {
            let id = state.create_cylinder_solid(&name, origin, radius, height)?;
            format!("Created cylinder '{name}' (#{})", id.get())
        }
        ParsedCommand::Wall {
            name,
            start,
            end,
            height_m,
            thickness_m,
        } => {
            let id = state.create_wall(&name, start, end, height_m, thickness_m)?;
            format!("Created wall '{name}' (#{})", id.get())
        }
        ParsedCommand::Delete => {
            let count = state.delete_selected()?;
            format!("Deleted {count} element(s)")
        }
        ParsedCommand::Borrow => {
            let count = state.borrow_selected()?;
            format!("Borrowed {count} node(s)")
        }
        ParsedCommand::Release => {
            let count = state.release_selected()?;
            format!("Released {count} workset lock(s)")
        }
        ParsedCommand::Promote { target, waiver } => {
            let next = state.promote_cde(target, waiver)?;
            format!("Promoted CDE container to {next}")
        }
        ParsedCommand::SyncUrl(url) => {
            let normalized = state.cde.set_sync_url(&url)?;
            format!("Sync server URL: {normalized}")
        }
        ParsedCommand::AiTools => {
            let tools = list_mcp_tools();
            format!("MCP tools ({}): {}", tools.len(), tools.join(", "))
        }
        ParsedCommand::McpTools => {
            let tools = live_studio_mcp_tools();
            let names: Vec<&str> = tools
                .iter()
                .filter_map(|t| t.get("name").and_then(serde_json::Value::as_str))
                .collect();
            format!(
                "Live Studio MCP tools ({}): {}",
                tools.len(),
                names.join(", ")
            )
        }
        ParsedCommand::AiFailing => {
            run_ai_tool_call(state, AiToolCall::GetFailingVerifications { tier: None })?
        }
        ParsedCommand::AiBoq => run_ai_boq_summary(state)?,
        ParsedCommand::AiEndpoint { base_url, model } => {
            let trimmed_url = base_url.trim();
            if trimmed_url.is_empty() {
                return Err(AppError::InvalidInput(
                    "ai-endpoint URL must not be empty".to_owned(),
                ));
            }
            let trimmed_model = match model.as_deref() {
                Some(m) => {
                    let trimmed = m.trim();
                    if trimmed.is_empty() {
                        return Err(AppError::InvalidInput(
                            "ai-endpoint model must not be empty".to_owned(),
                        ));
                    }
                    Some(trimmed)
                }
                None => None,
            };
            state.ai_endpoint.base_url = trimmed_url.to_owned();
            if let Some(trimmed) = trimmed_model {
                state.ai_endpoint.model = trimmed.to_owned();
            }
            format!(
                "AI endpoint: {} (model: {})",
                state.ai_endpoint.base_url, state.ai_endpoint.model
            )
        }
        ParsedCommand::AiJson(raw_json) => run_ai_tool_json(state, &raw_json)?,
        ParsedCommand::Save(path) => {
            save_project_store(state, &path)?;
            format!("Saved project store to {}", path.display())
        }
        ParsedCommand::Open(path) => {
            let loaded = open_project_store(&path)?;
            *state = loaded;
            format!("Opened project store from {}", path.display())
        }
        ParsedCommand::ExportIfc(path) => {
            let bytes = export_ifc_file(state, &path)?;
            format!("Exported IFC ({bytes} bytes) to {}", path.display())
        }
        ParsedCommand::ImportIfc(path) => {
            let report = import_ifc_file(state, &path)?;
            let total = report.storeys
                + report.spaces
                + report.walls
                + report.openings
                + report.doors
                + report.windows
                + report.slabs
                + report.stairs
                + report.roofs
                + report.beams
                + report.columns
                + report.alignments
                + report.terrains
                + report.generic_solids;
            format!("Imported IFC ({total} element(s)) from {}", path.display())
        }
        ParsedCommand::ExportSvg(path) => {
            let bytes = export_sheet_file(state, &path, SheetExportFormat::Svg)?;
            format!("Exported SVG sheet ({bytes} bytes) to {}", path.display())
        }
        ParsedCommand::ExportPdf(path) => {
            let bytes = export_sheet_file(state, &path, SheetExportFormat::PdfA2b)?;
            format!(
                "Exported PDF/A-2b sheet ({bytes} bytes) to {}",
                path.display()
            )
        }
        ParsedCommand::ExportDxf(path) => {
            let bytes = export_sheet_file(state, &path, SheetExportFormat::DxfR2000)?;
            format!(
                "Exported DXF R2000 sheet ({bytes} bytes) to {}",
                path.display()
            )
        }
        ParsedCommand::ExportBoq(path) => {
            let bytes = export_boq_csv(state, &path)?;
            format!("Exported BOQ CSV ({bytes} bytes) to {}", path.display())
        }
        ParsedCommand::ExportXlsx(path) => {
            let bytes = export_boq_xlsx(state, &path)?;
            format!("Exported BOQ XLSX ({bytes} bytes) to {}", path.display())
        }
        ParsedCommand::ExportDossier(path) => {
            let bytes = export_dossier_pdf(state, &path)?;
            format!(
                "Exported engineering dossier PDF/A-2b ({bytes} bytes) to {}",
                path.display()
            )
        }
        ParsedCommand::ExportBbs(path) => {
            let bytes = export_bbs_csv(state, &path)?;
            format!(
                "Exported BS 8666:2020 BBS CSV ({bytes} bytes) to {}",
                path.display()
            )
        }
        ParsedCommand::ExportSaf(path) => {
            let bytes = export_saf_file(state, &path)?;
            format!("Exported SAF JSON ({bytes} bytes) to {}", path.display())
        }
        ParsedCommand::ExportSld(path) => {
            let bytes = export_sld_svg_file(state, &path)?;
            format!(
                "Exported IEC 60617 SLD SVG ({bytes} bytes) to {}",
                path.display()
            )
        }
        ParsedCommand::ClashRun => {
            let _ = state.run_clash_detection();
            state.status_message.clone()
        }
        ParsedCommand::ExportBcf(path) => {
            let bytes = export_bcf3_file(state, &path)?;
            format!(
                "Exported BCF 3.0 archive ({bytes} bytes) to {}",
                path.display()
            )
        }
    };
    state.status_message = msg.clone();
    Ok(msg)
}

fn strip_raw_verb<'a>(trimmed: &'a str, verb: &str) -> Option<&'a str> {
    let prefix = trimmed.get(..verb.len())?;
    if !prefix.eq_ignore_ascii_case(verb) {
        return None;
    }
    let rest = trimmed.get(verb.len()..)?;
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        Some(rest)
    } else {
        None
    }
}

fn tokenize(input: &str) -> Result<Vec<String>, AppError> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut has_token = false;

    for ch in input.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                has_token = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if has_token {
                    tokens.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            c => {
                current.push(c);
                has_token = true;
            }
        }
    }

    if in_quotes {
        return Err(AppError::InvalidInput(
            "unterminated double quote in command".to_owned(),
        ));
    }
    if has_token {
        tokens.push(current);
    }
    Ok(tokens)
}

fn expect_args<'a, const N: usize>(
    verb: &str,
    args: &'a [String],
) -> Result<[&'a str; N], AppError> {
    if args.len() != N {
        return Err(AppError::InvalidInput(format!(
            "command '{verb}' expects {N} argument(s), got {}",
            args.len()
        )));
    }
    let mut out = [""; N];
    for (slot, arg) in out.iter_mut().zip(args) {
        *slot = arg.as_str();
    }
    Ok(out)
}

fn parse_f64(raw: &str, label: &str) -> Result<f64, AppError> {
    let val: f64 = raw.parse().map_err(|_| {
        AppError::InvalidInput(format!("invalid numeric value '{raw}' for {label}"))
    })?;
    if !val.is_finite() {
        return Err(AppError::InvalidInput(format!(
            "non-finite value '{raw}' for {label}"
        )));
    }
    Ok(val)
}

fn parse_tuple<const N: usize>(
    raw: &str,
    label: &str,
    expected_fmt: &str,
) -> Result<[f64; N], AppError> {
    let mut raw_parts = [""; N];
    let mut iter = raw.split(',');
    for slot in &mut raw_parts {
        let Some(part) = iter.next() else {
            return Err(AppError::InvalidInput(format!(
                "expected '{expected_fmt}' tuple for {label}, got '{raw}'"
            )));
        };
        *slot = part;
    }
    if iter.next().is_some() {
        return Err(AppError::InvalidInput(format!(
            "expected '{expected_fmt}' tuple for {label}, got '{raw}'"
        )));
    }
    let mut out = [0.0; N];
    for (slot, part) in out.iter_mut().zip(raw_parts) {
        *slot = parse_f64(part, label)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{ParsedCommand, execute_command_line, parse_command_line};
    use crate::error::AppError;
    use crate::state::{AppState, DockTab, WorkspaceRole};

    static NEXT_CMD_TMP: AtomicU64 = AtomicU64::new(1);

    fn temp_path(stem: &str, ext: &str) -> PathBuf {
        let id = NEXT_CMD_TMP.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        std::env::temp_dir().join(format!("aecr_app_cmd_{pid}_{id}_{stem}.{ext}"))
    }

    #[test]
    fn parses_all_command_variants_including_quoted_names() -> Result<(), AppError> {
        assert_eq!(parse_command_line("help")?, ParsedCommand::Help);
        assert_eq!(parse_command_line("undo")?, ParsedCommand::Undo);
        assert_eq!(parse_command_line("redo")?, ParsedCommand::Redo);
        assert_eq!(parse_command_line("fit")?, ParsedCommand::Fit);
        assert_eq!(parse_command_line("section")?, ParsedCommand::Section);
        assert_eq!(parse_command_line("verify")?, ParsedCommand::Verify);
        assert_eq!(parse_command_line("delete")?, ParsedCommand::Delete);
        assert_eq!(
            parse_command_line("role qs")?,
            ParsedCommand::Role(WorkspaceRole::CostQs)
        );
        assert_eq!(
            parse_command_line("level \"Level 02\" 3.5")?,
            ParsedCommand::Level {
                name: "Level 02".to_owned(),
                elevation_m: 3.5,
            }
        );
        assert_eq!(
            parse_command_line("box Pad 1,2,0 3,4,0.5")?,
            ParsedCommand::Box {
                name: "Pad".to_owned(),
                origin: [1.0, 2.0, 0.0],
                size: [3.0, 4.0, 0.5],
            }
        );
        assert_eq!(
            parse_command_line("cyl Pier 2,2,0 0.4 3.0")?,
            ParsedCommand::Cylinder {
                name: "Pier".to_owned(),
                origin: [2.0, 2.0, 0.0],
                radius: 0.4,
                height: 3.0,
            }
        );
        assert_eq!(
            parse_command_line("wall W1 0,0 5,0 3.0")?,
            ParsedCommand::Wall {
                name: "W1".to_owned(),
                start: [0.0, 0.0],
                end: [5.0, 0.0],
                height_m: 3.0,
                thickness_m: 0.2,
            }
        );
        assert_eq!(
            parse_command_line("wall W2 0,0 5,0 3.0 0.35")?,
            ParsedCommand::Wall {
                name: "W2".to_owned(),
                start: [0.0, 0.0],
                end: [5.0, 0.0],
                height_m: 3.0,
                thickness_m: 0.35,
            }
        );
        assert_eq!(
            parse_command_line("export-sld pavilion.svg")?,
            ParsedCommand::ExportSld(PathBuf::from("pavilion.svg"))
        );
        assert_eq!(parse_command_line("clash-run")?, ParsedCommand::ClashRun);
        assert_eq!(parse_command_line("mcp-tools")?, ParsedCommand::McpTools);
        assert_eq!(
            parse_command_line("export-bcf issues.bcfzip")?,
            ParsedCommand::ExportBcf(PathBuf::from("issues.bcfzip"))
        );
        assert!(parse_command_line("unknown-verb").is_err());
        assert!(parse_command_line("level \"unterminated").is_err());
        Ok(())
    }

    #[test]
    fn executes_authoring_role_verify_delete_and_file_commands() -> Result<(), AppError> {
        let mut state = AppState::with_demo_scene()?;
        let base_count = state.bus.graph().nodes().len();

        let help_msg = execute_command_line(&mut state, "help")?;
        assert!(help_msg.contains("export-boq"));
        assert!(help_msg.contains("export-bbs"));
        assert!(help_msg.contains("export-saf"));
        assert!(help_msg.contains("export-sld"));

        let _ = execute_command_line(&mut state, "role qs")?;
        assert_eq!(state.workspace_role, WorkspaceRole::CostQs);
        assert_eq!(state.active_dock_tab, DockTab::CostBoq);

        let _ = execute_command_line(&mut state, "level \"Level 02\" 3.6")?;
        let _ = execute_command_line(&mut state, "box Footing 0,0,-0.5 2,2,0.5")?;
        let _ = execute_command_line(&mut state, "cyl Column2 4,4,0 0.25 3.2")?;
        let _ = execute_command_line(&mut state, "wall \"Partition A\" 1,3 7,3 3.0 0.2")?;
        assert_eq!(state.bus.graph().nodes().len(), base_count + 4);

        // Delete removes the currently selected element (Partition A), then undo restores it.
        let _ = execute_command_line(&mut state, "delete")?;
        assert_eq!(state.bus.graph().nodes().len(), base_count + 3);
        let _ = execute_command_line(&mut state, "undo")?;
        assert_eq!(state.bus.graph().nodes().len(), base_count + 4);
        let _ = execute_command_line(&mut state, "redo")?;
        assert_eq!(state.bus.graph().nodes().len(), base_count + 3);

        let _ = execute_command_line(&mut state, "section")?;
        assert!(state.section_enabled);
        let _ = execute_command_line(&mut state, "fit")?;
        let verify_msg = execute_command_line(&mut state, "verify")?;
        assert!(verify_msg.contains("Tier 2 physics"));

        // Save, open, export-ifc, export-svg, export-pdf, export-dxf, export-boq via command bar.
        let store_path = temp_path("cmd_proj", "aecr");
        let ifc_path = temp_path("cmd_out", "ifc");
        let svg_path = temp_path("cmd_out", "svg");
        let pdf_path = temp_path("cmd_out", "pdf");
        let dxf_path = temp_path("cmd_out", "dxf");
        let boq_path = temp_path("cmd_out", "csv");
        let xlsx_path = temp_path("cmd_out", "xlsx");
        let dossier_path = temp_path("cmd_out", "pdf");
        let bbs_path = temp_path("cmd_out", "bbs.csv");
        let saf_path = temp_path("cmd_out", "saf.json");
        let sld_path = temp_path("cmd_out", "sld.svg");
        let bcf_path = temp_path("cmd_out", "bcfzip");

        let _ = execute_command_line(&mut state, &format!("save \"{}\"", store_path.display()))?;
        let _ = execute_command_line(
            &mut state,
            &format!("export-ifc \"{}\"", ifc_path.display()),
        )?;
        let _ = execute_command_line(
            &mut state,
            &format!("export-svg \"{}\"", svg_path.display()),
        )?;
        let _ = execute_command_line(
            &mut state,
            &format!("export-pdf \"{}\"", pdf_path.display()),
        )?;
        let _ = execute_command_line(
            &mut state,
            &format!("export-dxf \"{}\"", dxf_path.display()),
        )?;
        let _ = execute_command_line(
            &mut state,
            &format!("export-boq \"{}\"", boq_path.display()),
        )?;
        let _ = execute_command_line(
            &mut state,
            &format!("export-xlsx \"{}\"", xlsx_path.display()),
        )?;
        let _ = execute_command_line(
            &mut state,
            &format!("export-dossier \"{}\"", dossier_path.display()),
        )?;
        let _ = execute_command_line(
            &mut state,
            &format!("export-bbs \"{}\"", bbs_path.display()),
        )?;
        let _ = execute_command_line(
            &mut state,
            &format!("export-saf \"{}\"", saf_path.display()),
        )?;
        let sld_msg = execute_command_line(
            &mut state,
            &format!("export-sld \"{}\"", sld_path.display()),
        )?;
        assert!(sld_msg.contains("IEC 60617 SLD SVG"));

        let clash_msg = execute_command_line(&mut state, "clash-run")?;
        assert!(clash_msg.contains("Clash check rev"));

        let bcf_msg = execute_command_line(
            &mut state,
            &format!("export-bcf \"{}\"", bcf_path.display()),
        )?;
        assert!(bcf_msg.contains("BCF 3.0 archive"));
        let bcf_bytes = std::fs::read(&bcf_path)?;
        assert!(bcf_bytes.starts_with(b"PK\x03\x04"));

        let saved_hash = state.bus.graph().root_hash();
        let _ = execute_command_line(&mut state, &format!("open \"{}\"", store_path.display()))?;
        assert_eq!(state.bus.graph().root_hash(), saved_hash);

        let _ = execute_command_line(
            &mut state,
            &format!("import-ifc \"{}\"", ifc_path.display()),
        )?;
        assert!(state.bus.graph().nodes().len() > base_count + 3);

        for p in [
            store_path,
            ifc_path,
            svg_path,
            pdf_path,
            dxf_path,
            boq_path,
            xlsx_path,
            dossier_path,
            bbs_path,
            saf_path,
            sld_path,
            bcf_path,
        ] {
            let _ = std::fs::remove_file(p);
        }
        Ok(())
    }

    #[test]
    fn executes_cde_workset_promotion_and_ai_commands() -> Result<(), AppError> {
        use aecr_pig::NodeId;
        use aecr_sync::CdeState;

        let mut state = AppState::with_demo_scene()?;
        state.select_node(Some(NodeId(10)));

        let borrow_msg = execute_command_line(&mut state, "borrow")?;
        assert!(borrow_msg.contains("Borrowed 1"));
        assert!(state.cde.worksets.owner_of(NodeId(10)).is_some());

        let release_msg = execute_command_line(&mut state, "release")?;
        assert!(release_msg.contains("Released 1"));
        assert!(state.cde.worksets.owner_of(NodeId(10)).is_none());

        let promote_shared = execute_command_line(&mut state, "promote shared")?;
        assert!(promote_shared.contains("Shared"));
        assert_eq!(state.cde.state(), CdeState::Shared);

        let promote_pub = execute_command_line(&mut state, "promote published")?;
        assert!(promote_pub.contains("Published"));
        assert_eq!(state.cde.state(), CdeState::Published);

        let sync_url_msg = execute_command_line(&mut state, "sync-url http://127.0.0.1:4040/")?;
        assert!(sync_url_msg.contains("http://127.0.0.1:4040"));
        assert_eq!(state.cde.sync_url.as_deref(), Some("http://127.0.0.1:4040"));

        let tools_msg = execute_command_line(&mut state, "ai-tools")?;
        assert!(tools_msg.contains("query_by_bbox"));
        assert!(tools_msg.contains("propose_commands"));

        let mcp_tools_msg = execute_command_line(&mut state, "mcp-tools")?;
        assert!(mcp_tools_msg.contains("13"));
        assert!(mcp_tools_msg.contains("studio_get_session"));
        assert!(mcp_tools_msg.contains("studio_stage_proposal"));

        let failing_msg = execute_command_line(&mut state, "ai-failing")?;
        assert!(failing_msg.contains("get_failing_verifications"));

        let boq_msg = execute_command_line(&mut state, "ai-boq")?;
        assert!(boq_msg.contains("get_cost_summary"));

        let endpoint_msg = execute_command_line(
            &mut state,
            "ai-endpoint http://127.0.0.1:9090/v1 qwen3-coder",
        )?;
        assert!(endpoint_msg.contains("http://127.0.0.1:9090/v1"));
        assert!(endpoint_msg.contains("qwen3-coder"));
        assert_eq!(state.ai_endpoint.base_url, "http://127.0.0.1:9090/v1");
        assert_eq!(state.ai_endpoint.model, "qwen3-coder");

        let raw_ai_msg = execute_command_line(
            &mut state,
            r#"ai {"tool":"query_by_bbox","args":{"min":[-1,-1,-1],"max":[12,10,5],"limit":10}}"#,
        )?;
        assert!(raw_ai_msg.contains("Ground Slab"));
        assert_eq!(state.ai_log.len(), 3);
        Ok(())
    }
}
