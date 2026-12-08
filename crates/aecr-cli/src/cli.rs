//! Zero-dependency CLI argument parser and subcommand dispatcher for `aecr`.

use std::path::{Path, PathBuf};

use aecr_axp::{PlanRenderOptions, StillRenderOptions, is_loopback_host};
use aecr_codes::{JurisdictionId, StatutoryRulePack};
use aecr_cost::{RateBook, RegionCode};
use aecr_draw::SheetFormat;

use crate::commands::{
    BbsFormat, BoqFormat, CommandOutput, ExitCode, ExportFormat, RenderFormat,
    canonicalize_workspace_root, cmd_apply_scoped, cmd_audit_scoped, cmd_bbs, cmd_boq_scoped,
    cmd_check, cmd_clash, cmd_dossier_scoped, cmd_draw, cmd_export, cmd_info, cmd_init,
    cmd_plan_render_scoped, cmd_serve_scoped, cmd_still_render_scoped, cmd_validate,
    resolve_pack_spec_scoped, resolve_scoped_path,
};
use crate::error::CliError;
use crate::project::DEFAULT_RATE_PACK;

const DEFAULT_CONTAINER_CODE: &str = "PRJ1-ARC-ZZ-01-M3-A-0001";
const DEFAULT_ACTOR: &str = "aecr-cli";
const DEFAULT_SERVE_BIND: &str = "127.0.0.1:4100";

/// Operation permissions enforced when `--allow` is specified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionSet {
    /// Allows reading input files from disk.
    pub read: bool,
    /// Allows mutating project or model state.
    pub edit: bool,
    /// Allows writing or persisting output files to disk.
    pub save: bool,
}

impl Default for PermissionSet {
    fn default() -> Self {
        Self {
            read: true,
            edit: true,
            save: true,
        }
    }
}

impl PermissionSet {
    /// Parses a comma-separated list of `read`, `edit`, and `save` permissions.
    pub fn parse(raw: &str) -> Result<Self, CliError> {
        let mut perms = Self {
            read: false,
            edit: false,
            save: false,
        };
        for item in raw.split(',') {
            let token = item.trim().to_ascii_lowercase();
            if token.is_empty() {
                return Err(CliError::Usage(format!(
                    "invalid --allow list '{raw}' (expected comma-separated read, edit, save)"
                )));
            }
            match token.as_str() {
                "read" => perms.read = true,
                "edit" => perms.edit = true,
                "save" => perms.save = true,
                _ => {
                    return Err(CliError::Usage(format!(
                        "unknown --allow permission '{token}' (expected read, edit, or save)"
                    )));
                }
            }
        }
        Ok(perms)
    }
}

/// Optional leading workspace root and permission scope applied to a CLI invocation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CliScope {
    /// Optional workspace directory confining all file reads and writes.
    pub root: Option<PathBuf>,
    /// Allowed operation classes (`read`, `edit`, `save`).
    pub allow: PermissionSet,
}

/// Full CLI invocation combining leading global scope flags and the parsed subcommand.
#[derive(Debug, Clone, PartialEq)]
pub struct CliInvocation {
    /// Global workspace confinement and permission scope.
    pub scope: CliScope,
    /// Parsed subcommand and arguments.
    pub command: CliCommand,
}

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
    /// Render a headless 2D floor plan (SVG or PNG) from an `.aecr` project or demo model.
    PlanRender {
        /// Optional `.aecr` project file path (`None` renders the seeded demo model).
        project_path: Option<PathBuf>,
        /// Output image format (`svg` or `png`).
        format: RenderFormat,
        /// Optional output file path (required for `png`; writes SVG to stdout when omitted).
        out_path: Option<PathBuf>,
        /// Headless 2D floor-plan render configuration.
        options: PlanRenderOptions,
    },
    /// Render a headless 3D isometric still preview (SVG or PNG) from an `.aecr` project or demo model.
    StillRender {
        /// Optional `.aecr` project file path (`None` renders the seeded demo model).
        project_path: Option<PathBuf>,
        /// Output image format (`svg` or `png`).
        format: RenderFormat,
        /// Optional output file path (required for `png`; writes SVG to stdout when omitted).
        out_path: Option<PathBuf>,
        /// Headless 3D isometric still render configuration.
        options: StillRenderOptions,
    },
    /// Run all 5 deterministic BIM review auditors on an `.aecr` project or demo model.
    Audit {
        /// Optional `.aecr` project file path (`None` audits the seeded demo model).
        project_path: Option<PathBuf>,
        /// Emit machine-readable JSON `ModelAuditReport` when `true`.
        json: bool,
    },
    /// Run a security-hardened loopback HTTP AXP/MCP server.
    Serve {
        /// Optional `.aecr` project file path (`None` serves the seeded demo model).
        project_path: Option<PathBuf>,
        /// Enable AXP routes (`--axp`).
        axp: bool,
        /// Enable MCP routes (`--mcp`).
        mcp: bool,
        /// Loopback socket bind address (`127.0.0.1:<PORT>`, `localhost:<PORT>`, or `[::1]:<PORT>`).
        bind_addr: String,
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
  aecr [--root <DIR>] [--allow <read,edit,save>] <COMMAND> [OPTIONS]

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
  plan-render [<PROJECT.aecr> | --demo] [--format svg|png] [--out <FILE>] [--width <PX>] [--height <PX>] [--cut-z <M>] [--level <NAME>] [--dark] [--no-grid] [--no-labels]
  still-render [<PROJECT.aecr> | --demo] [--format svg|png] [--out <FILE>] [--width <PX>] [--height <PX>] [--azimuth <DEG>] [--elevation <DEG>] [--dark] [--no-wireframe]
  audit [<PROJECT.aecr> | --demo] [--json]
  serve [--project <PROJECT.aecr> | --demo] [--axp] [--mcp] [--bind 127.0.0.1:4100]

Global Options:
  --root <DIR>              Confine all CLI file reads and writes to DIR
  --allow <read,edit,save>  Comma-separated permission gate (default: all allowed)
  -h, --help                Show help text
  -V, --version             Show version

Defaults:
  init --region DEFAULT --rate-pack iso/generic --jurisdiction iso-baseline
"
}

