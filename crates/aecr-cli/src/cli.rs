//! Zero-dependency CLI argument parser and subcommand dispatcher for `aecr`.

use std::path::PathBuf;

use aecr_codes::JurisdictionId;
use aecr_cost::RegionCode;
use aecr_draw::SheetFormat;

use crate::commands::{
    BbsFormat, BoqFormat, CommandOutput, ExitCode, ExportFormat, cmd_apply, cmd_bbs, cmd_boq,
    cmd_check, cmd_clash, cmd_dossier, cmd_draw, cmd_export, cmd_info, cmd_init, cmd_validate,
};
use crate::error::CliError;
use crate::project::DEFAULT_RATE_PACK;

const DEFAULT_CONTAINER_CODE: &str = "PRJ1-ARC-ZZ-01-M3-A-0001";
const DEFAULT_ACTOR: &str = "aecr-cli";

/// Parsed CLI subcommand and validated arguments.
#[derive(Debug, Clone, PartialEq)]
pub enum CliCommand {
    /// Initialize a new `.aecr` project file.
    Init {
        /// Output `.aecr` file path.
        out_path: PathBuf,
        /// Human-readable project name.
        name: String,
        /// ISO 19650-2 7-field container identifier string.
        container_code: String,
        /// Regional pricing code for rate scaling.
        region: RegionCode,
        /// Built-in rate pack identifier or JSON file path recorded on the project.
        rate_pack: String,
        /// Governing statutory jurisdiction identifier.
        jurisdiction: JurisdictionId,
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
    /// Compile a deterministic Bill of Quantities.
    Boq {
        /// Input `.aecr` project or `ElementInput` JSON array path.
        input_path: PathBuf,
        /// Optional region code override for regional rate scaling.
        region: Option<RegionCode>,
        /// Optional built-in rate pack identifier or path to a JSON rate pack file.
        rate_pack: Option<String>,
        /// Output format (`json`, `csv`, or `xlsx`).
        format: BoqFormat,
        /// Optional baseline `.aecr`, element JSON, or `BoqDocument` path for VO diffing.
        baseline_path: Option<PathBuf>,
        /// Optional output file path (required for `xlsx`).
        out_path: Option<PathBuf>,
    },
    /// Generate a BS 8666:2020 Bar Bending Schedule from an `.aecr` project or default RC frame.
    Bbs {
        /// Optional input `.aecr` project file path.
        project_path: Option<PathBuf>,
        /// Output format (`csv` or `json`).
        format: BbsFormat,
        /// Optional output file path (writes to stdout when omitted).
        out_path: Option<PathBuf>,
    },
    /// Export an ISO 19005-2 PDF/A-2b engineering calculation dossier from an `.aecr` project.
    Dossier {
        /// Input `.aecr` project file path.
        project_path: PathBuf,
        /// Output PDF/A-2b file path.
        out_path: PathBuf,
    },
    /// Export an `.aecr` project to IFC4.3, SAF JSON, EPANET `.inp`, or SWMM `.inp`.
    Export {
        /// Input `.aecr` project file path.
        project_path: PathBuf,
        /// Exchange format (`ifc`, `saf`, `epanet`, or `swmm`).
        format: ExportFormat,
        /// Output file path.
        out_path: PathBuf,
    },
    /// Evaluate statutory building-code compliance and optional ISO 19650 Shared promotion gate.
    Check {
        /// Input `BuildingComplianceInput` JSON file path.
        input_path: PathBuf,
        /// Optional statutory jurisdiction identifier override.
        jurisdiction_override: Option<JurisdictionId>,
        /// Optional built-in rule pack identifier or path to a JSON rule pack file.
        rule_pack: Option<String>,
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
    /// Run 3D multi-discipline clash detection across linked IFC4/4.3 models with optional BCF 3.0 export.
    Clash {
        /// Architectural IFC4 / IFC4.3 file path (`--arch`).
        arch_path: PathBuf,
        /// Structural IFC4 / IFC4.3 file path (`--struct`).
        struct_path: PathBuf,
        /// Optional MEP IFC4 / IFC4.3 file path (`--mep`).
        mep_path: Option<PathBuf>,
        /// Required clearance threshold in meters (`--clearance`, default `0.0`).
        clearance_m: f64,
        /// Optional output BCF 3.0 `.bcfzip` archive path (`--bcf-out`).
        bcf_out: Option<PathBuf>,
        /// Emit machine-readable JSON output when `true`.
        json: bool,
    },
    /// Run a synchronous JSON-RPC 2.0 MCP server over standard input and output.
    McpStdio {
        /// Optional `.aecr` project file path to load and persist committed edits.
        project_path: Option<PathBuf>,
        /// Actor identifier recorded on Command Bus transactions.
        actor: String,
        /// Automatically accept and commit staged proposals when `true`.
        auto_commit: bool,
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
  init <OUT.aecr> [--name <NAME>] [--container <CODE>] [--region <CODE>] [--rate-pack <ID>] [--jurisdiction <ID>]
  info <FILE.ifc|FILE.aecr> [--json]
  validate <MODEL.ifc> <SPEC.ids> [--json]
  boq <PROJECT.aecr|ELEMENTS.json> [--region <CODE>] [--rate-pack <ID|JSON>] [--format csv|json|xlsx] [--baseline <FILE>] [--out <OUT_FILE>]
  bbs [PROJECT.aecr] [--format csv|json] [--out <OUT_FILE>]
  dossier <PROJECT.aecr> --out <OUT.pdf>
  export <PROJECT.aecr> --format ifc|saf|epanet|swmm --out <OUT_FILE>
  check <COMPLIANCE.json> [--jurisdiction <ID>] [--rule-pack <ID|JSON>] [--promote-shared]
  draw <PROJECT.aecr> [--format svg|pdf|dxf-r12|dxf-r2000] --out <OUT_FILE>
  apply <PROJECT.aecr> (--commands <CMDS.json> | --ai-tool <CALL.json>) [--commit] [--actor <ID>]
  clash --arch <ARCH.ifc> --struct <STRUCT.ifc> [--mep <MEP.ifc>] [--clearance <M>] [--bcf-out <OUT.bcfzip>] [--json]
  mcp-stdio [--project <PROJECT.aecr>] [--actor <ID>] [--auto-commit]

Options:
  -h, --help       Show help text
  -V, --version    Show version

Defaults:
  init --region DEFAULT --rate-pack iso/generic --jurisdiction iso-baseline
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
        "bbs" => parse_bbs(iter),
        "dossier" => parse_dossier(iter),
        "export" => parse_export(iter),
        "check" => parse_check(iter),
        "draw" => parse_draw(iter),
        "apply" => parse_apply(iter),
        "clash" => parse_clash(iter),
        "mcp-stdio" => parse_mcp_stdio(iter),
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
            region,
            rate_pack,
            jurisdiction,
        } => cmd_init(
            &out_path,
            &name,
            &container_code,
            region,
            &rate_pack,
            jurisdiction,
        ),
        CliCommand::Info { path, json } => cmd_info(&path, json),
        CliCommand::Validate {
            ifc_path,
            ids_path,
            json,
        } => cmd_validate(&ifc_path, &ids_path, json),
        CliCommand::Boq {
            input_path,
            region,
            rate_pack,
            format,
            baseline_path,
            out_path,
        } => cmd_boq(
            &input_path,
            region,
            rate_pack.as_deref(),
            format,
            baseline_path.as_deref(),
            out_path.as_deref(),
        ),
        CliCommand::Bbs {
            project_path,
            format,
            out_path,
        } => cmd_bbs(project_path.as_deref(), format, out_path.as_deref()),
        CliCommand::Dossier {
            project_path,
            out_path,
        } => cmd_dossier(&project_path, &out_path),
        CliCommand::Export {
            project_path,
            format,
            out_path,
        } => cmd_export(&project_path, format, &out_path),
        CliCommand::Check {
            input_path,
            jurisdiction_override,
            rule_pack,
            promote_shared,
        } => cmd_check(
            &input_path,
            jurisdiction_override,
            rule_pack.as_deref(),
            promote_shared,
        ),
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
        CliCommand::Clash {
            arch_path,
            struct_path,
            mep_path,
            clearance_m,
            bcf_out,
            json,
        } => cmd_clash(
            &arch_path,
            &struct_path,
            mep_path.as_deref(),
            clearance_m,
            bcf_out.as_deref(),
            json,
        ),
        CliCommand::McpStdio {
            project_path,
            actor,
            auto_commit,
        } => crate::mcp::run_mcp_stdio_cmd(project_path.as_deref(), &actor, auto_commit),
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
    let mut region = RegionCode::default_region();
    let mut rate_pack = DEFAULT_RATE_PACK.to_owned();
    let mut jurisdiction = JurisdictionId::iso_baseline();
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
                "--region" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    region = parse_region(&val)?;
                }
                "--rate-pack" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    rate_pack = parse_pack_arg(flag, &val)?;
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
        region,
        rate_pack,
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
    let mut region: Option<RegionCode> = None;
    let mut rate_pack: Option<String> = None;
    let mut format = BoqFormat::Json;
    let mut baseline_path: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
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
                "--region" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut region, parse_region(&val)?, flag)?;
                }
                "--rate-pack" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut rate_pack, parse_pack_arg(flag, &val)?, flag)?;
                }
                "--format" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    format = parse_boq_format(&val)?;
                }
                "--baseline" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut baseline_path, PathBuf::from(val), flag)?;
                }
                "--out" | "-o" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut out_path, PathBuf::from(val), flag)?;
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
    if format == BoqFormat::Xlsx && out_path.is_none() {
        return Err(CliError::Usage(
            "boq --format xlsx requires --out <OUT.xlsx>".to_owned(),
        ));
    }
    if format == BoqFormat::Xlsx && baseline_path.is_some() {
        return Err(CliError::Usage(
            "boq --format xlsx cannot be combined with --baseline".to_owned(),
        ));
    }
    Ok(CliCommand::Boq {
        input_path,
        region,
        rate_pack,
        format,
        baseline_path,
        out_path,
    })
}

