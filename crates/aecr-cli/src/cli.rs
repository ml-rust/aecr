//! Zero-dependency CLI argument parser and subcommand dispatcher for `aecr`.

use std::path::PathBuf;

use aecr_codes::JurisdictionTrack;
use aecr_cost::MalaysianState;
use aecr_draw::SheetFormat;

use crate::commands::{
    CommandOutput, ExitCode, cmd_apply, cmd_boq, cmd_check, cmd_draw, cmd_info, cmd_init,
    cmd_validate,
};
use crate::error::CliError;

const DEFAULT_CONTAINER_CODE: &str = "PRJ1-ARC-ZZ-01-M3-A-0001";
const DEFAULT_ACTOR: &str = "aecr-cli";

/// Parsed CLI subcommand and validated arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    /// Initialize a new `.aecr` project file.
    Init {
        /// Output `.aecr` file path.
        out_path: PathBuf,
        /// Human-readable project name.
        name: String,
        /// ISO 19650-2 7-field container identifier string.
        container_code: String,
        /// Malaysian state or Federal Territory for rate scaling.
        state: MalaysianState,
        /// Malaysian statutory jurisdiction track.
        jurisdiction: JurisdictionTrack,
    },
    /// Inspect an `.ifc` STEP file or `.aecr` project file.
    Info {
        /// Input `.ifc` or `.aecr` file path.
        path: PathBuf,
        /// Emit machine-readable JSON output when `true`.
        json: bool,
    },
    /// Validate an IFC STEP file against a buildingSMART IDS 1.0 XML specification.
    Validate {
        /// Input `.ifc` STEP Part 21 file path.
        ifc_path: PathBuf,
        /// Input `.ids` XML specification file path.
        ids_path: PathBuf,
        /// Emit machine-readable JSON output when `true`.
        json: bool,
    },
    /// Compile a deterministic Malaysian SMM2 / MyCESMM2 Bill of Quantities.
    Boq {
        /// Input `.aecr` project or `ElementInput` JSON array path.
        input_path: PathBuf,
        /// Optional Malaysian state override for regional rate scaling.
        state: Option<MalaysianState>,
        /// Emit CSV when `true`, or JSON when `false`.
        format_csv: bool,
        /// Optional baseline `.aecr`, element JSON, or `BoqDocument` path for VO diffing.
        baseline_path: Option<PathBuf>,
    },
    /// Evaluate Malaysian statutory compliance and optional ISO 19650 Shared promotion gate.
    Check {
        /// Input `BuildingComplianceInput` JSON file path.
        input_path: PathBuf,
        /// Optional statutory jurisdiction track override.
        jurisdiction_override: Option<JurisdictionTrack>,
        /// Evaluate ISO 19650 WIP-to-Shared promotion gate when `true`.
        promote_shared: bool,
    },
    /// Rebuild and export a 2D drawing sheet from an `.aecr` project.
    Draw {
        /// Input `.aecr` project file path.
        project_path: PathBuf,
        /// Vector export format (`svg`, `pdf`, `dxf-r12`, `dxf-r2000`).
        format: SheetFormat,
        /// Output drawing file path.
        out_path: PathBuf,
    },
    /// Apply PIG commands or route an AI MCP tool call against an `.aecr` project.
    Apply {
        /// Target `.aecr` project file path.
        project_path: PathBuf,
        /// Optional JSON file containing a `Command` or `Vec<Command>`.
        commands_json_path: Option<PathBuf>,
        /// Optional JSON file containing an `AiToolCall`.
        ai_tool_json_path: Option<PathBuf>,
        /// Persist staged AI proposals atomically when `true`; dry-run preview when `false`.
        commit: bool,
        /// Actor identifier recorded on Command Bus transactions.
        actor: String,
    },
    /// Print CLI help usage summary.
    Help,
    /// Print CLI binary version string.
    Version,
}

/// Returns concise CLI usage and subcommand reference text.
#[must_use]
pub const fn help_text() -> &'static str {
    "\
aecr - Pure-Rust AEC/BIM CLI

Usage:
  aecr <COMMAND> [OPTIONS]

Commands:
  init <OUT.aecr> [--name <NAME>] [--container <CODE>] [--state <STATE>] [--jurisdiction <TRACK>]
  info <FILE.ifc|FILE.aecr> [--json]
  validate <MODEL.ifc> <SPEC.ids> [--json]
  boq <PROJECT.aecr|ELEMENTS.json> [--state <STATE>] [--format csv|json] [--baseline <FILE>]
  check <COMPLIANCE.json> [--jurisdiction <TRACK>] [--promote-shared]
  draw <PROJECT.aecr> [--format svg|pdf|dxf-r12|dxf-r2000] --out <OUT_FILE>
  apply <PROJECT.aecr> (--commands <CMDS.json> | --ai-tool <CALL.json>) [--commit] [--actor <ID>]

Options:
  -h, --help       Show help text
  -V, --version    Show version
"
}