/// Deterministically parses CLI arguments (excluding `argv[0]`) into a [`CliInvocation`]
/// including optional leading `--root` and `--allow` global scope flags.
pub fn parse_invocation<I: IntoIterator<Item = String>>(
    args: I,
) -> Result<CliInvocation, CliError> {
    let mut iter = args.into_iter().peekable();
    let mut root: Option<PathBuf> = None;
    let mut allow: Option<PermissionSet> = None;

    while let Some(peeked) = iter.peek() {
        let (flag, _) = split_flag(peeked);
        match flag {
            "--root" => {
                let Some(raw_arg) = iter.next() else {
                    break;
                };
                let (flag_name, inline) = split_flag(&raw_arg);
                let val = take_value(flag_name, inline, &mut iter)?;
                if val.trim().is_empty() {
                    return Err(CliError::Usage(
                        "--root directory must not be empty".to_owned(),
                    ));
                }
                set_once(&mut root, PathBuf::from(val), flag_name)?;
            }
            "--allow" => {
                let Some(raw_arg) = iter.next() else {
                    break;
                };
                let (flag_name, inline) = split_flag(&raw_arg);
                let val = take_value(flag_name, inline, &mut iter)?;
                set_once(&mut allow, PermissionSet::parse(&val)?, flag_name)?;
            }
            _ => break,
        }
    }

    let command = parse_subcommand(iter)?;
    Ok(CliInvocation {
        scope: CliScope {
            root,
            allow: allow.unwrap_or_default(),
        },
        command,
    })
}

/// Deterministically parses CLI arguments (excluding `argv[0]`) into a [`CliCommand`].
pub fn parse_args<I: IntoIterator<Item = String>>(args: I) -> Result<CliCommand, CliError> {
    Ok(parse_invocation(args)?.command)
}

fn parse_subcommand(mut iter: impl Iterator<Item = String>) -> Result<CliCommand, CliError> {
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
        "plan-render" => parse_plan_render(iter),
        "still-render" => parse_still_render(iter),
        "audit" => parse_audit(iter),
        "serve" => parse_serve(iter),
        other => Err(CliError::Usage(format!(
            "unknown subcommand '{other}'\n\n{}",
            help_text()
        ))),
    }
}

fn require_perm(allowed: bool, op: &str, cmd: &str) -> Result<(), CliError> {
    if !allowed {
        return Err(CliError::Usage(format!(
            "{cmd} requires '{op}' permission (--allow)"
        )));
    }
    Ok(())
}

fn maybe_resolve_path(scope_root: Option<&Path>, path: PathBuf) -> Result<PathBuf, CliError> {
    match scope_root {
        Some(root) => resolve_scoped_path(root, &path),
        None => Ok(path),
    }
}

fn maybe_resolve_opt_path(
    scope_root: Option<&Path>,
    path: Option<PathBuf>,
) -> Result<Option<PathBuf>, CliError> {
    match path {
        Some(p) => Ok(Some(maybe_resolve_path(scope_root, p)?)),
        None => Ok(None),
    }
}