fn parse_bbs(mut iter: impl Iterator<Item = String>) -> Result<CliCommand, CliError> {
    let mut project_path: Option<PathBuf> = None;
    let mut format = BbsFormat::Csv;
    let mut out_path: Option<PathBuf> = None;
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
                    format = parse_bbs_format(&val)?;
                }
                "--out" | "-o" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut out_path, PathBuf::from(val), flag)?;
                }
                _ => return Err(CliError::Usage(format!("unknown flag '{arg}' for bbs"))),
            }
        } else {
            push_positional(&mut project_path, PathBuf::from(arg), "bbs")?;
        }
    }

    Ok(CliCommand::Bbs {
        project_path,
        format,
        out_path,
    })
}

fn parse_dossier(mut iter: impl Iterator<Item = String>) -> Result<CliCommand, CliError> {
    let mut project_path: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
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
                _ => return Err(CliError::Usage(format!("unknown flag '{arg}' for dossier"))),
            }
        } else if project_path.is_none() {
            project_path = Some(PathBuf::from(arg));
        } else if out_path.is_none() {
            out_path = Some(PathBuf::from(arg));
        } else {
            return Err(CliError::Usage(format!(
                "unexpected extra positional argument '{arg}' for dossier"
            )));
        }
    }

    let project_path = project_path.ok_or_else(|| {
        CliError::Usage("dossier requires a project path (<PROJECT.aecr>)".to_owned())
    })?;
    let out_path = out_path.ok_or_else(|| {
        CliError::Usage("dossier requires an output path (--out <OUT.pdf>)".to_owned())
    })?;

    Ok(CliCommand::Dossier {
        project_path,
        out_path,
    })
}