/// Deterministically parses CLI arguments (excluding `argv[0]`) into a [`CliCommand`].
pub fn parse_args<I: IntoIterator<Item = String>>(args: I) -> Result<CliCommand, CliError> {
    let mut iter = args.into_iter();
    let Some(first) = iter.next() else {
        return Err(CliError::Usage(format!(
            "missing subcommand\n\n{}",
            help_text()
        )));
    };

    match first.as_str() {
        "-h" | "--help" | "help" => {
            if let Some(extra) = iter.next() {
                return Err(CliError::Usage(format!(
                    "unexpected argument after '{first}': '{extra}'"
                )));
            }
            Ok(CliCommand::Help)
        }
        "-V" | "--version" | "version" => {
            if let Some(extra) = iter.next() {
                return Err(CliError::Usage(format!(
                    "unexpected argument after '{first}': '{extra}'"
                )));
            }
            Ok(CliCommand::Version)
        }
        "init" => parse_init(iter),
        "info" => parse_info(iter),
        "validate" => parse_validate(iter),
        "boq" => parse_boq(iter),
        "check" => parse_check(iter),
        "draw" => parse_draw(iter),
        "apply" => parse_apply(iter),
        other => Err(CliError::Usage(format!(
            "unknown subcommand '{other}'\n\n{}",
            help_text()
        ))),
    }
}

/// Dispatches a parsed [`CliCommand`] to its pure subcommand handler.
pub fn run_command(cmd: CliCommand) -> Result<CommandOutput, CliError> {
    match cmd {
        CliCommand::Init {
            out_path,
            name,
            container_code,
            state,
            jurisdiction,
        } => cmd_init(&out_path, &name, &container_code, state, jurisdiction),
        CliCommand::Info { path, json } => cmd_info(&path, json),
        CliCommand::Validate {
            ifc_path,
            ids_path,
            json,
        } => cmd_validate(&ifc_path, &ids_path, json),
        CliCommand::Boq {
            input_path,
            state,
            format_csv,
            baseline_path,
        } => cmd_boq(&input_path, state, format_csv, baseline_path.as_deref()),
        CliCommand::Check {
            input_path,
            jurisdiction_override,
            promote_shared,
        } => cmd_check(&input_path, jurisdiction_override, promote_shared),
        CliCommand::Draw {
            project_path,
            format,
            out_path,
        } => cmd_draw(&project_path, format, &out_path),
        CliCommand::Apply {
            project_path,
            commands_json_path,
            ai_tool_json_path,
            commit,
            actor,
        } => cmd_apply(
            &project_path,
            commands_json_path.as_deref(),
            ai_tool_json_path.as_deref(),
            commit,
            &actor,
        ),
        CliCommand::Help => Ok(CommandOutput {
            exit_code: ExitCode::Success.as_u8(),
            stdout: help_text().to_owned(),
        }),
        CliCommand::Version => Ok(CommandOutput {
            exit_code: ExitCode::Success.as_u8(),
            stdout: format!("aecr {}\n", env!("CARGO_PKG_VERSION")),
        }),
    }
}

fn parse_init(mut iter: impl Iterator<Item = String>) -> Result<CliCommand, CliError> {
    let mut out_path: Option<PathBuf> = None;
    let mut name: Option<String> = None;
    let mut container_code = DEFAULT_CONTAINER_CODE.to_owned();
    let mut state = MalaysianState::Selangor;
    let mut jurisdiction = JurisdictionTrack::PeninsularUbbl;
    let mut positional_only = false;

    while let Some(arg) = iter.next() {
        if !positional_only && arg == "--" {
            positional_only = true;
            continue;
        }
        if !positional_only && (arg == "-h" || arg == "--help") {
            return Ok(CliCommand::Help);
        }
        if !positional_only && arg.starts_with('-') && arg != "-" {
            let (flag, inline) = split_flag(&arg);
            match flag {
                "--out" | "-o" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut out_path, PathBuf::from(val), flag)?;
                }
                "--name" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut name, val, flag)?;
                }
                "--container" => {
                    container_code = take_value(flag, inline, &mut iter)?;
                }
                "--state" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    state = parse_malaysian_state(&val)?;
                }
                "--jurisdiction" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    jurisdiction = parse_jurisdiction(&val)?;
                }
                _ => return Err(CliError::Usage(format!("unknown flag '{arg}' for init"))),
            }
        } else {
            push_positional(&mut out_path, PathBuf::from(arg), "init")?;
        }
    }

    let out_path = out_path.ok_or_else(|| {
        CliError::Usage("init requires an output project path (<OUT.aecr>)".to_owned())
    })?;
    let name = name.unwrap_or_else(|| {
        out_path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("AECR Project")
            .to_owned()
    });

    Ok(CliCommand::Init {
        out_path,
        name,
        container_code,
        state,
        jurisdiction,
    })
}