/// Dispatches a parsed [`CliInvocation`] while enforcing `--root` and `--allow` scope rules.
pub fn run_invocation(invocation: CliInvocation) -> Result<CommandOutput, CliError> {
    let scope_root = match invocation.scope.root.as_deref() {
        Some(root) => Some(canonicalize_workspace_root(root)?),
        None => None,
    };
    let allow = invocation.scope.allow;
    let root_ref = scope_root.as_deref();

    match invocation.command {
        CliCommand::Init {
            out_path,
            name,
            container_code,
            region,
            rate_pack,
            jurisdiction,
        } => {
            require_perm(allow.save, "save", "init")?;
            let resolved_pack =
                resolve_pack_spec_scoped(&rate_pack, RateBook::builtin_pack_ids(), root_ref)?;
            if !RateBook::builtin_pack_ids().contains(&resolved_pack.as_str()) {
                require_perm(allow.read, "read", "init --rate-pack")?;
            }
            let out_path = maybe_resolve_path(root_ref, out_path)?;
            cmd_init(
                &out_path,
                &name,
                &container_code,
                region,
                &resolved_pack,
                jurisdiction,
            )
        }
        CliCommand::Info { path, json } => {
            require_perm(allow.read, "read", "info")?;
            let path = maybe_resolve_path(root_ref, path)?;
            cmd_info(&path, json)
        }
        CliCommand::Validate {
            ifc_path,
            ids_path,
            json,
        } => {
            require_perm(allow.read, "read", "validate")?;
            let ifc_path = maybe_resolve_path(root_ref, ifc_path)?;
            let ids_path = maybe_resolve_path(root_ref, ids_path)?;
            cmd_validate(&ifc_path, &ids_path, json)
        }
        CliCommand::Boq {
            input_path,
            region,
            rate_pack,
            format,
            baseline_path,
            out_path,
        } => {
            require_perm(allow.read, "read", "boq")?;
            if out_path.is_some() {
                require_perm(allow.save, "save", "boq --out")?;
            }
            let input_path = maybe_resolve_path(root_ref, input_path)?;
            let baseline_path = maybe_resolve_opt_path(root_ref, baseline_path)?;
            let out_path = maybe_resolve_opt_path(root_ref, out_path)?;
            let rate_pack = match rate_pack {
                Some(spec) => Some(resolve_pack_spec_scoped(
                    &spec,
                    RateBook::builtin_pack_ids(),
                    root_ref,
                )?),
                None => None,
            };
            cmd_boq_scoped(
                &input_path,
                region,
                rate_pack.as_deref(),
                format,
                baseline_path.as_deref(),
                out_path.as_deref(),
                root_ref,
            )
        }
        CliCommand::Bbs {
            project_path,
            format,
            out_path,
        } => {
            if project_path.is_some() {
                require_perm(allow.read, "read", "bbs")?;
            }
            if out_path.is_some() {
                require_perm(allow.save, "save", "bbs --out")?;
            }
            let project_path = maybe_resolve_opt_path(root_ref, project_path)?;
            let out_path = maybe_resolve_opt_path(root_ref, out_path)?;
            cmd_bbs(project_path.as_deref(), format, out_path.as_deref())
        }
        CliCommand::Dossier {
            project_path,
            out_path,
        } => {
            require_perm(allow.read, "read", "dossier")?;
            require_perm(allow.save, "save", "dossier")?;
            let project_path = maybe_resolve_path(root_ref, project_path)?;
            let out_path = maybe_resolve_path(root_ref, out_path)?;
            cmd_dossier_scoped(&project_path, &out_path, root_ref)
        }
        CliCommand::Export {
            project_path,
            format,
            out_path,
        } => {
            require_perm(allow.read, "read", "export")?;
            require_perm(allow.save, "save", "export")?;
            let project_path = maybe_resolve_path(root_ref, project_path)?;
            let out_path = maybe_resolve_path(root_ref, out_path)?;
            cmd_export(&project_path, format, &out_path)
        }
        CliCommand::Check {
            input_path,
            jurisdiction_override,
            rule_pack,
            promote_shared,
        } => {
            require_perm(allow.read, "read", "check")?;
            let input_path = maybe_resolve_path(root_ref, input_path)?;
            let rule_pack = match rule_pack {
                Some(spec) => Some(resolve_pack_spec_scoped(
                    &spec,
                    StatutoryRulePack::builtin_ids(),
                    root_ref,
                )?),
                None => None,
            };
            cmd_check(
                &input_path,
                jurisdiction_override,
                rule_pack.as_deref(),
                promote_shared,
            )
        }
        CliCommand::Draw {
            project_path,
            format,
            out_path,
        } => {
            require_perm(allow.read, "read", "draw")?;
            require_perm(allow.save, "save", "draw")?;
            let project_path = maybe_resolve_path(root_ref, project_path)?;
            let out_path = maybe_resolve_path(root_ref, out_path)?;
            cmd_draw(&project_path, format, &out_path)
        }
        CliCommand::Apply {
            project_path,
            commands_json_path,
            ai_tool_json_path,
            commit,
            actor,
        } => {
            require_perm(allow.read, "read", "apply")?;
            let project_path = maybe_resolve_path(root_ref, project_path)?;
            let commands_json_path = maybe_resolve_opt_path(root_ref, commands_json_path)?;
            let ai_tool_json_path = maybe_resolve_opt_path(root_ref, ai_tool_json_path)?;
            cmd_apply_scoped(
                &project_path,
                commands_json_path.as_deref(),
                ai_tool_json_path.as_deref(),
                commit,
                &actor,
                allow.edit,
                allow.save,
                root_ref,
            )
        }
        CliCommand::Clash {
            arch_path,
            struct_path,
            mep_path,
            clearance_m,
            bcf_out,
            json,
        } => {
            require_perm(allow.read, "read", "clash")?;
            if bcf_out.is_some() {
                require_perm(allow.save, "save", "clash --bcf-out")?;
            }
            let arch_path = maybe_resolve_path(root_ref, arch_path)?;
            let struct_path = maybe_resolve_path(root_ref, struct_path)?;
            let mep_path = maybe_resolve_opt_path(root_ref, mep_path)?;
            let bcf_out = maybe_resolve_opt_path(root_ref, bcf_out)?;
            cmd_clash(
                &arch_path,
                &struct_path,
                mep_path.as_deref(),
                clearance_m,
                bcf_out.as_deref(),
                json,
            )
        }
        CliCommand::McpStdio {
            project_path,
            actor,
            auto_commit,
        } => {
            if project_path.is_some() {
                require_perm(allow.read, "read", "mcp-stdio")?;
            }
            if auto_commit {
                require_perm(allow.edit, "edit", "mcp-stdio --auto-commit")?;
                require_perm(allow.save, "save", "mcp-stdio --auto-commit")?;
            }
            let project_path = maybe_resolve_opt_path(root_ref, project_path)?;
            crate::mcp::run_mcp_stdio_cmd_scoped(
                project_path.as_deref(),
                &actor,
                auto_commit,
                root_ref,
                allow,
            )
        }
        CliCommand::PlanRender {
            project_path,
            format,
            out_path,
            options,
        } => {
            if project_path.is_some() {
                require_perm(allow.read, "read", "plan-render")?;
            }
            if out_path.is_some() {
                require_perm(allow.save, "save", "plan-render --out")?;
            }
            let project_path = maybe_resolve_opt_path(root_ref, project_path)?;
            let out_path = maybe_resolve_opt_path(root_ref, out_path)?;
            cmd_plan_render_scoped(
                project_path.as_deref(),
                format,
                out_path.as_deref(),
                &options,
                root_ref,
            )
        }
        CliCommand::StillRender {
            project_path,
            format,
            out_path,
            options,
        } => {
            if project_path.is_some() {
                require_perm(allow.read, "read", "still-render")?;
            }
            if out_path.is_some() {
                require_perm(allow.save, "save", "still-render --out")?;
            }
            let project_path = maybe_resolve_opt_path(root_ref, project_path)?;
            let out_path = maybe_resolve_opt_path(root_ref, out_path)?;
            cmd_still_render_scoped(
                project_path.as_deref(),
                format,
                out_path.as_deref(),
                &options,
                root_ref,
            )
        }
        CliCommand::Audit { project_path, json } => {
            require_perm(allow.read, "read", "audit")?;
            let project_path = maybe_resolve_opt_path(root_ref, project_path)?;
            cmd_audit_scoped(project_path.as_deref(), json, root_ref)
        }
        CliCommand::Serve {
            project_path,
            axp,
            mcp,
            bind_addr,
        } => {
            if project_path.is_some() {
                require_perm(allow.read, "read", "serve")?;
            }
            let project_path = maybe_resolve_opt_path(root_ref, project_path)?;
            cmd_serve_scoped(
                project_path.as_deref(),
                root_ref,
                &bind_addr,
                axp,
                mcp,
                !allow.edit,
            )
        }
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

/// Dispatches a parsed [`CliCommand`] to its pure subcommand handler.
pub fn run_command(cmd: CliCommand) -> Result<CommandOutput, CliError> {
    run_invocation(CliInvocation {
        scope: CliScope::default(),
        command: cmd,
    })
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

fn parse_plan_render(mut iter: impl Iterator<Item = String>) -> Result<CliCommand, CliError> {
    let mut project_path: Option<PathBuf> = None;
    let mut demo = false;
    let mut format = RenderFormat::Svg;
    let mut out_path: Option<PathBuf> = None;
    let mut options = PlanRenderOptions::default();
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
                "--demo" => {
                    reject_inline_value(flag, inline)?;
                    demo = true;
                }
                "--format" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    format = parse_render_format(&val)?;
                }
                "--out" | "-o" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut out_path, PathBuf::from(val), flag)?;
                }
                "--width" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    options.width = parse_render_dim(flag, &val)?;
                }
                "--height" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    options.height = parse_render_dim(flag, &val)?;
                }
                "--cut-z" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    options.cut_elevation_m = Some(parse_finite_f64(flag, &val)?);
                }
                "--level" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    if val.trim().is_empty() {
                        return Err(CliError::Usage("--level must not be empty".to_owned()));
                    }
                    options.level_label = Some(val);
                }
                "--dark" => {
                    reject_inline_value(flag, inline)?;
                    options.dark_mode = true;
                }
                "--no-grid" => {
                    reject_inline_value(flag, inline)?;
                    options.show_grid = false;
                }
                "--no-labels" => {
                    reject_inline_value(flag, inline)?;
                    options.show_labels = false;
                }
                _ => {
                    return Err(CliError::Usage(format!(
                        "unknown flag '{arg}' for plan-render"
                    )));
                }
            }
        } else {
            push_positional(&mut project_path, PathBuf::from(arg), "plan-render")?;
        }
    }

    if demo && project_path.is_some() {
        return Err(CliError::Usage(
            "plan-render accepts either <PROJECT.aecr> or --demo, not both".to_owned(),
        ));
    }
    if format == RenderFormat::Png && out_path.is_none() {
        return Err(CliError::Usage(
            "plan-render --format png requires --out <FILE>".to_owned(),
        ));
    }

    Ok(CliCommand::PlanRender {
        project_path,
        format,
        out_path,
        options,
    })
}