fn parse_export(mut iter: impl Iterator<Item = String>) -> Result<CliCommand, CliError> {
    let mut project_path: Option<PathBuf> = None;
    let mut format: Option<ExportFormat> = None;
    let mut out_path: Option<PathBuf> = None;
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
                    set_once(&mut format, parse_export_format(&val)?, flag)?;
                }
                "--out" | "-o" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut out_path, PathBuf::from(val), flag)?;
                }
                _ => return Err(CliError::Usage(format!("unknown flag '{arg}' for export"))),
            }
        } else if project_path.is_none() {
            project_path = Some(PathBuf::from(arg));
        } else if out_path.is_none() {
            out_path = Some(PathBuf::from(arg));
        } else {
            return Err(CliError::Usage(format!(
                "unexpected extra positional argument '{arg}' for export"
            )));
        }
    }

    let project_path = project_path.ok_or_else(|| {
        CliError::Usage("export requires a project path (<PROJECT.aecr>)".to_owned())
    })?;
    let format = format.ok_or_else(|| {
        CliError::Usage("export requires --format <ifc|saf|epanet|swmm>".to_owned())
    })?;
    let out_path = out_path.ok_or_else(|| {
        CliError::Usage("export requires an output path (--out <OUT_FILE>)".to_owned())
    })?;

    Ok(CliCommand::Export {
        project_path,
        format,
        out_path,
    })
}

fn parse_check(mut iter: impl Iterator<Item = String>) -> Result<CliCommand, CliError> {
    let mut input_path: Option<PathBuf> = None;
    let mut jurisdiction_override: Option<JurisdictionId> = None;
    let mut rule_pack: Option<String> = None;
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
                "--rule-pack" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut rule_pack, parse_pack_arg(flag, &val)?, flag)?;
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
        rule_pack,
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

fn parse_clash(mut iter: impl Iterator<Item = String>) -> Result<CliCommand, CliError> {
    let mut arch_path: Option<PathBuf> = None;
    let mut struct_path: Option<PathBuf> = None;
    let mut mep_path: Option<PathBuf> = None;
    let mut clearance_m: f64 = 0.0;
    let mut bcf_out: Option<PathBuf> = None;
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
                "--arch" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut arch_path, PathBuf::from(val), flag)?;
                }
                "--struct" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut struct_path, PathBuf::from(val), flag)?;
                }
                "--mep" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut mep_path, PathBuf::from(val), flag)?;
                }
                "--clearance" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    let parsed: f64 = val.parse().map_err(|_| {
                        CliError::Usage(format!("invalid numeric value '{val}' for --clearance"))
                    })?;
                    if !parsed.is_finite() || parsed < 0.0 {
                        return Err(CliError::Usage(format!(
                            "--clearance must be finite and >= 0.0, got '{val}'"
                        )));
                    }
                    clearance_m = parsed;
                }
                "--bcf-out" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut bcf_out, PathBuf::from(val), flag)?;
                }
                "--json" => {
                    reject_inline_value(flag, inline)?;
                    json = true;
                }
                _ => return Err(CliError::Usage(format!("unknown flag '{arg}' for clash"))),
            }
        } else {
            return Err(CliError::Usage(format!(
                "unexpected positional argument '{arg}' for clash (use --arch, --struct, --mep)"
            )));
        }
    }

    let arch_path =
        arch_path.ok_or_else(|| CliError::Usage("clash requires --arch <ARCH.ifc>".to_owned()))?;
    let struct_path = struct_path
        .ok_or_else(|| CliError::Usage("clash requires --struct <STRUCT.ifc>".to_owned()))?;

    Ok(CliCommand::Clash {
        arch_path,
        struct_path,
        mep_path,
        clearance_m,
        bcf_out,
        json,
    })
}

fn parse_mcp_stdio(mut iter: impl Iterator<Item = String>) -> Result<CliCommand, CliError> {
    let mut project_path: Option<PathBuf> = None;
    let mut actor = DEFAULT_ACTOR.to_owned();
    let mut auto_commit = false;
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
                "--project" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut project_path, PathBuf::from(val), flag)?;
                }
                "--actor" => {
                    actor = take_value(flag, inline, &mut iter)?;
                    if actor.trim().is_empty() {
                        return Err(CliError::Usage("actor must not be empty".to_owned()));
                    }
                }
                "--auto-commit" => {
                    reject_inline_value(flag, inline)?;
                    auto_commit = true;
                }
                _ => {
                    return Err(CliError::Usage(format!(
                        "unknown flag '{arg}' for mcp-stdio"
                    )));
                }
            }
        } else {
            push_positional(&mut project_path, PathBuf::from(arg), "mcp-stdio")?;
        }
    }

    Ok(CliCommand::McpStdio {
        project_path,
        actor,
        auto_commit,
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

fn parse_region(raw: &str) -> Result<RegionCode, CliError> {
    Ok(RegionCode::new(raw)?)
}

fn parse_jurisdiction(raw: &str) -> Result<JurisdictionId, CliError> {
    Ok(JurisdictionId::parse(raw.trim())?)
}

fn parse_pack_arg(flag: &str, raw: &str) -> Result<String, CliError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::Usage(format!("flag '{flag}' must not be empty")));
    }
    Ok(trimmed.to_owned())
}

fn parse_boq_format(raw: &str) -> Result<BoqFormat, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "csv" => Ok(BoqFormat::Csv),
        "json" => Ok(BoqFormat::Json),
        "xlsx" => Ok(BoqFormat::Xlsx),
        _ => Err(CliError::Usage(format!(
            "unknown boq format '{raw}' (expected csv, json, or xlsx)"
        ))),
    }
}

fn parse_bbs_format(raw: &str) -> Result<BbsFormat, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "csv" => Ok(BbsFormat::Csv),
        "json" => Ok(BbsFormat::Json),
        _ => Err(CliError::Usage(format!(
            "unknown bbs format '{raw}' (expected csv or json)"
        ))),
    }
}