fn parse_info(iter: impl Iterator<Item = String>) -> Result<CliCommand, CliError> {
    let mut path: Option<PathBuf> = None;
    let mut json = false;
    let mut positional_only = false;

    for arg in iter {
        if !positional_only && arg == "--" {
            positional_only = true;
            continue;
        }
        if !positional_only && (arg == "-h" || arg == "--help") {
            return Ok(CliCommand::Help);
        }
        if !positional_only && arg.starts_with('-') && arg != "-" {
            let (flag, inline) = split_flag(&arg);
            match flag {
                "--json" => {
                    reject_inline_value(flag, inline)?;
                    json = true;
                }
                _ => return Err(CliError::Usage(format!("unknown flag '{arg}' for info"))),
            }
        } else {
            push_positional(&mut path, PathBuf::from(arg), "info")?;
        }
    }

    let path = path.ok_or_else(|| {
        CliError::Usage("info requires a file path (<FILE.ifc|FILE.aecr>)".to_owned())
    })?;
    Ok(CliCommand::Info { path, json })
}

fn parse_validate(mut iter: impl Iterator<Item = String>) -> Result<CliCommand, CliError> {
    let mut ifc_path: Option<PathBuf> = None;
    let mut ids_path: Option<PathBuf> = None;
    let mut json = false;
    let mut positional_only = false;

    while let Some(arg) = iter.next() {
        if !positional_only && arg == "--" {
            positional_only = true;
            continue;
        }
        if !positional_only && (arg == "-h" || arg == "--help") {
            return Ok(CliCommand::Help);
        }
        if !positional_only && arg.starts_with('-') && arg != "-" {
            let (flag, inline) = split_flag(&arg);
            match flag {
                "--ifc" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut ifc_path, PathBuf::from(val), flag)?;
                }
                "--ids" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut ids_path, PathBuf::from(val), flag)?;
                }
                "--json" => {
                    reject_inline_value(flag, inline)?;
                    json = true;
                }
                _ => {
                    return Err(CliError::Usage(format!(
                        "unknown flag '{arg}' for validate"
                    )));
                }
            }
        } else if ifc_path.is_none() {
            ifc_path = Some(PathBuf::from(arg));
        } else if ids_path.is_none() {
            ids_path = Some(PathBuf::from(arg));
        } else {
            return Err(CliError::Usage(format!(
                "unexpected extra positional argument '{arg}' for validate"
            )));
        }
    }

    let ifc_path = ifc_path
        .ok_or_else(|| CliError::Usage("validate requires an IFC path (<MODEL.ifc>)".to_owned()))?;
    let ids_path = ids_path
        .ok_or_else(|| CliError::Usage("validate requires an IDS path (<SPEC.ids>)".to_owned()))?;

    Ok(CliCommand::Validate {
        ifc_path,
        ids_path,
        json,
    })
}

fn parse_boq(mut iter: impl Iterator<Item = String>) -> Result<CliCommand, CliError> {
    let mut input_path: Option<PathBuf> = None;
    let mut state: Option<MalaysianState> = None;
    let mut format_csv = false;
    let mut baseline_path: Option<PathBuf> = None;
    let mut positional_only = false;

    while let Some(arg) = iter.next() {
        if !positional_only && arg == "--" {
            positional_only = true;
            continue;
        }
        if !positional_only && (arg == "-h" || arg == "--help") {
            return Ok(CliCommand::Help);
        }
        if !positional_only && arg.starts_with('-') && arg != "-" {
            let (flag, inline) = split_flag(&arg);
            match flag {
                "--state" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut state, parse_malaysian_state(&val)?, flag)?;
                }
                "--format" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    format_csv = parse_boq_format(&val)?;
                }
                "--baseline" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut baseline_path, PathBuf::from(val), flag)?;
                }
                _ => return Err(CliError::Usage(format!("unknown flag '{arg}' for boq"))),
            }
        } else {
            push_positional(&mut input_path, PathBuf::from(arg), "boq")?;
        }
    }

    let input_path = input_path.ok_or_else(|| {
        CliError::Usage("boq requires an input path (<PROJECT.aecr|ELEMENTS.json>)".to_owned())
    })?;
    Ok(CliCommand::Boq {
        input_path,
        state,
        format_csv,
        baseline_path,
    })
}

fn parse_check(mut iter: impl Iterator<Item = String>) -> Result<CliCommand, CliError> {
    let mut input_path: Option<PathBuf> = None;
    let mut jurisdiction_override: Option<JurisdictionTrack> = None;
    let mut promote_shared = false;
    let mut positional_only = false;

    while let Some(arg) = iter.next() {
        if !positional_only && arg == "--" {
            positional_only = true;
            continue;
        }
        if !positional_only && (arg == "-h" || arg == "--help") {
            return Ok(CliCommand::Help);
        }
        if !positional_only && arg.starts_with('-') && arg != "-" {
            let (flag, inline) = split_flag(&arg);
            match flag {
                "--jurisdiction" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut jurisdiction_override, parse_jurisdiction(&val)?, flag)?;
                }
                "--promote-shared" => {
                    reject_inline_value(flag, inline)?;
                    promote_shared = true;
                }
                _ => return Err(CliError::Usage(format!("unknown flag '{arg}' for check"))),
            }
        } else {
            push_positional(&mut input_path, PathBuf::from(arg), "check")?;
        }
    }

    let input_path = input_path.ok_or_else(|| {
        CliError::Usage("check requires an input JSON path (<COMPLIANCE.json>)".to_owned())
    })?;
    Ok(CliCommand::Check {
        input_path,
        jurisdiction_override,
        promote_shared,
    })
}