fn parse_still_render(mut iter: impl Iterator<Item = String>) -> Result<CliCommand, CliError> {
    let mut project_path: Option<PathBuf> = None;
    let mut demo = false;
    let mut format = RenderFormat::Svg;
    let mut out_path: Option<PathBuf> = None;
    let mut options = StillRenderOptions::default();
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
                "--demo" => {
                    reject_inline_value(flag, inline)?;
                    demo = true;
                }
                "--format" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    format = parse_render_format(&val)?;
                }
                "--out" | "-o" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut out_path, PathBuf::from(val), flag)?;
                }
                "--width" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    options.width = parse_render_dim(flag, &val)?;
                }
                "--height" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    options.height = parse_render_dim(flag, &val)?;
                }
                "--azimuth" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    options.azimuth_deg = parse_finite_f64(flag, &val)?;
                }
                "--elevation" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    options.elevation_deg = parse_finite_f64(flag, &val)?;
                }
                "--dark" => {
                    reject_inline_value(flag, inline)?;
                    options.dark_mode = true;
                }
                "--no-wireframe" => {
                    reject_inline_value(flag, inline)?;
                    options.wireframe = false;
                }
                _ => {
                    return Err(CliError::Usage(format!(
                        "unknown flag '{arg}' for still-render"
                    )));
                }
            }
        } else {
            push_positional(&mut project_path, PathBuf::from(arg), "still-render")?;
        }
    }

    if demo && project_path.is_some() {
        return Err(CliError::Usage(
            "still-render accepts either <PROJECT.aecr> or --demo, not both".to_owned(),
        ));
    }
    if format == RenderFormat::Png && out_path.is_none() {
        return Err(CliError::Usage(
            "still-render --format png requires --out <FILE>".to_owned(),
        ));
    }

    Ok(CliCommand::StillRender {
        project_path,
        format,
        out_path,
        options,
    })
}

fn parse_audit(iter: impl Iterator<Item = String>) -> Result<CliCommand, CliError> {
    let mut project_path: Option<PathBuf> = None;
    let mut demo = false;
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
                "--demo" => {
                    reject_inline_value(flag, inline)?;
                    demo = true;
                }
                "--json" => {
                    reject_inline_value(flag, inline)?;
                    json = true;
                }
                _ => return Err(CliError::Usage(format!("unknown flag '{arg}' for audit"))),
            }
        } else {
            push_positional(&mut project_path, PathBuf::from(arg), "audit")?;
        }
    }

    if demo && project_path.is_some() {
        return Err(CliError::Usage(
            "audit accepts either <PROJECT.aecr> or --demo, not both".to_owned(),
        ));
    }

    Ok(CliCommand::Audit { project_path, json })
}