fn parse_export_format(raw: &str) -> Result<ExportFormat, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ifc" | "ifc43" | "ifc4.3" => Ok(ExportFormat::Ifc),
        "saf" | "saf-json" => Ok(ExportFormat::Saf),
        "epanet" | "epanet-inp" => Ok(ExportFormat::Epanet),
        "swmm" | "swmm-inp" => Ok(ExportFormat::Swmm),
        _ => Err(CliError::Usage(format!(
            "unknown export format '{raw}' (expected ifc, saf, epanet, or swmm)"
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
        AuthorityId, BuildingComplianceInput, ClauseCitation, JurisdictionId, LocalOverlayRule,
        ManualReviewClause, PurposeGroup, StaircaseInput, StatutoryRulePack,
    };
    use aecr_cost::{BoqDocument, CurrencyCode, RegionCode};
    use aecr_draw::SheetFormat;
    use aecr_pig::{Command, ContentHash, ElementGuid, NodeId, NodeKind, NodePayload, PigNode};
    use serde_json::Value;

    use super::{CliCommand, help_text, parse_args, run_command};
    use crate::commands::{BbsFormat, BoqFormat, ExitCode, ExportFormat};
    use crate::error::CliError;
    use crate::project::DEFAULT_RATE_PACK;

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

    fn base_compliance_input(
        project_name: &str,
        jurisdiction: JurisdictionId,
        local_authority: AuthorityId,
        stair_width_mm: f64,
    ) -> BuildingComplianceInput {
        BuildingComplianceInput {
            project_name: project_name.to_owned(),
            jurisdiction,
            local_authority,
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
                    clear_width_mm: stair_width_mm,
                },
                StaircaseInput {
                    element_id: "ST-2".to_owned(),
                    node_id: None,
                    global_id: None,
                    clear_width_mm: stair_width_mm,
                },
            ],
            doors: Vec::new(),
            corridors: Vec::new(),
            ramps: Vec::new(),
            accessible_toilets: Vec::new(),
            habitable_rooms: Vec::new(),
        }
    }

    #[test]
    fn parses_all_subcommands_help_version_and_rejects_invalid_flags() -> Result<(), CliError> {
        let help = help_text();
        assert!(help.contains("--region"));
        assert!(help.contains("--rate-pack"));
        assert!(help.contains("--rule-pack"));
        assert!(help.contains("--jurisdiction"));
        assert!(help.contains("DEFAULT"));
        assert!(help.contains("iso/generic"));
        assert!(help.contains("iso-baseline"));

        assert_eq!(parse(&["--help"])?, CliCommand::Help);
        assert_eq!(parse(&["-h"])?, CliCommand::Help);
        assert_eq!(parse(&["--version"])?, CliCommand::Version);
        assert_eq!(parse(&["-V"])?, CliCommand::Version);

        assert_eq!(
            parse(&["init", "default.aecr"])?,
            CliCommand::Init {
                out_path: PathBuf::from("default.aecr"),
                name: "default".to_owned(),
                container_code: "PRJ1-ARC-ZZ-01-M3-A-0001".to_owned(),
                region: RegionCode::default_region(),
                rate_pack: DEFAULT_RATE_PACK.to_owned(),
                jurisdiction: JurisdictionId::iso_baseline(),
            }
        );

        assert_eq!(
            parse(&[
                "init",
                "demo.aecr",
                "--name",
                "Demo Tower",
                "--container",
                "PRJ1-ARC-ZZ-01-M3-A-0001",
                "--region",
                "my-13",
                "--rate-pack",
                "my/jkr-building",
                "--jurisdiction",
                "my-sarawak-sbo",
            ])?,
            CliCommand::Init {
                out_path: PathBuf::from("demo.aecr"),
                name: "Demo Tower".to_owned(),
                container_code: "PRJ1-ARC-ZZ-01-M3-A-0001".to_owned(),
                region: RegionCode::new("MY-13")?,
                rate_pack: "my/jkr-building".to_owned(),
                jurisdiction: JurisdictionId::new("my-sarawak-sbo")?,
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
                "--region",
                "us-ca",
                "--rate-pack",
                "custom_rates.json",
                "--format",
                "csv",
                "--baseline",
                "base.aecr",
            ])?,
            CliCommand::Boq {
                input_path: PathBuf::from("demo.aecr"),
                region: Some(RegionCode::new("US-CA")?),
                rate_pack: Some("custom_rates.json".to_owned()),
                format: BoqFormat::Csv,
                baseline_path: Some(PathBuf::from("base.aecr")),
                out_path: None,
            }
        );

        assert_eq!(
            parse(&[
                "check",
                "building.json",
                "--jurisdiction",
                "my-peninsular-ubbl",
                "--rule-pack",
                "custom_rules.json",
                "--promote-shared",
            ])?,
            CliCommand::Check {
                input_path: PathBuf::from("building.json"),
                jurisdiction_override: Some(JurisdictionId::new("my-peninsular-ubbl")?),
                rule_pack: Some("custom_rules.json".to_owned()),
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

        assert_eq!(
            parse(&["mcp-stdio"])?,
            CliCommand::McpStdio {
                project_path: None,
                actor: "aecr-cli".to_owned(),
                auto_commit: false,
            }
        );
        assert_eq!(
            parse(&[
                "mcp-stdio",
                "--project",
                "demo.aecr",
                "--actor",
                "mcp-agent",
                "--auto-commit",
            ])?,
            CliCommand::McpStdio {
                project_path: Some(PathBuf::from("demo.aecr")),
                actor: "mcp-agent".to_owned(),
                auto_commit: true,
            }
        );
        assert!(matches!(
            parse(&["mcp-stdio", "--unknown"]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            parse(&["mcp-stdio", "--auto-commit=true"]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            parse(&["mcp-stdio", "--actor", "   "]),
            Err(CliError::Usage(_))
        ));

        assert!(matches!(parse(&[]), Err(CliError::Usage(_))));
        assert!(matches!(parse(&["bogus"]), Err(CliError::Usage(_))));
        assert!(matches!(
            parse(&["init", "a.aecr", "--unknown"]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            parse(&["init", "a.aecr", "--region", "x"]),
            Err(CliError::Cost(_))
        ));
        assert!(matches!(
            parse(&["init", "a.aecr", "--jurisdiction", "Bad-Upper"]),
            Err(CliError::Code(_))
        ));
        assert!(matches!(
            parse(&["init", "a.aecr", "--rate-pack", "   "]),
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
            parse(&["boq", "a.aecr", "--rate-pack", ""]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            parse(&["check", "b.json", "--rule-pack", ""]),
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
        let query_tool_path = tmp.path().join("query_tool.json");
        let svg_path = tmp.path().join("plan.svg");
        let pdf_path = tmp.path().join("plan.pdf");
        let ifc_path = tmp.path().join("minimal.ifc");
        let ids_path = tmp.path().join("minimal.ids");

        let proj_str = project_path.to_string_lossy().into_owned();
        let tool_str = tool_path.to_string_lossy().into_owned();
        let query_tool_str = query_tool_path.to_string_lossy().into_owned();
        let svg_str = svg_path.to_string_lossy().into_owned();
        let pdf_str = pdf_path.to_string_lossy().into_owned();
        let ifc_str = ifc_path.to_string_lossy().into_owned();
        let ids_str = ids_path.to_string_lossy().into_owned();

        // 1. init creates .aecr project with neutral global defaults (DEFAULT, iso/generic, iso-baseline)
        let init_out = run_command(parse(&[
            "init",
            &proj_str,
            "--name",
            "CLI E2E Tower",
            "--container",
            "PRJ1-ARC-ZZ-01-M3-A-0001",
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
        assert_eq!(
            dry_json
                .pointer("/preview/estimated_cost_delta_minor")
                .and_then(Value::as_i64),
            Some(58_000)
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

        // Read-only AI tools query global iso/generic rates and iso-baseline code thresholds
        let rate_query = AiToolCall::QueryCostRate {
            rate_code: "ISO-CONC-C25".to_owned(),
            region: RegionCode::default_region(),
        };
        std::fs::write(&query_tool_path, serde_json::to_string_pretty(&rate_query)?)?;
        let rate_out = run_command(parse(&["apply", &proj_str, "--ai-tool", &query_tool_str])?)?;
        assert_eq!(rate_out.exit_code, ExitCode::Success.as_u8());
        let rate_json: Value = serde_json::from_str(&rate_out.stdout)?;
        assert_eq!(
            rate_json.get("tool").and_then(Value::as_str),
            Some("query_cost_rate")
        );

        let code_query = AiToolCall::QueryCodeThresholds {
            jurisdiction: JurisdictionId::iso_baseline(),
            purpose_group: PurposeGroup::Office,
        };
        std::fs::write(&query_tool_path, serde_json::to_string_pretty(&code_query)?)?;
        let code_out = run_command(parse(&["apply", &proj_str, "--ai-tool", &query_tool_str])?)?;
        assert_eq!(code_out.exit_code, ExitCode::Success.as_u8());
        let code_json: Value = serde_json::from_str(&code_out.stdout)?;
        assert_eq!(
            code_json.get("tool").and_then(Value::as_str),
            Some("query_code_thresholds")
        );

        // 3. info reads back the updated .aecr file with global defaults and node_count == 1
        let info_out = run_command(parse(&["info", &proj_str, "--json"])?)?;
        assert_eq!(info_out.exit_code, ExitCode::Success.as_u8());
        let info_json: Value = serde_json::from_str(&info_out.stdout)?;
        assert_eq!(info_json.get("node_count").and_then(Value::as_u64), Some(1));
        assert_eq!(
            info_json.get("region").and_then(Value::as_str),
            Some("DEFAULT")
        );
        assert_eq!(
            info_json.get("rate_pack").and_then(Value::as_str),
            Some("iso/generic")
        );
        assert_eq!(
            info_json.get("jurisdiction").and_then(Value::as_str),
            Some("iso-baseline")
        );

        // 4. boq compiles deterministic USD BOQ from the .aecr project
        let boq_csv = run_command(parse(&["boq", &proj_str, "--format", "csv"])?)?;
        assert_eq!(boq_csv.exit_code, ExitCode::Success.as_u8());
        assert!(boq_csv.stdout.contains("ISO-CONC-C25"));
        assert!(boq_csv.stdout.contains(",145.00,580.00,USD,"));

        let boq_json = run_command(parse(&["boq", &proj_str, "--format", "json"])?)?;
        assert_eq!(boq_json.exit_code, ExitCode::Success.as_u8());
        let doc: BoqDocument = serde_json::from_str(&boq_json.stdout)?;
        assert_eq!(doc.currency, CurrencyCode::usd());
        assert_eq!(doc.region, RegionCode::default_region());
        assert_eq!(doc.total_minor, 58_000);
        assert_eq!(doc.total_formatted(), "580.00");

        // 5. draw --format svg and --format pdf write valid SVG and %PDF-1.4 files
        let svg_out = run_command(parse(&[
            "draw", &proj_str, "--format", "svg", "--out", &svg_str,
        ])?)?;
        assert_eq!(svg_out.exit_code, ExitCode::Success.as_u8());
        let svg_text = std::fs::read_to_string(&svg_path)?;
        assert!(svg_text.contains("<svg"));
        assert!(svg_text.contains("iso-baseline"));
        assert!(svg_text.contains("DEFAULT"));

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
        assert!(vo_out.stdout.contains("ISO-CONC-C25"));
        assert!(vo_out.stdout.contains(",145.00,USD"));

        let dxf_out = run_command(parse(&[
            "draw", &rev_str, "--format", "dxf-r12", "--out", &dxf_str,
        ])?)?;
        assert_eq!(dxf_out.exit_code, ExitCode::Success.as_u8());
        let dxf_text = std::fs::read_to_string(&dxf_path)?;
        assert!(dxf_text.contains("AC1009"));

        let pass_input = base_compliance_input(
            "Check Tower",
            JurisdictionId::iso_baseline(),
            AuthorityId::default_authority(),
            1150.0,
        );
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

    #[test]
    fn regional_and_custom_json_packs_work_across_boq_and_check() -> Result<(), CliError> {
        let tmp = TempTestDir::create("packs")?;
        let proj_path = tmp.path().join("regional.aecr");
        let cmds_path = tmp.path().join("cmds.json");
        let custom_rates_path = tmp.path().join("custom_rates.json");
        let regional_check_path = tmp.path().join("regional_check.json");
        let custom_rules_path = tmp.path().join("custom_rules.json");
        let custom_check_path = tmp.path().join("custom_check.json");

        let proj_str = proj_path.to_string_lossy().into_owned();
        let cmds_str = cmds_path.to_string_lossy().into_owned();
        let custom_rates_str = custom_rates_path.to_string_lossy().into_owned();
        let regional_check_str = regional_check_path.to_string_lossy().into_owned();
        let custom_rules_str = custom_rules_path.to_string_lossy().into_owned();
        let custom_check_str = custom_check_path.to_string_lossy().into_owned();

        // 1. Regional project init + BOQ using built-in my/jkr-building and region overrides
        let init_out = run_command(parse(&[
            "init",
            &proj_str,
            "--name",
            "Regional Tower",
            "--region",
            "MY-10",
            "--rate-pack",
            "my/jkr-building",
            "--jurisdiction",
            "my-peninsular-ubbl",
        ])?)?;
        assert_eq!(init_out.exit_code, ExitCode::Success.as_u8());

        let commands = vec![Command::UpsertNode {
            node: PigNode {
                id: NodeId(1),
                guid: ElementGuid::from_seed(b"reg-slab-1"),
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
        }];
        std::fs::write(&cmds_path, serde_json::to_string_pretty(&commands)?)?;
        let _ = run_command(parse(&["apply", &proj_str, "--commands", &cmds_str])?)?;

        let my10_out = run_command(parse(&["boq", &proj_str, "--format", "json"])?)?;
        assert_eq!(my10_out.exit_code, ExitCode::Success.as_u8());
        let my10_doc: BoqDocument = serde_json::from_str(&my10_out.stdout)?;
        assert_eq!(my10_doc.currency, CurrencyCode::new("MYR")?);
        assert_eq!(my10_doc.region, RegionCode::new("MY-10")?);
        assert_eq!(my10_doc.total_minor, 138_000);
        assert_eq!(my10_doc.total_formatted(), "1380.00");

        let my13_csv = run_command(parse(&[
            "boq", &proj_str, "--region", "MY-13", "--format", "csv",
        ])?)?;
        assert_eq!(my13_csv.exit_code, ExitCode::Success.as_u8());
        assert!(my13_csv.stdout.contains("JKR-CONC-G25"));
        assert!(my13_csv.stdout.contains(",414.00,1656.00,MYR,"));

        // 2. BOQ loading a custom JSON rate pack from disk with custom region factor
        let custom_rates_json = r#"{
            "pack_id": "csi-custom-test",
            "edition": "CSI Custom Test Edition",
            "citation": "CSI MasterFormat",
            "currency": "USD",
            "region_factors_bps": {
                "DEFAULT": 10000,
                "US-CA": 11000
            },
            "items": [
                {
                    "code": "CSI-03-CONC",
                    "standard": "CSI",
                    "section": "concrete_work",
                    "description": "Cast-in-place structural concrete",
                    "unit": "m3",
                    "base_rate_minor": 20000,
                    "citation": "CSI 03 30 00"
                }
            ]
        }"#;
        std::fs::write(&custom_rates_path, custom_rates_json)?;

        let custom_boq_out = run_command(parse(&[
            "boq",
            &proj_str,
            "--rate-pack",
            &custom_rates_str,
            "--region",
            "US-CA",
            "--format",
            "json",
        ])?)?;
        assert_eq!(custom_boq_out.exit_code, ExitCode::Success.as_u8());
        let custom_doc: BoqDocument = serde_json::from_str(&custom_boq_out.stdout)?;
        assert_eq!(custom_doc.region, RegionCode::new("US-CA")?);
        assert_eq!(custom_doc.total_minor, 88_000);
        assert_eq!(custom_doc.total_formatted(), "880.00");
        assert_eq!(custom_doc.lines[0].rate_code, "CSI-03-CONC");

        // 3. Statutory compliance check loading built-in regional pack my-peninsular-ubbl
        let ubbl_input = base_compliance_input(
            "Regional UBBL Tower",
            JurisdictionId::new("my-peninsular-ubbl")?,
            AuthorityId::new("dbkl")?,
            1150.0,
        );
        std::fs::write(
            &regional_check_path,
            serde_json::to_string_pretty(&ubbl_input)?,
        )?;
        let ubbl_out = run_command(parse(&[
            "check",
            &regional_check_str,
            "--rule-pack",
            "my-peninsular-ubbl",
        ])?)?;
        assert_eq!(ubbl_out.exit_code, ExitCode::Success.as_u8());
        assert!(ubbl_out.stdout.contains("my-peninsular-ubbl"));
        assert!(ubbl_out.stdout.contains("PSP_DBKL_OSC_SETBACK"));
        assert!(
            ubbl_out
                .stdout
                .contains("Uniform Building By-Laws 1984 (2021 Amendment)")
        );

        // 4. Statutory compliance check loading a custom JSON rule pack file
        let mut eu_pack = StatutoryRulePack::builtin("iso-baseline")?;
        eu_pack.jurisdiction = JurisdictionId::new("eu-sample")?;
        eu_pack.pack_name = "EU Sample Rule Pack".to_owned();
        eu_pack
            .supported_authorities
            .push(AuthorityId::new("de-berlin")?);
        if let Some(office_stair) = eu_pack
            .fire_safety
            .staircases
            .get_mut(&PurposeGroup::Office)
        {
            office_stair.min_clear_width_mm = 1250.0;
        }
        eu_pack.local_authority_overlays.insert(
            "de-berlin".to_owned(),
            LocalOverlayRule {
                authority_name: "Berlin Bauaufsicht".to_owned(),
                manual_review_clauses: vec![ManualReviewClause {
                    rule_id: "EU_BERLIN_SOLAR_ROOF".to_owned(),
                    citation: ClauseCitation::new(
                        "Berlin Building Directive",
                        "Article 12",
                        "2025 Edition",
                    ),
                    min_topmost_floor_m: None,
                    purpose_groups: Vec::new(),
                    required: "Municipal solar PV endorsement".to_owned(),
                    message: "Verify solar PV allocation with Berlin Bauaufsicht.".to_owned(),
                }],
            },
        );
        std::fs::write(&custom_rules_path, serde_json::to_string_pretty(&eu_pack)?)?;

        let eu_fail_input = base_compliance_input(
            "EU Sample Building",
            JurisdictionId::new("eu-sample")?,
            AuthorityId::new("de-berlin")?,
            1150.0,
        );
        std::fs::write(
            &custom_check_path,
            serde_json::to_string_pretty(&eu_fail_input)?,
        )?;
        let eu_fail_out = run_command(parse(&[
            "check",
            &custom_check_str,
            "--rule-pack",
            &custom_rules_str,
        ])?)?;
        assert_eq!(eu_fail_out.exit_code, ExitCode::CheckFailed.as_u8());
        assert!(eu_fail_out.stdout.contains("FIRE_STAIRCASE_WIDTH"));
        assert!(eu_fail_out.stdout.contains("EU_BERLIN_SOLAR_ROOF"));

        let mut eu_pass_input = eu_fail_input;
        eu_pass_input.staircases[0].clear_width_mm = 1300.0;
        eu_pass_input.staircases[1].clear_width_mm = 1300.0;
        std::fs::write(
            &custom_check_path,
            serde_json::to_string_pretty(&eu_pass_input)?,
        )?;
        let eu_pass_out = run_command(parse(&[
            "check",
            &custom_check_str,
            "--jurisdiction",
            "eu-sample",
            "--rule-pack",
            &custom_rules_str,
        ])?)?;
        assert_eq!(eu_pass_out.exit_code, ExitCode::Success.as_u8());
        Ok(())
    }

    #[test]
    fn boq_xlsx_bbs_dossier_and_analytical_exports_work_end_to_end() -> Result<(), CliError> {
        let dir = TempTestDir::create("exports")?;
        let proj_path = dir.path().join("frame.aecr");
        let cmds_path = dir.path().join("frame_cmds.json");
        let xlsx_path = dir.path().join("boq.xlsx");
        let bbs_csv_path = dir.path().join("bbs.csv");
        let dossier_path = dir.path().join("dossier.pdf");
        let ifc_path = dir.path().join("model.ifc");
        let saf_path = dir.path().join("model.saf.json");
        let epanet_path = dir.path().join("network.inp");
        let swmm_path = dir.path().join("storm.inp");

        let proj_str = proj_path.to_string_lossy().into_owned();
        let cmds_str = cmds_path.to_string_lossy().into_owned();
        let xlsx_str = xlsx_path.to_string_lossy().into_owned();
        let bbs_csv_str = bbs_csv_path.to_string_lossy().into_owned();
        let dossier_str = dossier_path.to_string_lossy().into_owned();
        let ifc_str = ifc_path.to_string_lossy().into_owned();
        let saf_str = saf_path.to_string_lossy().into_owned();
        let epanet_str = epanet_path.to_string_lossy().into_owned();
        let swmm_str = swmm_path.to_string_lossy().into_owned();

        let _ = run_command(parse(&["init", &proj_str, "--name", "RC Frame"])?)?;

        let commands = vec![
            Command::UpsertNode {
                node: PigNode {
                    id: NodeId(1),
                    guid: ElementGuid::from_seed(b"rc-frame-col-1"),
                    name: "Column C1".to_owned(),
                    kind: NodeKind::SolidFeature,
                    inputs: Vec::new(),
                    anchors: Vec::new(),
                    payload: NodePayload::CylinderSolid {
                        origin: [0.0, 0.0, 0.0],
                        axis: [0.0, 0.0, 1.0],
                        radius: 0.24,
                        height: 3.2,
                    },
                    content_hash: ContentHash::ZERO,
                },
            },
            Command::UpsertNode {
                node: PigNode {
                    id: NodeId(2),
                    guid: ElementGuid::from_seed(b"rc-frame-beam-1"),
                    name: "Primary Beam BM-01".to_owned(),
                    kind: NodeKind::SolidFeature,
                    inputs: Vec::new(),
                    anchors: Vec::new(),
                    payload: NodePayload::BoxSolid {
                        origin: [0.0, 0.0, 3.2],
                        size: [6.0, 0.3, 0.45],
                    },
                    content_hash: ContentHash::ZERO,
                },
            },
        ];
        std::fs::write(&cmds_path, serde_json::to_string_pretty(&commands)?)?;
        let _ = run_command(parse(&["apply", &proj_str, "--commands", &cmds_str])?)?;

        // 1. BOQ --format xlsx
        let xlsx_cmd = parse(&["boq", &proj_str, "--format", "xlsx", "--out", &xlsx_str])?;
        assert_eq!(
            xlsx_cmd,
            CliCommand::Boq {
                input_path: proj_path.clone(),
                region: None,
                rate_pack: None,
                format: BoqFormat::Xlsx,
                baseline_path: None,
                out_path: Some(xlsx_path.clone()),
            }
        );
        let xlsx_out = run_command(xlsx_cmd)?;
        assert_eq!(xlsx_out.exit_code, ExitCode::Success.as_u8());
        let xlsx_bytes = std::fs::read(&xlsx_path)?;
        assert!(xlsx_bytes.starts_with(b"PK\x03\x04"));
        assert!(parse(&["boq", &proj_str, "--format", "xlsx"]).is_err());

        // 2. BBS CSV (file) and JSON (stdout, default demo frame)
        let bbs_cmd = parse(&["bbs", &proj_str, "--format", "csv", "--out", &bbs_csv_str])?;
        assert_eq!(
            bbs_cmd,
            CliCommand::Bbs {
                project_path: Some(proj_path.clone()),
                format: BbsFormat::Csv,
                out_path: Some(bbs_csv_path.clone()),
            }
        );
        let bbs_out = run_command(bbs_cmd)?;
        assert_eq!(bbs_out.exit_code, ExitCode::Success.as_u8());
        let bbs_csv = std::fs::read_to_string(&bbs_csv_path)?;
        assert!(bbs_csv.starts_with("member_ref,bar_mark,type_size,"));
        assert!(bbs_csv.contains("C1,01,"));
        assert!(bbs_csv.contains("BM-01,03,"));

        let bbs_demo = run_command(parse(&["bbs", "--format", "json"])?)?;
        assert_eq!(bbs_demo.exit_code, ExitCode::Success.as_u8());
        let bbs_json: Value = serde_json::from_str(&bbs_demo.stdout)?;
        assert!(bbs_json["total_mass_kg"].as_f64().unwrap_or(0.0) > 0.0);

        // 3. Dossier PDF/A-2b
        let dossier_out = run_command(parse(&["dossier", &proj_str, "--out", &dossier_str])?)?;
        assert_eq!(dossier_out.exit_code, ExitCode::Success.as_u8());
        let dossier_bytes = std::fs::read(&dossier_path)?;
        assert!(dossier_bytes.starts_with(b"%PDF-1.7"));

        // 4. Export IFC4.3, SAF JSON, EPANET .inp, SWMM .inp
        let ifc_cmd = parse(&["export", &proj_str, "--format", "ifc", "--out", &ifc_str])?;
        assert_eq!(
            ifc_cmd,
            CliCommand::Export {
                project_path: proj_path.clone(),
                format: ExportFormat::Ifc,
                out_path: ifc_path.clone(),
            }
        );
        let _ = run_command(ifc_cmd)?;
        assert!(std::fs::read_to_string(&ifc_path)?.contains("ISO-10303-21;"));

        let _ = run_command(parse(&[
            "export", &proj_str, "--format", "saf", "--out", &saf_str,
        ])?)?;
        let saf_val: Value = serde_json::from_str(&std::fs::read_to_string(&saf_path)?)?;
        assert_eq!(saf_val["project"]["name"], "RC Frame");

        let _ = run_command(parse(&[
            "export",
            &proj_str,
            "--format",
            "epanet",
            "--out",
            &epanet_str,
        ])?)?;
        assert!(std::fs::read_to_string(&epanet_path)?.contains("[TITLE]"));

        let _ = run_command(parse(&[
            "export", &proj_str, "--format", "swmm", "--out", &swmm_str,
        ])?)?;
        assert!(std::fs::read_to_string(&swmm_path)?.contains("[SUBCATCHMENTS]"));
        Ok(())
    }

    #[test]
    fn clash_command_detects_ifc_clashes_and_writes_bcf3_zip() -> Result<(), CliError> {
        let dir = TempTestDir::create("clash")?;
        let arch_proj = dir.path().join("arch.aecr");
        let struct_proj = dir.path().join("struct.aecr");
        let arch_cmds = dir.path().join("arch_cmds.json");
        let struct_cmds = dir.path().join("struct_cmds.json");
        let arch_ifc = dir.path().join("arch.ifc");
        let struct_ifc = dir.path().join("struct.ifc");
        let bcf_out = dir.path().join("clashes.bcfzip");

        let arch_proj_s = arch_proj.to_string_lossy().into_owned();
        let struct_proj_s = struct_proj.to_string_lossy().into_owned();
        let arch_cmds_s = arch_cmds.to_string_lossy().into_owned();
        let struct_cmds_s = struct_cmds.to_string_lossy().into_owned();
        let arch_ifc_s = arch_ifc.to_string_lossy().into_owned();
        let struct_ifc_s = struct_ifc.to_string_lossy().into_owned();
        let bcf_out_s = bcf_out.to_string_lossy().into_owned();

        let _ = run_command(parse(&["init", &arch_proj_s, "--name", "Arch Model"])?)?;
        let _ = run_command(parse(&["init", &struct_proj_s, "--name", "Struct Model"])?)?;

        let arch_nodes = vec![Command::UpsertNode {
            node: PigNode {
                id: NodeId(1),
                guid: ElementGuid::from_seed(b"cli-clash-arch-wall"),
                name: "Arch Partition Wall".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 0.0, 0.0],
                    size: [6.0, 0.30, 3.0],
                },
                content_hash: ContentHash::ZERO,
            },
        }];
        std::fs::write(&arch_cmds, serde_json::to_string_pretty(&arch_nodes)?)?;
        let _ = run_command(parse(&["apply", &arch_proj_s, "--commands", &arch_cmds_s])?)?;
        let _ = run_command(parse(&[
            "export",
            &arch_proj_s,
            "--format",
            "ifc",
            "--out",
            &arch_ifc_s,
        ])?)?;

        let struct_nodes = vec![Command::UpsertNode {
            node: PigNode {
                id: NodeId(1),
                guid: ElementGuid::from_seed(b"cli-clash-struct-beam"),
                name: "Struct Transfer Beam".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::BoxSolid {
                    origin: [2.0, -0.5, 2.2],
                    size: [0.4, 2.0, 0.5],
                },
                content_hash: ContentHash::ZERO,
            },
        }];
        std::fs::write(&struct_cmds, serde_json::to_string_pretty(&struct_nodes)?)?;
        let _ = run_command(parse(&[
            "apply",
            &struct_proj_s,
            "--commands",
            &struct_cmds_s,
        ])?)?;
        let _ = run_command(parse(&[
            "export",
            &struct_proj_s,
            "--format",
            "ifc",
            "--out",
            &struct_ifc_s,
        ])?)?;

        let clash_cmd = parse(&[
            "clash",
            "--arch",
            &arch_ifc_s,
            "--struct",
            &struct_ifc_s,
            "--clearance",
            "0.05",
            "--bcf-out",
            &bcf_out_s,
            "--json",
        ])?;
        assert_eq!(
            clash_cmd,
            CliCommand::Clash {
                arch_path: arch_ifc.clone(),
                struct_path: struct_ifc.clone(),
                mep_path: None,
                clearance_m: 0.05,
                bcf_out: Some(bcf_out.clone()),
                json: true,
            }
        );

        let out = run_command(clash_cmd)?;
        assert_eq!(out.exit_code, ExitCode::Success.as_u8());
        let val: Value = serde_json::from_str(&out.stdout)?;
        assert_eq!(val["report"]["active_total"].as_u64(), Some(1));
        assert_eq!(val["clashes"].as_array().map(Vec::len), Some(1));

        let bcf_bytes = std::fs::read(&bcf_out)?;
        assert!(bcf_bytes.starts_with(b"PK\x03\x04"));
        let topics = aecr::coordination::import_bcf3_zip(&bcf_bytes)?;
        assert_eq!(topics.len(), 1);
        assert_eq!(topics[0].status, "Active");
        assert!(topics[0].clash_point.is_some());

        // Also check human-readable summary output without --json.
        let human_out = run_command(parse(&[
            "clash",
            "--arch",
            &arch_ifc_s,
            "--struct",
            &struct_ifc_s,
        ])?)?;
        assert_eq!(human_out.exit_code, ExitCode::Success.as_u8());
        assert!(human_out.stdout.contains("Clash Coordination Summary"));
        assert!(human_out.stdout.contains("CLASH-0001"));
        Ok(())
    }
}