fn parse_draw(mut iter: impl Iterator<Item = String>) -> Result<CliCommand, CliError> {
    let mut project_path: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut format = SheetFormat::Svg;
    let mut positional_only = false;

    while let Some(arg) = iter.next() {
        if !positional_only && arg == "--" {
            positional_only = true;
            continue;
        }
        if !positional_only && (arg == "-h" || arg == "--help") {
            return Ok(CliCommand::Help);
        }
        if !positional_only && arg.starts_with('-') && arg != "-" {
            let (flag, inline) = split_flag(&arg);
            match flag {
                "--format" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    format = parse_sheet_format(&val)?;
                }
                "--out" | "-o" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut out_path, PathBuf::from(val), flag)?;
                }
                _ => return Err(CliError::Usage(format!("unknown flag '{arg}' for draw"))),
            }
        } else if project_path.is_none() {
            project_path = Some(PathBuf::from(arg));
        } else if out_path.is_none() {
            out_path = Some(PathBuf::from(arg));
        } else {
            return Err(CliError::Usage(format!(
                "unexpected extra positional argument '{arg}' for draw"
            )));
        }
    }

    let project_path = project_path.ok_or_else(|| {
        CliError::Usage("draw requires a project path (<PROJECT.aecr>)".to_owned())
    })?;
    let out_path = out_path.ok_or_else(|| {
        CliError::Usage("draw requires an output path (--out <OUT_FILE>)".to_owned())
    })?;

    Ok(CliCommand::Draw {
        project_path,
        format,
        out_path,
    })
}

fn parse_apply(mut iter: impl Iterator<Item = String>) -> Result<CliCommand, CliError> {
    let mut project_path: Option<PathBuf> = None;
    let mut commands_json_path: Option<PathBuf> = None;
    let mut ai_tool_json_path: Option<PathBuf> = None;
    let mut commit = false;
    let mut actor = DEFAULT_ACTOR.to_owned();
    let mut positional_only = false;

    while let Some(arg) = iter.next() {
        if !positional_only && arg == "--" {
            positional_only = true;
            continue;
        }
        if !positional_only && (arg == "-h" || arg == "--help") {
            return Ok(CliCommand::Help);
        }
        if !positional_only && arg.starts_with('-') && arg != "-" {
            let (flag, inline) = split_flag(&arg);
            match flag {
                "--commands" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut commands_json_path, PathBuf::from(val), flag)?;
                }
                "--ai-tool" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut ai_tool_json_path, PathBuf::from(val), flag)?;
                }
                "--commit" => {
                    reject_inline_value(flag, inline)?;
                    commit = true;
                }
                "--actor" => {
                    actor = take_value(flag, inline, &mut iter)?;
                }
                _ => return Err(CliError::Usage(format!("unknown flag '{arg}' for apply"))),
            }
        } else {
            push_positional(&mut project_path, PathBuf::from(arg), "apply")?;
        }
    }

    let project_path = project_path.ok_or_else(|| {
        CliError::Usage("apply requires a project path (<PROJECT.aecr>)".to_owned())
    })?;
    match (&commands_json_path, &ai_tool_json_path) {
        (Some(_), Some(_)) | (None, None) => {
            return Err(CliError::Usage(
                "apply requires exactly one of --commands <FILE> or --ai-tool <FILE>".to_owned(),
            ));
        }
        _ => {}
    }

    Ok(CliCommand::Apply {
        project_path,
        commands_json_path,
        ai_tool_json_path,
        commit,
        actor,
    })
}

fn split_flag(arg: &str) -> (&str, Option<&str>) {
    match arg.split_once('=') {
        Some((flag, val)) => (flag, Some(val)),
        None => (arg, None),
    }
}

fn take_value(
    flag: &str,
    inline: Option<&str>,
    iter: &mut impl Iterator<Item = String>,
) -> Result<String, CliError> {
    match inline {
        Some(val) => Ok(val.to_owned()),
        None => iter
            .next()
            .ok_or_else(|| CliError::Usage(format!("flag '{flag}' requires a value"))),
    }
}

fn reject_inline_value(flag: &str, inline: Option<&str>) -> Result<(), CliError> {
    if inline.is_some() {
        return Err(CliError::Usage(format!(
            "flag '{flag}' does not accept a value"
        )));
    }
    Ok(())
}

fn set_once<T>(slot: &mut Option<T>, value: T, flag: &str) -> Result<(), CliError> {
    if slot.is_some() {
        return Err(CliError::Usage(format!("duplicate flag '{flag}'")));
    }
    *slot = Some(value);
    Ok(())
}

fn push_positional<T>(slot: &mut Option<T>, value: T, subcommand: &str) -> Result<(), CliError> {
    if slot.is_some() {
        return Err(CliError::Usage(format!(
            "unexpected extra positional argument for {subcommand}"
        )));
    }
    *slot = Some(value);
    Ok(())
}