fn parse_serve(mut iter: impl Iterator<Item = String>) -> Result<CliCommand, CliError> {
    let mut project_path: Option<PathBuf> = None;
    let mut demo = false;
    let mut axp_flag = false;
    let mut mcp_flag = false;
    let mut bind_addr: Option<String> = None;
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
                "--demo" => {
                    reject_inline_value(flag, inline)?;
                    demo = true;
                }
                "--axp" => {
                    reject_inline_value(flag, inline)?;
                    axp_flag = true;
                }
                "--mcp" => {
                    reject_inline_value(flag, inline)?;
                    mcp_flag = true;
                }
                "--bind" => {
                    let val = take_value(flag, inline, &mut iter)?;
                    set_once(&mut bind_addr, val, flag)?;
                }
                _ => return Err(CliError::Usage(format!("unknown flag '{arg}' for serve"))),
            }
        } else {
            push_positional(&mut project_path, PathBuf::from(arg), "serve")?;
        }
    }

    if demo && project_path.is_some() {
        return Err(CliError::Usage(
            "serve accepts either --project <PROJECT.aecr> or --demo, not both".to_owned(),
        ));
    }
    let bind_addr = bind_addr.unwrap_or_else(|| DEFAULT_SERVE_BIND.to_owned());
    if !is_loopback_host(&bind_addr) {
        return Err(CliError::Usage(format!(
            "refusing non-loopback --bind address '{bind_addr}' (expected 127.0.0.1, localhost, or [::1])"
        )));
    }

    let (axp, mcp) = if !axp_flag && !mcp_flag {
        (true, true)
    } else {
        (axp_flag, mcp_flag)
    };

    Ok(CliCommand::Serve {
        project_path,
        axp,
        mcp,
        bind_addr,
    })
}

fn parse_render_format(raw: &str) -> Result<RenderFormat, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "svg" => Ok(RenderFormat::Svg),
        "png" => Ok(RenderFormat::Png),
        _ => Err(CliError::Usage(format!(
            "unknown render format '{raw}' (expected svg or png)"
        ))),
    }
}

fn parse_render_dim(flag: &str, raw: &str) -> Result<u32, CliError> {
    let val: u32 = raw
        .trim()
        .parse()
        .map_err(|_| CliError::Usage(format!("invalid integer '{raw}' for {flag}")))?;
    if !(128..=4096).contains(&val) {
        return Err(CliError::Usage(format!(
            "{flag} must be within 128..=4096 pixels, got {val}"
        )));
    }
    Ok(val)
}

fn parse_finite_f64(flag: &str, raw: &str) -> Result<f64, CliError> {
    let val: f64 = raw
        .trim()
        .parse()
        .map_err(|_| CliError::Usage(format!("invalid numeric value '{raw}' for {flag}")))?;
    if !val.is_finite() {
        return Err(CliError::Usage(format!(
            "{flag} must be finite, got '{raw}'"
        )));
    }
    Ok(val)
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
    use aecr_axp::{ModelAuditReport, PlanRenderOptions, StillRenderOptions};
    use aecr_codes::{
        AuthorityId, BuildingComplianceInput, ClauseCitation, JurisdictionId, LocalOverlayRule,
        ManualReviewClause, PurposeGroup, StaircaseInput, StatutoryRulePack,
    };
    use aecr_cost::{BoqDocument, CurrencyCode, RegionCode};
    use aecr_draw::SheetFormat;
    use aecr_pig::{Command, ContentHash, ElementGuid, NodeId, NodeKind, NodePayload, PigNode};
    use serde_json::Value;

    use super::{
        CliCommand, CliInvocation, help_text, parse_args, parse_invocation, run_command,
        run_invocation,
    };
    use crate::commands::{
        BbsFormat, BoqFormat, CommandOutput, ExitCode, ExportFormat, RenderFormat,
    };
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

    fn parse_inv(items: &[&str]) -> Result<CliInvocation, CliError> {
        parse_invocation(items.iter().map(|s| (*s).to_owned()))
    }

    fn run_inv(items: &[&str]) -> Result<CommandOutput, CliError> {
        run_invocation(parse_inv(items)?)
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

    #[test]
    fn parses_new_axp_subcommands_and_global_scope_flags() -> Result<(), CliError> {
        let help = help_text();
        assert!(help.contains("--root"));
        assert!(help.contains("--allow"));
        assert!(help.contains("plan-render"));
        assert!(help.contains("still-render"));
        assert!(help.contains("audit"));
        assert!(help.contains("serve"));

        assert_eq!(
            parse(&[
                "plan-render",
                "--demo",
                "--format",
                "png",
                "--out",
                "plan.png",
                "--width",
                "800",
                "--height",
                "600",
                "--cut-z",
                "1.2",
                "--level",
                "Level 01",
                "--dark",
                "--no-grid",
                "--no-labels",
            ])?,
            CliCommand::PlanRender {
                project_path: None,
                format: RenderFormat::Png,
                out_path: Some(PathBuf::from("plan.png")),
                options: PlanRenderOptions {
                    width: 800,
                    height: 600,
                    cut_elevation_m: Some(1.2),
                    level_label: Some("Level 01".to_owned()),
                    show_grid: false,
                    show_labels: false,
                    dark_mode: true,
                },
            }
        );

        assert_eq!(
            parse(&[
                "still-render",
                "tower.aecr",
                "--format",
                "svg",
                "--azimuth",
                "30.0",
                "--elevation",
                "25.0",
                "--dark",
                "--no-wireframe",
            ])?,
            CliCommand::StillRender {
                project_path: Some(PathBuf::from("tower.aecr")),
                format: RenderFormat::Svg,
                out_path: None,
                options: StillRenderOptions {
                    width: 960,
                    height: 640,
                    azimuth_deg: 30.0,
                    elevation_deg: 25.0,
                    wireframe: false,
                    dark_mode: true,
                },
            }
        );

        assert_eq!(
            parse(&["audit", "--demo", "--json"])?,
            CliCommand::Audit {
                project_path: None,
                json: true,
            }
        );

        assert_eq!(
            parse(&["serve", "--demo", "--axp", "--bind", "127.0.0.1:4200"])?,
            CliCommand::Serve {
                project_path: None,
                axp: true,
                mcp: false,
                bind_addr: "127.0.0.1:4200".to_owned(),
            }
        );

        // Reject invalid combinations and bounds
        assert!(matches!(
            parse(&["plan-render", "a.aecr", "--demo"]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            parse(&["plan-render", "--demo", "--format", "png"]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            parse(&["plan-render", "--demo", "--width", "64"]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            parse(&["still-render", "--demo", "--format", "png"]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            parse(&["still-render", "--demo", "--azimuth", "nan"]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            parse(&["audit", "a.aecr", "--demo"]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            parse(&["serve", "--bind", "0.0.0.0:4100"]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            run_command(CliCommand::Serve {
                project_path: None,
                axp: true,
                mcp: true,
                bind_addr: "0.0.0.0:4100".to_owned(),
            }),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            parse_inv(&["--allow", "exec", "audit", "--demo"]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            parse_inv(&["--root", "", "audit", "--demo"]),
            Err(CliError::Usage(_))
        ));
        Ok(())
    }

    #[test]
    fn root_confinement_allows_inside_and_rejects_escapes() -> Result<(), CliError> {
        let ws = TempTestDir::create("root_ws")?;
        let outside = TempTestDir::create("root_outside")?;
        let ws_str = ws.path().to_string_lossy().into_owned();
        let outside_proj = outside.path().join("secret.aecr");
        let outside_proj_str = outside_proj.to_string_lossy().into_owned();

        // Initialize project inside workspace using relative path
        let init_out = run_inv(&[
            "--root",
            &ws_str,
            "init",
            "sub/model.aecr",
            "--name",
            "Scoped",
        ])?;
        assert_eq!(init_out.exit_code, ExitCode::Success.as_u8());
        assert!(ws.path().join("sub/model.aecr").exists());

        // Read project inside workspace
        let info_out = run_inv(&["--root", &ws_str, "info", "sub/model.aecr", "--json"])?;
        assert_eq!(info_out.exit_code, ExitCode::Success.as_u8());

        // Reject relative traversal escape for input and new output
        assert!(matches!(
            run_inv(&["--root", &ws_str, "info", "../escape.aecr", "--json"]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            run_inv(&[
                "--root",
                &ws_str,
                "plan-render",
                "--demo",
                "--format",
                "svg",
                "--out",
                "../escape.svg",
            ]),
            Err(CliError::Usage(_))
        ));

        // Reject absolute outside path
        assert!(matches!(
            run_inv(&["--root", &ws_str, "init", &outside_proj_str]),
            Err(CliError::Usage(_))
        ));
        assert!(!outside_proj.exists());

        // Reject symlink escape on Unix
        #[cfg(unix)]
        {
            let secret_file = outside.path().join("outside.aecr");
            let _ = run_command(parse(&["init", &secret_file.to_string_lossy()])?)?;
            let link_path = ws.path().join("link.aecr");
            std::os::unix::fs::symlink(&secret_file, &link_path)?;
            assert!(matches!(
                run_inv(&["--root", &ws_str, "info", "link.aecr", "--json"]),
                Err(CliError::Usage(_))
            ));
        }

        Ok(())
    }

    #[test]
    fn allow_permission_gate_enforces_read_edit_save() -> Result<(), CliError> {
        let dir = TempTestDir::create("allow_perms")?;
        let proj = dir.path().join("model.aecr");
        let cmds = dir.path().join("cmds.json");
        let query_tool = dir.path().join("query.json");
        let propose_tool = dir.path().join("propose.json");
        let out_svg = dir.path().join("plan.svg");

        let proj_s = proj.to_string_lossy().into_owned();
        let cmds_s = cmds.to_string_lossy().into_owned();
        let query_s = query_tool.to_string_lossy().into_owned();
        let propose_s = propose_tool.to_string_lossy().into_owned();
        let out_svg_s = out_svg.to_string_lossy().into_owned();

        // Create fixtures with default full permissions
        let _ = run_inv(&["init", &proj_s, "--name", "Perm Tower"])?;
        let commands = vec![Command::UpsertNode {
            node: PigNode {
                id: NodeId(1),
                guid: ElementGuid::from_seed(b"perm-slab-1"),
                name: "Slab 1".to_owned(),
                kind: NodeKind::SolidFeature,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::BoxSolid {
                    origin: [0.0, 0.0, 0.0],
                    size: [4.0, 3.0, 0.25],
                },
                content_hash: ContentHash::ZERO,
            },
        }];
        std::fs::write(&cmds, serde_json::to_string_pretty(&commands)?)?;

        let read_call = AiToolCall::QueryCostRate {
            rate_code: "ISO-CONC-C25".to_owned(),
            region: RegionCode::default_region(),
        };
        std::fs::write(&query_tool, serde_json::to_string_pretty(&read_call)?)?;

        let write_call = AiToolCall::ProposeCommands {
            group_label: "add-wall".to_owned(),
            commands: commands.clone(),
        };
        std::fs::write(&propose_tool, serde_json::to_string_pretty(&write_call)?)?;

        // --allow read permits audit --demo --json, info, stdout plan-render, and read-only AI tool
        let audit_out = run_inv(&["--allow", "read", "audit", "--demo", "--json"])?;
        assert_eq!(audit_out.exit_code, ExitCode::Success.as_u8());

        let info_out = run_inv(&["--allow", "read", "info", &proj_s, "--json"])?;
        assert_eq!(info_out.exit_code, ExitCode::Success.as_u8());

        let stdout_render = run_inv(&[
            "--allow",
            "read",
            "plan-render",
            "--demo",
            "--format",
            "svg",
        ])?;
        assert!(stdout_render.stdout.contains("<svg"));

        let query_out = run_inv(&["--allow", "read", "apply", &proj_s, "--ai-tool", &query_s])?;
        assert_eq!(query_out.exit_code, ExitCode::Success.as_u8());

        // --allow read rejects init, --out file writes, mutating apply
        let init_denied = dir.path().join("denied.aecr");
        assert!(matches!(
            run_inv(&["--allow", "read", "init", &init_denied.to_string_lossy()]),
            Err(CliError::Usage(_))
        ));
        assert!(!init_denied.exists());

        assert!(matches!(
            run_inv(&[
                "--allow",
                "read",
                "plan-render",
                "--demo",
                "--format",
                "svg",
                "--out",
                &out_svg_s,
            ]),
            Err(CliError::Usage(_))
        ));
        assert!(!out_svg.exists());

        assert!(matches!(
            run_inv(&["--allow", "read", "apply", &proj_s, "--commands", &cmds_s]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            run_inv(&["--allow", "read", "apply", &proj_s, "--ai-tool", &propose_s]),
            Err(CliError::Usage(_))
        ));

        // --allow read,edit allows dry-run propose but rejects --commit
        let dry_propose = run_inv(&[
            "--allow",
            "read,edit",
            "apply",
            &proj_s,
            "--ai-tool",
            &propose_s,
        ])?;
        assert_eq!(dry_propose.exit_code, ExitCode::Success.as_u8());
        assert!(matches!(
            run_inv(&[
                "--allow",
                "read,edit",
                "apply",
                &proj_s,
                "--ai-tool",
                &propose_s,
                "--commit",
            ]),
            Err(CliError::Usage(_))
        ));
        Ok(())
    }

    #[test]
    fn plan_render_still_render_and_audit_produce_valid_artifacts() -> Result<(), CliError> {
        let dir = TempTestDir::create("axp_outputs")?;
        let plan_svg = dir.path().join("plan.svg");
        let plan_png = dir.path().join("plan.png");
        let still_svg = dir.path().join("still.svg");
        let still_png = dir.path().join("still.png");
        let empty_proj = dir.path().join("empty.aecr");

        let plan_svg_s = plan_svg.to_string_lossy().into_owned();
        let plan_png_s = plan_png.to_string_lossy().into_owned();
        let still_svg_s = still_svg.to_string_lossy().into_owned();
        let still_png_s = still_png.to_string_lossy().into_owned();
        let empty_proj_s = empty_proj.to_string_lossy().into_owned();

        let p_svg_out = run_command(parse(&[
            "plan-render",
            "--demo",
            "--format",
            "svg",
            "--out",
            &plan_svg_s,
            "--level",
            "Level 01",
            "--dark",
        ])?)?;
        assert_eq!(p_svg_out.exit_code, ExitCode::Success.as_u8());
        let p_svg_text = std::fs::read_to_string(&plan_svg)?;
        assert!(p_svg_text.starts_with("<svg "));
        assert!(p_svg_text.contains("Level 01"));

        let p_png_out = run_command(parse(&[
            "plan-render",
            "--demo",
            "--format",
            "png",
            "--out",
            &plan_png_s,
            "--width",
            "320",
            "--height",
            "240",
        ])?)?;
        assert_eq!(p_png_out.exit_code, ExitCode::Success.as_u8());
        let p_png_bytes = std::fs::read(&plan_png)?;
        assert!(p_png_bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));

        let s_svg_out = run_command(parse(&[
            "still-render",
            "--demo",
            "--format",
            "svg",
            "--out",
            &still_svg_s,
        ])?)?;
        assert_eq!(s_svg_out.exit_code, ExitCode::Success.as_u8());
        let s_svg_text = std::fs::read_to_string(&still_svg)?;
        assert!(s_svg_text.starts_with("<svg "));
        assert!(s_svg_text.contains("<polygon "));

        let s_png_out = run_command(parse(&[
            "still-render",
            "--demo",
            "--format",
            "png",
            "--out",
            &still_png_s,
            "--width",
            "320",
            "--height",
            "240",
        ])?)?;
        assert_eq!(s_png_out.exit_code, ExitCode::Success.as_u8());
        let s_png_bytes = std::fs::read(&still_png)?;
        assert!(s_png_bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));

        let audit_demo = run_command(parse(&["audit", "--demo", "--json"])?)?;
        assert_eq!(audit_demo.exit_code, ExitCode::Success.as_u8());
        let report: ModelAuditReport = serde_json::from_str(&audit_demo.stdout)?;
        assert!(report.drawing.drawable_count > 0);
        assert_eq!(report.hygiene.findings.len(), 0);

        // Auditing an empty project emits DRAW_EMPTY_MODEL Error -> ExitCode::CheckFailed (2)
        let _ = run_command(parse(&["init", &empty_proj_s, "--name", "Empty"])?)?;
        let audit_empty = run_command(parse(&["audit", &empty_proj_s, "--json"])?)?;
        assert_eq!(audit_empty.exit_code, ExitCode::CheckFailed.as_u8());
        let empty_report: ModelAuditReport = serde_json::from_str(&audit_empty.stdout)?;
        assert!(
            empty_report
                .drawing
                .findings
                .iter()
                .any(|f| f.code == "DRAW_EMPTY_MODEL")
        );
        Ok(())
    }

    #[test]
    fn root_confinement_blocks_non_builtin_rate_pack_escapes_in_boq_and_dossier()
    -> Result<(), CliError> {
        let ws = TempTestDir::create("pack_escape_ws")?;
        let outside = TempTestDir::create("pack_escape_out")?;
        let ws_str = ws.path().to_string_lossy().into_owned();

        // 1. Non-built-in spec without .json (e.g. a CWD file like Cargo.toml or relative escape)
        // must resolve inside --root rather than falling back to CWD.
        let resolved = crate::commands::resolve_pack_spec_scoped(
            "Cargo.toml",
            aecr_cost::RateBook::builtin_pack_ids(),
            Some(ws.path()),
        )?;
        assert!(
            PathBuf::from(&resolved).starts_with(std::fs::canonicalize(ws.path())?),
            "expected non-built-in spec to resolve inside --root, got {resolved}"
        );

        let proj_path = ws.path().join("model.aecr");
        let proj_s = proj_path.to_string_lossy().into_owned();
        let _ = run_inv(&["init", &proj_s, "--name", "PackScope"])?;

        // Outside rate pack without .json extension
        let outside_pack = outside.path().join("secret_rates");
        std::fs::write(&outside_pack, "{}")?;

        assert!(matches!(
            run_inv(&[
                "--root",
                &ws_str,
                "boq",
                "model.aecr",
                "--rate-pack",
                "../secret_rates",
            ]),
            Err(CliError::Usage(_))
        ));

        // Project file containing an escaping non-.json rate_pack must be blocked in boq and dossier
        let mut proj_json: Value = serde_json::from_str(&std::fs::read_to_string(&proj_path)?)?;
        proj_json["rate_pack"] = Value::String(outside_pack.to_string_lossy().into_owned());
        std::fs::write(&proj_path, serde_json::to_string_pretty(&proj_json)?)?;

        assert!(matches!(
            run_inv(&["--root", &ws_str, "boq", "model.aecr"]),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            run_inv(&[
                "--root",
                &ws_str,
                "dossier",
                "model.aecr",
                "--out",
                "dossier.pdf",
            ]),
            Err(CliError::Usage(_))
        ));

        // Non-built-in CWD-name spec inside --root without .json must fail instead of reading CWD
        proj_json["rate_pack"] = Value::String("Cargo.toml".to_owned());
        std::fs::write(&proj_path, serde_json::to_string_pretty(&proj_json)?)?;
        assert!(run_inv(&["--root", &ws_str, "boq", "model.aecr"]).is_err());

        Ok(())
    }

    #[test]
    fn allow_read_serve_restricts_registered_capabilities_to_read_only() -> Result<(), CliError> {
        let ws = TempTestDir::create("serve_ro")?;
        let inv = parse_inv(&["--allow", "read", "serve", "--demo"])?;
        assert!(!inv.scope.allow.edit);

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        rt.block_on(async {
            let engine = std::sync::Arc::new(
                aecr_axp::BimSessionEngine::new_seeded_demo().with_workspace_root(ws.path()),
            );
            let handle = aecr_axp::serve_loopback_axp_filtered(
                engine,
                ws.path(),
                "127.0.0.1:0",
                !inv.scope.allow.edit,
            )
            .await
            .map_err(CliError::Axp)?;

            let addr = handle.addr();
            let token = handle.token().to_owned();
            let send_rpc = |body: String| {
                let token = token.clone();
                async move {
                    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
                    let mut stream = tokio::net::TcpStream::connect(addr).await?;
                    let req = format!(
                        "POST / HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    stream.write_all(req.as_bytes()).await?;
                    let mut resp_bytes = Vec::new();
                    stream.read_to_end(&mut resp_bytes).await?;
                    let resp_text = String::from_utf8_lossy(&resp_bytes);
                    let body_part = resp_text
                        .split("\r\n\r\n")
                        .nth(1)
                        .ok_or_else(|| CliError::Usage("missing HTTP response body".to_owned()))?;
                    let start = body_part
                        .find('{')
                        .ok_or_else(|| CliError::Usage("missing JSON object start".to_owned()))?;
                    let end = body_part
                        .rfind('}')
                        .ok_or_else(|| CliError::Usage("missing JSON object end".to_owned()))?;
                    let parsed: Value = serde_json::from_str(&body_part[start..=end])?;
                    Ok::<Value, CliError>(parsed)
                }
            };

            let requested_caps: Vec<String> = aecr_axp::AEC_CAPABILITY_NAMES
                .iter()
                .map(|name| format!("tool:{name}"))
                .collect();
            let open_body = serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "session.open",
                "params": {
                    "workspace": ws.path().to_string_lossy(),
                    "sandbox_tier": "dev-none",
                    "capabilities": requested_caps
                }
            })
            .to_string();
            let opened = send_rpc(open_body).await?;
            let sid = opened
                .pointer("/result/session_id")
                .and_then(Value::as_str)
                .ok_or_else(|| CliError::Usage("missing session_id".to_owned()))?
                .to_owned();
            let cap_token = opened
                .pointer("/result/cap_token")
                .and_then(Value::as_str)
                .ok_or_else(|| CliError::Usage("missing cap_token".to_owned()))?
                .to_owned();

            let idx_body = serde_json::json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "axp.index",
                "params": {
                    "session_id": sid,
                    "cap_token": cap_token,
                    "namespace": "aec"
                }
            })
            .to_string();
            let indexed = send_rpc(idx_body).await?;
            let entries = indexed
                .pointer("/result/entries")
                .and_then(Value::as_array)
                .ok_or_else(|| CliError::Usage("missing entries".to_owned()))?;
            assert_eq!(entries.len(), aecr_axp::READ_ONLY_AEC_CAPABILITY_NAMES.len());
            for entry in entries {
                let name = entry
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CliError::Usage("missing entry name".to_owned()))?;
                assert!(aecr_axp::READ_ONLY_AEC_CAPABILITY_NAMES.contains(&name));
            }

            handle.shutdown().await.map_err(CliError::Axp)?;
            Ok::<(), CliError>(())
        })?;
        Ok(())
    }
}