fn parse_malaysian_state(raw: &str) -> Result<MalaysianState, CliError> {
    let norm = raw.trim().to_ascii_lowercase().replace('-', "_");
    match norm.as_str() {
        "johor" => Ok(MalaysianState::Johor),
        "kedah" => Ok(MalaysianState::Kedah),
        "kelantan" => Ok(MalaysianState::Kelantan),
        "melaka" | "malacca" => Ok(MalaysianState::Melaka),
        "negeri_sembilan" => Ok(MalaysianState::NegeriSembilan),
        "pahang" => Ok(MalaysianState::Pahang),
        "perak" => Ok(MalaysianState::Perak),
        "perlis" => Ok(MalaysianState::Perlis),
        "pulau_pinang" | "penang" => Ok(MalaysianState::PulauPinang),
        "sabah" => Ok(MalaysianState::Sabah),
        "sarawak" => Ok(MalaysianState::Sarawak),
        "selangor" => Ok(MalaysianState::Selangor),
        "terengganu" => Ok(MalaysianState::Terengganu),
        "wp_kuala_lumpur" | "kuala_lumpur" | "kl" => Ok(MalaysianState::WpKualaLumpur),
        "wp_labuan" | "labuan" => Ok(MalaysianState::WpLabuan),
        "wp_putrajaya" | "putrajaya" => Ok(MalaysianState::WpPutrajaya),
        _ => Err(CliError::Usage(format!("unknown Malaysian state '{raw}'"))),
    }
}

fn parse_jurisdiction(raw: &str) -> Result<JurisdictionTrack, CliError> {
    let norm = raw.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    match norm.as_str() {
        "peninsular_ubbl" | "peninsularubbl" | "peninsular" | "ubbl" => {
            Ok(JurisdictionTrack::PeninsularUbbl)
        }
        "sarawak_sbo" | "sarawaksbo" | "sarawak" | "sbo" => Ok(JurisdictionTrack::SarawakSbo),
        "sabah_by_laws" | "sabahbylaws" | "sabah_bylaws" | "sabah" => {
            Ok(JurisdictionTrack::SabahByLaws)
        }
        _ => Err(CliError::Usage(format!(
            "unknown jurisdiction track '{raw}'"
        ))),
    }
}

fn parse_boq_format(raw: &str) -> Result<bool, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "csv" => Ok(true),
        "json" => Ok(false),
        _ => Err(CliError::Usage(format!(
            "unknown boq format '{raw}' (expected csv or json)"
        ))),
    }
}

fn parse_sheet_format(raw: &str) -> Result<SheetFormat, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "svg" => Ok(SheetFormat::Svg),
        "pdf" | "pdf-1.4" | "pdf14" => Ok(SheetFormat::Pdf14),
        "dxf-r12" | "dxf_r12" | "dxfr12" | "r12" => Ok(SheetFormat::DxfR12),
        "dxf-r2000" | "dxf_r2000" | "dxfr2000" | "r2000" | "dxf" => Ok(SheetFormat::DxfR2000),
        _ => Err(CliError::Usage(format!(
            "unknown draw format '{raw}' (expected svg, pdf, dxf-r12, or dxf-r2000)"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use aecr_ai::AiToolCall;
    use aecr_codes::{
        BuildingComplianceInput, JurisdictionTrack, LocalAuthorityOverlay, PurposeGroup,
        StaircaseInput,
    };
    use aecr_cost::MalaysianState;
    use aecr_draw::SheetFormat;
    use aecr_pig::{Command, ContentHash, ElementGuid, NodeId, NodeKind, NodePayload, PigNode};
    use serde_json::Value;

    use super::{CliCommand, parse_args, run_command};
    use crate::commands::ExitCode;
    use crate::error::CliError;

    static NEXT_TEST_ID: AtomicU64 = AtomicU64::new(0);

    struct TempTestDir {
        path: PathBuf,
    }

    impl TempTestDir {
        fn create(label: &str) -> Result<Self, CliError> {
            let seq = NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed);
            let ns = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir().join(format!(
                "aecr_cli_{label}_{}_{ns}_{seq}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir)?;
            Ok(Self { path: dir })
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn parse(items: &[&str]) -> Result<CliCommand, CliError> {
        parse_args(items.iter().map(|s| (*s).to_owned()))
    }

    #[test]
    fn parses_all_subcommands_help_version_and_rejects_invalid_flags() -> Result<(), CliError> {
        assert_eq!(parse(&["--help"])?, CliCommand::Help);
        assert_eq!(parse(&["-h"])?, CliCommand::Help);
        assert_eq!(parse(&["--version"])?, CliCommand::Version);
        assert_eq!(parse(&["-V"])?, CliCommand::Version);

        assert_eq!(
            parse(&[
                "init",
                "demo.aecr",
                "--name",
                "Demo Tower",
                "--container",
                "PRJ1-ARC-ZZ-01-M3-A-0001",
                "--state",
                "sarawak",
                "--jurisdiction",
                "sarawak-sbo",
            ])?,
            CliCommand::Init {
                out_path: PathBuf::from("demo.aecr"),
                name: "Demo Tower".to_owned(),
                container_code: "PRJ1-ARC-ZZ-01-M3-A-0001".to_owned(),
                state: MalaysianState::Sarawak,
                jurisdiction: JurisdictionTrack::SarawakSbo,
            }
        );

        assert_eq!(
            parse(&["info", "model.ifc", "--json"])?,
            CliCommand::Info {
                path: PathBuf::from("model.ifc"),
                json: true,
            }
        );

        assert_eq!(
            parse(&["validate", "model.ifc", "--ids", "spec.ids", "--json"])?,
            CliCommand::Validate {
                ifc_path: PathBuf::from("model.ifc"),
                ids_path: PathBuf::from("spec.ids"),
                json: true,
            }
        );

        assert_eq!(
            parse(&[
                "boq",
                "demo.aecr",
                "--state",
                "wp-kuala-lumpur",
                "--format",
                "csv",
                "--baseline",
                "base.aecr",
            ])?,
            CliCommand::Boq {
                input_path: PathBuf::from("demo.aecr"),
                state: Some(MalaysianState::WpKualaLumpur),
                format_csv: true,
                baseline_path: Some(PathBuf::from("base.aecr")),
            }
        );

        assert_eq!(
            parse(&[
                "check",
                "building.json",
                "--jurisdiction",
                "sabah",
                "--promote-shared",
            ])?,
            CliCommand::Check {
                input_path: PathBuf::from("building.json"),
                jurisdiction_override: Some(JurisdictionTrack::SabahByLaws),
                promote_shared: true,
            }
        );

        assert_eq!(
            parse(&[
                "draw",
                "demo.aecr",
                "--format",
                "dxf-r2000",
                "--out",
                "plan.dxf",
            ])?,
            CliCommand::Draw {
                project_path: PathBuf::from("demo.aecr"),
                format: SheetFormat::DxfR2000,
                out_path: PathBuf::from("plan.dxf"),
            }
        );

        assert_eq!(
            parse(&[
                "apply",
                "demo.aecr",
                "--ai-tool",
                "tool.json",
                "--commit",
                "--actor",
                "eng-1",
            ])?,
            CliCommand::Apply {
                project_path: PathBuf::from("demo.aecr"),
                commands_json_path: None,
                ai_tool_json_path: Some(PathBuf::from("tool.json")),
                commit: true,
                actor: "eng-1".to_owned(),
            }
        );

        assert!(matches!(parse(&[]), Err(CliError::Usage(_))));
        assert!(matches!(parse(&["bogus"]), Err(CliError::Usage(_))));
        assert!(matches!(
            parse(&["init", "a.aecr", "--unknown"]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            parse(&["info", "a.aecr", "--json=yes"]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            parse(&["boq", "a.aecr", "--format", "xml"]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            parse(&["draw", "a.aecr", "--format", "eps", "--out", "o.eps"]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            parse(&["apply", "a.aecr"]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            parse(&[
                "apply",
                "a.aecr",
                "--commands",
                "c.json",
                "--ai-tool",
                "t.json",
            ]),
            Err(CliError::Usage(_))
        ));
        Ok(())
    }

    #[test]
    fn end_to_end_cli_workflow_on_temp_filesystem() -> Result<(), CliError> {
        let tmp = TempTestDir::create("e2e")?;
        let project_path = tmp.path().join("project.aecr");
        let tool_path = tmp.path().join("add_box_tool.json");
        let svg_path = tmp.path().join("plan.svg");
        let pdf_path = tmp.path().join("plan.pdf");
        let ifc_path = tmp.path().join("minimal.ifc");
        let ids_path = tmp.path().join("minimal.ids");

        let proj_str = project_path.to_string_lossy().into_owned();
        let tool_str = tool_path.to_string_lossy().into_owned();
        let svg_str = svg_path.to_string_lossy().into_owned();
        let pdf_str = pdf_path.to_string_lossy().into_owned();
        let ifc_str = ifc_path.to_string_lossy().into_owned();
        let ids_str = ids_path.to_string_lossy().into_owned();

        // 1. init creates .aecr project
        let init_out = run_command(parse(&[
            "init",
            &proj_str,
            "--name",
            "CLI E2E Tower",
            "--container",
            "PRJ1-ARC-ZZ-01-M3-A-0001",
            "--state",
            "selangor",
            "--jurisdiction",
            "peninsular-ubbl",
        ])?)?;
        assert_eq!(init_out.exit_code, ExitCode::Success.as_u8());
        assert!(project_path.exists());
        let initial_bytes = std::fs::read(&project_path)?;

        // 2. apply --ai-tool dry-run preview adds a BoxSolid node without modifying .aecr, then --commit persists it
        let tool_call = AiToolCall::ProposeCommands {
            group_label: "add-slab-box".to_owned(),
            commands: vec![Command::UpsertNode {
                node: PigNode {
                    id: NodeId(1),
                    guid: ElementGuid::from_seed(b"cli-e2e-slab-1"),
                    name: "slab-1".to_owned(),
                    kind: NodeKind::SolidFeature,
                    inputs: Vec::new(),
                    anchors: Vec::new(),
                    payload: NodePayload::BoxSolid {
                        origin: [0.0, 0.0, 0.0],
                        size: [5.0, 4.0, 0.2],
                    },
                    content_hash: ContentHash::ZERO,
                },
            }],
        };
        std::fs::write(&tool_path, serde_json::to_string_pretty(&tool_call)?)?;

        let dry_out = run_command(parse(&["apply", &proj_str, "--ai-tool", &tool_str])?)?;
        assert_eq!(dry_out.exit_code, ExitCode::Success.as_u8());
        let dry_json: Value = serde_json::from_str(&dry_out.stdout)?;
        assert_eq!(
            dry_json.get("committed").and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            dry_json
                .pointer("/preview/added_nodes")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(1)
        );
        assert_eq!(std::fs::read(&project_path)?, initial_bytes);

        let commit_out = run_command(parse(&[
            "apply",
            &proj_str,
            "--ai-tool",
            &tool_str,
            "--commit",
            "--actor",
            "lead-architect",
        ])?)?;
        assert_eq!(commit_out.exit_code, ExitCode::Success.as_u8());
        let commit_json: Value = serde_json::from_str(&commit_out.stdout)?;
        assert_eq!(
            commit_json.get("committed").and_then(Value::as_bool),
            Some(true)
        );
        assert_ne!(std::fs::read(&project_path)?, initial_bytes);

        // 3. info reads back the updated .aecr file with node_count == 1
        let info_out = run_command(parse(&["info", &proj_str, "--json"])?)?;
        assert_eq!(info_out.exit_code, ExitCode::Success.as_u8());
        let info_json: Value = serde_json::from_str(&info_out.stdout)?;
        assert_eq!(info_json.get("node_count").and_then(Value::as_u64), Some(1));

        // 4. boq --format csv compiles deterministic MYR BOQ from the .aecr project
        let boq_out = run_command(parse(&["boq", &proj_str, "--format", "csv"])?)?;
        assert_eq!(boq_out.exit_code, ExitCode::Success.as_u8());
        assert!(boq_out.stdout.contains("JKR-CONC-G25"));
        assert!(boq_out.stdout.contains("MYR 1380.00"));

        // 5. draw --format svg and --format pdf write valid SVG and %PDF-1.4 files
        let svg_out = run_command(parse(&[
            "draw", &proj_str, "--format", "svg", "--out", &svg_str,
        ])?)?;
        assert_eq!(svg_out.exit_code, ExitCode::Success.as_u8());
        let svg_text = std::fs::read_to_string(&svg_path)?;
        assert!(svg_text.contains("<svg"));

        let pdf_out = run_command(parse(&[
            "draw", &proj_str, "--format", "pdf", "--out", &pdf_str,
        ])?)?;
        assert_eq!(pdf_out.exit_code, ExitCode::Success.as_u8());
        let pdf_bytes = std::fs::read(&pdf_path)?;
        assert!(pdf_bytes.starts_with(b"%PDF-1.4\n"));

        // 6. validate on a minimal valid IFC4 STEP + IDS 1.0 XML file returns exit code 0
        let ifc_step = concat!(
            "ISO-10303-21;\n",
            "HEADER;\n",
            "FILE_DESCRIPTION(('ViewDefinition [CoordinationView]'),'2;1');\n",
            "FILE_NAME('minimal.ifc','2026-01-01T00:00:00',('Author'),('Org'),'Pre','Orig','Auth');\n",
            "FILE_SCHEMA(('IFC4'));\n",
            "ENDSEC;\n",
            "DATA;\n",
            "#1 = IFCPROJECT('0000000000000000000001', $, 'Minimal', $, $, 'Minimal Project', $, $, $);\n",
            "#2 = IFCWALL('0000000000000000000002', $, 'Wall-01', $, $, $, $, $, .STANDARD.);\n",
            "ENDSEC;\n",
            "END-ISO-10303-21;\n",
        );
        let ids_xml = concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<ids xmlns=\"http://standards.buildingsmart.org/IDS\">\n",
            "  <specifications>\n",
            "    <specification name=\"WallsHaveName\" ifcVersion=\"IFC4\">\n",
            "      <applicability minOccurs=\"1\" maxOccurs=\"unbounded\">\n",
            "        <entity><name><simpleValue>IFCWALL</simpleValue></name></entity>\n",
            "      </applicability>\n",
            "      <requirements>\n",
            "        <attribute cardinality=\"required\">\n",
            "          <name><simpleValue>Name</simpleValue></name>\n",
            "        </attribute>\n",
            "      </requirements>\n",
            "    </specification>\n",
            "  </specifications>\n",
            "</ids>\n",
        );
        std::fs::write(&ifc_path, ifc_step)?;
        std::fs::write(&ids_path, ids_xml)?;

        let val_out = run_command(parse(&["validate", &ifc_str, &ids_str, "--json"])?)?;
        assert_eq!(val_out.exit_code, ExitCode::Success.as_u8());
        let val_json: Value = serde_json::from_str(&val_out.stdout)?;
        assert_eq!(val_json.get("status").and_then(Value::as_str), Some("PASS"));

        let ifc_info_out = run_command(parse(&["info", &ifc_str, "--json"])?)?;
        assert_eq!(ifc_info_out.exit_code, ExitCode::Success.as_u8());
        let ifc_info_json: Value = serde_json::from_str(&ifc_info_out.stdout)?;
        assert_eq!(
            ifc_info_json.get("entity_count").and_then(Value::as_u64),
            Some(2)
        );
        Ok(())
    }

    #[test]
    fn check_boq_baseline_and_apply_commands_work_end_to_end() -> Result<(), CliError> {
        let tmp = TempTestDir::create("check_vo")?;
        let base_path = tmp.path().join("base.aecr");
        let rev_path = tmp.path().join("rev.aecr");
        let cmds_path = tmp.path().join("cmds.json");
        let dxf_path = tmp.path().join("sheet.dxf");
        let compliance_path = tmp.path().join("compliance.json");

        let base_str = base_path.to_string_lossy().into_owned();
        let rev_str = rev_path.to_string_lossy().into_owned();
        let cmds_str = cmds_path.to_string_lossy().into_owned();
        let dxf_str = dxf_path.to_string_lossy().into_owned();
        let comp_str = compliance_path.to_string_lossy().into_owned();

        let _ = run_command(parse(&["init", &base_str, "--name", "VO Project"])?)?;
        std::fs::copy(&base_path, &rev_path)?;

        let commands = vec![Command::UpsertNode {
            node: PigNode {
                id: NodeId(10),
                guid: ElementGuid::from_seed(b"vo-slab-10"),
                name: "slab-10".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 0.0, 0.0],
                    size: [2.0, 2.0, 0.25],
                },
                content_hash: ContentHash::ZERO,
            },
        }];
        std::fs::write(&cmds_path, serde_json::to_string_pretty(&commands)?)?;

        let apply_out = run_command(parse(&["apply", &rev_str, "--commands", &cmds_str])?)?;
        assert_eq!(apply_out.exit_code, ExitCode::Success.as_u8());

        let vo_out = run_command(parse(&[
            "boq",
            &rev_str,
            "--format",
            "csv",
            "--baseline",
            &base_str,
        ])?)?;
        assert_eq!(vo_out.exit_code, ExitCode::Success.as_u8());
        assert!(vo_out.stdout.contains("added"));
        assert!(vo_out.stdout.contains("JKR-CONC-G25"));

        let dxf_out = run_command(parse(&[
            "draw", &rev_str, "--format", "dxf-r12", "--out", &dxf_str,
        ])?)?;
        assert_eq!(dxf_out.exit_code, ExitCode::Success.as_u8());
        let dxf_text = std::fs::read_to_string(&dxf_path)?;
        assert!(dxf_text.contains("AC1009"));

        let pass_input = BuildingComplianceInput {
            project_name: "Check Tower".to_owned(),
            jurisdiction: JurisdictionTrack::PeninsularUbbl,
            local_authority: LocalAuthorityOverlay::Default,
            purpose_group: PurposeGroup::Office,
            topmost_occupied_floor_m: 12.0,
            sprinklered: false,
            has_fire_lift: false,
            has_dry_riser: false,
            has_wet_riser: false,
            compartments: Vec::new(),
            escape_routes: Vec::new(),
            staircases: vec![
                StaircaseInput {
                    element_id: "ST-1".to_owned(),
                    node_id: None,
                    global_id: None,
                    clear_width_mm: 1150.0,
                },
                StaircaseInput {
                    element_id: "ST-2".to_owned(),
                    node_id: None,
                    global_id: None,
                    clear_width_mm: 1150.0,
                },
            ],
            doors: Vec::new(),
            corridors: Vec::new(),
            ramps: Vec::new(),
            accessible_toilets: Vec::new(),
            habitable_rooms: Vec::new(),
        };
        std::fs::write(&compliance_path, serde_json::to_string_pretty(&pass_input)?)?;

        let pass_out = run_command(parse(&["check", &comp_str, "--promote-shared"])?)?;
        assert_eq!(pass_out.exit_code, ExitCode::Success.as_u8());
        let pass_json: Value = serde_json::from_str(&pass_out.stdout)?;
        assert_eq!(
            pass_json
                .pointer("/promotion_gate/allowed")
                .and_then(Value::as_bool),
            Some(true)
        );

        let mut fail_input = pass_input;
        fail_input.staircases[0].clear_width_mm = 900.0;
        std::fs::write(&compliance_path, serde_json::to_string_pretty(&fail_input)?)?;

        let fail_out = run_command(parse(&["check", &comp_str, "--promote-shared"])?)?;
        assert_eq!(fail_out.exit_code, ExitCode::CheckFailed.as_u8());
        let fail_json: Value = serde_json::from_str(&fail_out.stdout)?;
        assert_eq!(
            fail_json
                .pointer("/promotion_gate/allowed")
                .and_then(Value::as_bool),
            Some(false)
        );
        Ok(())
    }
}
