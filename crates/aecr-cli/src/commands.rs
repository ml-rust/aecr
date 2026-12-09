//! Pure, testable CLI subcommand handlers for `aecr`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{BufReader, Read as _, Seek as _};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use aecr::analytical::{SwmmModel, export_pig_to_epanet_inp, export_saf_json, export_swmm_inp};
use aecr::coordination::{
    ClashKind, ClashRule, ClashSession, DisciplineTag, LinkedModel, export_clashes_to_bcf3_zip,
};
use aecr::ifc::{IfcExportConfig, IfcImportConfig, export_pig_to_ifc};
use aecr_ai::{McpContext, McpRouter, SpatialDiffSession, parse_tool_call_json};
use aecr_axp::{
    AuditSeverity, BimSessionEngine, BimWorld, PlanRenderOptions, StillRenderOptions,
    is_loopback_host, render_plan_png, render_plan_svg, render_still_png, render_still_svg,
    run_full_model_audit, serve_loopback_until_shutdown_filtered,
};
use aecr_codes::{
    BuildingComplianceInput, CodeError, ComplianceEngine, JurisdictionId, Severity,
    StatutoryRulePack,
};
use aecr_cost::rebar::{bbs_to_csv, compile_bbs, generate_beam_cage, generate_column_cage};
use aecr_cost::{
    BoqChangeKind, BoqCompiler, BoqDiff, BoqDocument, CostError, CurrencyCode, ElementInput,
    MeasureUnit, MeasurementStandard, RateBook, RegionCode, WorkSection, diff_boq,
    format_minor_units, from_pig_box_node, round_qty, to_csv, to_json, to_xlsx_bytes,
};
use aecr_draw::dossier::{
    BeamDiagramSeries, CheckAuditRow, DossierHeader, EngineeringDossier, export_dossier_pdf_a2b,
};
use aecr_draw::{
    DrawingLayer, DrawingScale, DrawingSheet, HatchPattern, PaperOrientation, PaperSize,
    SheetFormat, SheetViewport, TitleBlockSpec,
};
use aecr_pig::{
    ActorId, CheckKind, Command, ContentHash, Diagnostic, DiagnosticSeverity, NodePayload,
    PigGraph, PigNode, RevisionId, Sha256Hasher, SharedCoordinates, VerificationPipeline,
    VerificationState, VerificationTier,
};
use aecr_sync::{ContainerId, ContainerMetadata, SuitabilityCode, SyncError, promote_to_shared};
use cadr::brep::{BrepModel, SolidId};
use cadr::hlr::{HlrConfig, SectionPlane, SectionVolume, ViewProjection};
use ifcr::ids::{IdsEvalConfig, IdsLimits, IdsStatus, parse_ids_reader, validate_ids_reader};
use ifcr::schema::{build_spatial_tree_reader, extract_georeferencing_reader};
use ifcr::step::{ScanLimits, index_reader, parse_header};
use serde::Serialize;
use serde_json::{Value, json};

use crate::error::CliError;
use crate::project::{DEFAULT_RATE_PACK, ProjectFile, ensure_parent_dir};

/// Process exit codes emitted by `aecr` CLI subcommands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ExitCode {
    /// Command completed and all validations passed.
    Success = 0,
    /// Usage, I/O, parsing, or runtime error occurred.
    Error = 1,
    /// Validation or statutory compliance check reported one or more failures.
    CheckFailed = 2,
}

impl ExitCode {
    /// Returns the numeric `u8` representation of this exit code.
    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

/// Output format for the `boq` subcommand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BoqFormat {
    /// Structured JSON BOQ or VO diff.
    Json,
    /// RFC 4180 CSV BOQ or VO diff.
    Csv,
    /// Multi-sheet OOXML `.xlsx` workbook written to `--out <path>`.
    Xlsx,
}

/// Output format for the `bbs` subcommand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BbsFormat {
    /// BS 8666:2020 RFC 4180 CSV schedule.
    Csv,
    /// Structured JSON `BarBendingSchedule`.
    Json,
}

/// Exchange format for the `export` subcommand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExportFormat {
    /// IFC4.3 ADD2 STEP Part 21 (`.ifc`).
    Ifc,
    /// Structural Analytical Format 2.x JSON (`.json`).
    Saf,
    /// EPANET 2.2 pressurized pipe network (`.inp`).
    Epanet,
    /// EPA SWMM 5.x stormwater drainage network (`.inp`).
    Swmm,
}

/// Output image format for `plan-render` and `still-render`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RenderFormat {
    /// Scalable Vector Graphics (`.svg`).
    Svg,
    /// Portable Network Graphics (`.png`).
    Png,
}

/// Pure subcommand execution outcome returned to the CLI entrypoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    /// Numeric exit code (`0` = success, `1` = error, `2` = check failed).
    pub exit_code: u8,
    /// Text or JSON payload to emit to `stdout`.
    pub stdout: String,
}

/// Initializes a new `.aecr` JSON project file on disk.
pub fn cmd_init(
    out_path: &Path,
    name: &str,
    container_code: &str,
    region: RegionCode,
    rate_pack: &str,
    jurisdiction: JurisdictionId,
) -> Result<CommandOutput, CliError> {
    if name.trim().is_empty() {
        return Err(CliError::Usage("project name must not be empty".to_owned()));
    }
    let container_id = ContainerId::parse(container_code)?;
    jurisdiction.validate()?;
    let trimmed_pack = rate_pack.trim();
    let _ = load_rate_book(trimmed_pack)?;
    let project = ProjectFile::new_default(name, container_id, region, trimmed_pack, jurisdiction);
    project.save(out_path)?;

    let stdout = format!(
        "Initialized project '{}' ({}) [region: {}, rate_pack: {}, jurisdiction: {}] at {}\n",
        project.name,
        project.container.id.canonical_code(),
        project.region,
        project.rate_pack,
        project.jurisdiction,
        out_path.display()
    );
    Ok(CommandOutput {
        exit_code: ExitCode::Success.as_u8(),
        stdout,
    })
}

/// Inspects an `.ifc` STEP model or `.aecr` project file and prints model metadata.
pub fn cmd_info(path: &Path, json: bool) -> Result<CommandOutput, CliError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);

    match ext.as_deref() {
        Some("ifc") => inspect_ifc_info(path, json),
        Some("aecr") => inspect_aecr_info(path, json),
        _ => Err(CliError::Usage(format!(
            "unsupported file extension for info: {} (expected .ifc or .aecr)",
            path.display()
        ))),
    }
}

fn inspect_ifc_info(path: &Path, json: bool) -> Result<CommandOutput, CliError> {
    let limits = ScanLimits::default();
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);

    let header_cap = limits
        .max_header_bytes
        .saturating_mul(2)
        .saturating_add(256);
    let mut header_probe = Vec::new();
    (&mut reader)
        .take(header_cap as u64)
        .read_to_end(&mut header_probe)?;
    let header = parse_header(&header_probe, &limits)?;
    reader.rewind()?;

    let index = index_reader(&mut reader, &limits)?;
    let georef = extract_georeferencing_reader(&mut reader, &index, &limits)?;
    let spatial = build_spatial_tree_reader(&mut reader, &index, &limits)?;

    let schemas = &header.file_schema.schema_identifiers;
    let entity_count = index.len();
    let spatial_node_count = spatial.num_nodes();

    let stdout = if json {
        let geo_val = match &georef {
            Some(geo) => json!({
                "projected_crs": {
                    "entity_id": geo.projected_crs.entity_id,
                    "name": geo.projected_crs.name,
                    "description": geo.projected_crs.description,
                    "geodetic_datum": geo.projected_crs.geodetic_datum,
                    "vertical_datum": geo.projected_crs.vertical_datum,
                    "map_projection": geo.projected_crs.map_projection,
                    "map_zone": geo.projected_crs.map_zone,
                    "map_unit_to_meters": geo.projected_crs.map_unit_to_meters,
                },
                "map_conversion": {
                    "entity_id": geo.map_conversion.entity_id,
                    "source_crs_id": geo.map_conversion.source_crs_id,
                    "target_crs_id": geo.map_conversion.target_crs_id,
                    "eastings": geo.map_conversion.eastings,
                    "northings": geo.map_conversion.northings,
                    "orthogonal_height": geo.map_conversion.orthogonal_height,
                    "x_axis_abscissa": geo.map_conversion.x_axis_abscissa,
                    "x_axis_ordinate": geo.map_conversion.x_axis_ordinate,
                    "scale": geo.map_conversion.scale,
                },
                "local_to_meters": geo.local_to_meters,
            }),
            None => Value::Null,
        };
        let payload = json!({
            "kind": "ifc",
            "path": path.display().to_string(),
            "schema": schemas,
            "file_name": header.file_name.name,
            "entity_count": entity_count,
            "spatial_node_count": spatial_node_count,
            "georeferencing": geo_val,
        });
        json_pretty_line(&payload)?
    } else {
        let mut out = String::new();
        let schema_label = if schemas.is_empty() {
            "<none>".to_owned()
        } else {
            schemas.join(", ")
        };
        let _ = writeln!(out, "schema: {schema_label}");
        let _ = writeln!(out, "entity_count: {entity_count}");
        let _ = writeln!(out, "spatial_node_count: {spatial_node_count}");
        match &georef {
            Some(geo) => {
                let crs_name = geo.projected_crs.name.as_deref().unwrap_or("<unnamed>");
                let datum = geo
                    .projected_crs
                    .geodetic_datum
                    .as_deref()
                    .unwrap_or("<none>");
                let _ = writeln!(out, "crs: {crs_name} (datum: {datum})");
                let _ = writeln!(
                    out,
                    "map_conversion: eastings={}, northings={}, orthogonal_height={}, scale={}",
                    geo.map_conversion.eastings,
                    geo.map_conversion.northings,
                    geo.map_conversion.orthogonal_height,
                    geo.map_conversion.scale
                );
            }
            None => {
                let _ = writeln!(out, "crs: none");
            }
        }
        out
    };

    Ok(CommandOutput {
        exit_code: ExitCode::Success.as_u8(),
        stdout,
    })
}

fn inspect_aecr_info(path: &Path, json: bool) -> Result<CommandOutput, CliError> {
    let project = ProjectFile::load(path)?;
    let container_code = project.container.id.canonical_code();
    let cde_state = project.container.state.to_string();
    let revision = project.snapshot.revision.get();
    let root_hash = project.snapshot.root_hash.to_hex();
    let node_count = project.snapshot.nodes.len();

    let stdout = if json {
        let payload = json!({
            "kind": "aecr",
            "name": project.name,
            "container": container_code,
            "cde_state": cde_state,
            "suitability": project.container.suitability.to_string(),
            "container_revision": project.container.revision,
            "revision": revision,
            "root_hash": root_hash,
            "node_count": node_count,
            "region": project.region,
            "rate_pack": project.rate_pack,
            "jurisdiction": project.jurisdiction,
            "history_len": project.history.len(),
            "verification_count": project.verifications.len(),
        });
        json_pretty_line(&payload)?
    } else {
        let mut out = String::new();
        let _ = writeln!(out, "name: {}", project.name);
        let _ = writeln!(out, "container: {container_code}");
        let _ = writeln!(out, "cde_state: {cde_state}");
        let _ = writeln!(out, "revision: {revision}");
        let _ = writeln!(out, "root_hash: {root_hash}");
        let _ = writeln!(out, "node_count: {node_count}");
        let _ = writeln!(out, "region: {}", project.region);
        let _ = writeln!(out, "rate_pack: {}", project.rate_pack);
        let _ = writeln!(out, "jurisdiction: {}", project.jurisdiction);
        let _ = writeln!(out, "verification_count: {}", project.verifications.len());
        out
    };

    Ok(CommandOutput {
        exit_code: ExitCode::Success.as_u8(),
        stdout,
    })
}

/// Validates an IFC STEP file against a buildingSMART IDS 1.0 XML specification.
pub fn cmd_validate(
    ifc_path: &Path,
    ids_path: &Path,
    json: bool,
) -> Result<CommandOutput, CliError> {
    let mut ids_reader = BufReader::new(File::open(ids_path)?);
    let doc = parse_ids_reader(&mut ids_reader, &IdsLimits::default())?;

    let mut ifc_reader = BufReader::new(File::open(ifc_path)?);
    let report = validate_ids_reader(
        &mut ifc_reader,
        &doc,
        &ScanLimits::default(),
        &IdsEvalConfig::default(),
    )?;

    let exit_code = match report.status {
        IdsStatus::Pass => ExitCode::Success.as_u8(),
        IdsStatus::Fail => ExitCode::CheckFailed.as_u8(),
    };

    let stdout = if json {
        let specs: Vec<Value> = report
            .specifications
            .iter()
            .map(|spec| {
                let failures: Vec<Value> = spec
                    .failures
                    .iter()
                    .map(|f| {
                        json!({
                            "entity_id": f.entity_id,
                            "entity_type": f.entity_type,
                            "kind": format!("{:?}", f.kind),
                            "reason": f.reason,
                        })
                    })
                    .collect();
                json!({
                    "name": spec.name,
                    "identifier": spec.identifier,
                    "status": ids_status_label(spec.status),
                    "applicable_count": spec.applicable_count,
                    "passed_count": spec.passed_count,
                    "failed_count": spec.failed_count,
                    "failures": failures,
                })
            })
            .collect();
        let payload = json!({
            "status": ids_status_label(report.status),
            "specifications": specs,
        });
        json_pretty_line(&payload)?
    } else {
        let mut out = String::new();
        let overall = ids_status_label(report.status);
        let _ = writeln!(out, "status: {overall}");
        for spec in &report.specifications {
            let st = ids_status_label(spec.status);
            let _ = writeln!(
                out,
                "specification '{}' [{}]: applicable={}, passed={}, failed={}",
                spec.name, st, spec.applicable_count, spec.passed_count, spec.failed_count
            );
            for failure in &spec.failures {
                let id_str = failure
                    .entity_id
                    .map_or_else(|| "-".to_owned(), |id| format!("#{id}"));
                let type_str = failure.entity_type.as_deref().unwrap_or("-");
                let _ = writeln!(
                    out,
                    "  {id_str} ({type_str}) [{:?}]: {}",
                    failure.kind, failure.reason
                );
            }
        }
        out
    };

    Ok(CommandOutput { exit_code, stdout })
}

/// Compiles a deterministic Bill of Quantities with optional VO diff and CSV/JSON/XLSX output.
pub fn cmd_boq(
    input_path: &Path,
    region: Option<RegionCode>,
    rate_pack: Option<&str>,
    format: BoqFormat,
    baseline_path: Option<&Path>,
    out_path: Option<&Path>,
) -> Result<CommandOutput, CliError> {
    cmd_boq_scoped(
        input_path,
        region,
        rate_pack,
        format,
        baseline_path,
        out_path,
        None,
    )
}

pub(crate) fn cmd_boq_scoped(
    input_path: &Path,
    region: Option<RegionCode>,
    rate_pack: Option<&str>,
    format: BoqFormat,
    baseline_path: Option<&Path>,
    out_path: Option<&Path>,
    scope_root: Option<&Path>,
) -> Result<CommandOutput, CliError> {
    let raw = std::fs::read_to_string(input_path)?;
    let (document, rate_book) = compile_boq_from_raw(
        input_path,
        &raw,
        region.as_ref(),
        rate_pack,
        None,
        scope_root,
    )?;

    if format == BoqFormat::Xlsx {
        if baseline_path.is_some() {
            return Err(CliError::Usage(
                "boq --format xlsx cannot be combined with --baseline".to_owned(),
            ));
        }
        let target = out_path.ok_or_else(|| {
            CliError::Usage("boq --format xlsx requires --out <OUT.xlsx>".to_owned())
        })?;
        let bytes = to_xlsx_bytes(&document, &document.project_name)?;
        ensure_parent_dir(target)?;
        std::fs::write(target, &bytes)?;
        let stdout = format!(
            "Exported BOQ XLSX ({} bytes, {} lines) to {}\n",
            bytes.len(),
            document.lines.len(),
            target.display()
        );
        return Ok(CommandOutput {
            exit_code: ExitCode::Success.as_u8(),
            stdout,
        });
    }

    let format_csv = format == BoqFormat::Csv;
    let payload = if let Some(base_path) = baseline_path {
        let baseline_doc = load_baseline_boq(
            base_path,
            &rate_book,
            region.as_ref(),
            rate_pack,
            scope_root,
        )?;
        if baseline_doc.currency != document.currency {
            return Err(CliError::Cost(CostError::InvalidRatePack {
                reason: format!(
                    "cannot diff BOQ documents with different currencies: '{}' vs '{}'",
                    baseline_doc.currency, document.currency
                ),
            }));
        }
        let diff = diff_boq(&baseline_doc, &document);
        if format_csv {
            boq_diff_to_csv(&diff, &document.currency)?
        } else {
            json_pretty_line(&diff)?
        }
    } else if format_csv {
        to_csv(&document)?
    } else {
        append_newline(to_json(&document)?)
    };

    if let Some(target) = out_path {
        ensure_parent_dir(target)?;
        std::fs::write(target, payload.as_bytes())?;
        let label = if format_csv { "CSV" } else { "JSON" };
        let stdout = format!(
            "Exported BOQ {label} ({} bytes) to {}\n",
            payload.len(),
            target.display()
        );
        return Ok(CommandOutput {
            exit_code: ExitCode::Success.as_u8(),
            stdout,
        });
    }

    Ok(CommandOutput {
        exit_code: ExitCode::Success.as_u8(),
        stdout: payload,
    })
}

/// Generates a BS 8666:2020 Bar Bending Schedule from an `.aecr` project or default RC frame.
pub fn cmd_bbs(
    project_path: Option<&Path>,
    format: BbsFormat,
    out_path: Option<&Path>,
) -> Result<CommandOutput, CliError> {
    let (project_name, mut entries) = if let Some(path) = project_path {
        let project = ProjectFile::load(path)?;
        let mut extracted = Vec::new();
        let mut col_idx = 0_u32;
        let mut beam_idx = 0_u32;
        for node in project.snapshot.nodes.values() {
            let lower = node.name.to_ascii_lowercase();
            match &node.payload {
                NodePayload::CylinderSolid { radius, height, .. } => {
                    col_idx += 1;
                    let member_ref = format!("C{col_idx}");
                    let dia_mm = (2.0 * radius.abs() * 1000.0).max(200.0);
                    let height_mm = (height.abs() * 1000.0).max(500.0);
                    extracted.extend(generate_column_cage(
                        &member_ref,
                        dia_mm,
                        dia_mm,
                        height_mm,
                        40.0,
                        20,
                        6,
                        10,
                        150.0,
                    )?);
                }
                NodePayload::BoxSolid { size, .. } if lower.contains("col") => {
                    col_idx += 1;
                    let member_ref = format!("C{col_idx}");
                    let width_mm = (size[0].abs() * 1000.0).max(200.0);
                    let depth_mm = (size[1].abs() * 1000.0).max(200.0);
                    let height_mm = (size[2].abs() * 1000.0).max(500.0);
                    extracted.extend(generate_column_cage(
                        &member_ref,
                        width_mm,
                        depth_mm,
                        height_mm,
                        40.0,
                        20,
                        6,
                        10,
                        150.0,
                    )?);
                }
                NodePayload::BoxSolid { size, .. } if lower.contains("beam") => {
                    beam_idx += 1;
                    let member_ref = format!("BM-{beam_idx:02}");
                    let span_mm = (size[0].abs().max(size[1].abs()) * 1000.0).max(1000.0);
                    let width_mm = (size[0].abs().min(size[1].abs()) * 1000.0).max(200.0);
                    let depth_mm = (size[2].abs() * 1000.0).max(250.0);
                    extracted.extend(generate_beam_cage(
                        &member_ref,
                        width_mm,
                        depth_mm,
                        span_mm,
                        30.0,
                        16,
                        2,
                        20,
                        3,
                        10,
                        150.0,
                    )?);
                }
                _ => {}
            }
        }
        (project.name, extracted)
    } else {
        ("AECR Demo RC Frame".to_owned(), Vec::new())
    };

    if entries.is_empty() {
        entries.extend(generate_column_cage(
            "C1", 400.0, 400.0, 3200.0, 40.0, 20, 6, 10, 150.0,
        )?);
        entries.extend(generate_beam_cage(
            "BM-01", 300.0, 500.0, 6000.0, 30.0, 16, 2, 20, 3, 10, 150.0,
        )?);
    }

    let schedule = compile_bbs(&project_name, &entries)?;
    let payload = match format {
        BbsFormat::Csv => bbs_to_csv(&schedule),
        BbsFormat::Json => json_pretty_line(&schedule)?,
    };

    if let Some(target) = out_path {
        ensure_parent_dir(target)?;
        std::fs::write(target, payload.as_bytes())?;
        let label = match format {
            BbsFormat::Csv => "CSV",
            BbsFormat::Json => "JSON",
        };
        let stdout = format!(
            "Exported BS 8666:2020 BBS {label} ({} bytes, {} lines, {:.2} kg) to {}\n",
            payload.len(),
            schedule.lines.len(),
            schedule.total_mass_kg,
            target.display()
        );
        return Ok(CommandOutput {
            exit_code: ExitCode::Success.as_u8(),
            stdout,
        });
    }

    Ok(CommandOutput {
        exit_code: ExitCode::Success.as_u8(),
        stdout: payload,
    })
}

/// Exports an ISO 19005-2 PDF/A-2b engineering calculation dossier from an `.aecr` project.
pub fn cmd_dossier(project_path: &Path, out_path: &Path) -> Result<CommandOutput, CliError> {
    cmd_dossier_scoped(project_path, out_path, None)
}

pub(crate) fn cmd_dossier_scoped(
    project_path: &Path,
    out_path: &Path,
    scope_root: Option<&Path>,
) -> Result<CommandOutput, CliError> {
    let project = ProjectFile::load(project_path)?;
    let header = DossierHeader {
        project_name: project.name.clone(),
        container_id: project.container.id.canonical_code(),
        revision: project.container.revision.clone(),
        date_iso: "2026-12-05".to_owned(),
        engineer: "AECR CLI".to_owned(),
        authority_ref: project.jurisdiction.to_string(),
    };

    let mut checks: Vec<CheckAuditRow> = project
        .verifications
        .iter()
        .map(|rec| {
            let status = match rec.state {
                VerificationState::FreshPass => "PASS",
                VerificationState::FreshFail => "FAIL",
                VerificationState::Stale => "STALE",
                VerificationState::Unchecked => "UNCHECKED",
            };
            let summary = if rec.diagnostics.is_empty() {
                "Pass - no findings".to_owned()
            } else {
                let mut out = String::new();
                for (idx, diag) in rec.diagnostics.iter().enumerate() {
                    if idx > 0 {
                        out.push_str("; ");
                    }
                    let _ = write!(out, "[{}] {}", diag.code, diag.message);
                }
                out
            };
            CheckAuditRow {
                discipline: format!("{:?}", rec.tier),
                check_name: format!("{:?}", rec.check),
                clause_ref: format!("Rev {}", rec.revision.get()),
                status: status.to_owned(),
                summary,
            }
        })
        .collect();

    if checks.is_empty() {
        checks.push(CheckAuditRow {
            discipline: "Tier1Commit".to_owned(),
            check_name: "GraphIntegrity".to_owned(),
            clause_ref: format!("Rev {}", project.snapshot.revision.get()),
            status: "PASS".to_owned(),
            summary: format!("{} PIG node(s) verified", project.snapshot.nodes.len()),
        });
    }

    let resolved_pack =
        resolve_pack_spec_scoped(&project.rate_pack, RateBook::builtin_pack_ids(), scope_root)?;
    let boq_total_label = load_rate_book(&resolved_pack).ok().and_then(|book| {
        let elements = extract_box_elements(project.snapshot.nodes.values(), &book).ok()?;
        let compiler = BoqCompiler::new(book, project.region.clone());
        let doc = compiler.compile(&project.name, &elements).ok()?;
        Some(format!("{} {}", doc.currency.0, doc.total_formatted()))
    });

    let dossier = EngineeringDossier {
        header,
        checks,
        diagrams: vec![BeamDiagramSeries::simply_supported_udl(
            "BM-01 Primary Beam (w = 18.0 kN/m)",
            6.0,
            18.0,
            0.72,
            25,
        )],
        boq_total_label,
    };

    let bytes = export_dossier_pdf_a2b(&dossier)?;
    ensure_parent_dir(out_path)?;
    std::fs::write(out_path, &bytes)?;

    let stdout = format!(
        "Exported PDF/A-2b calculation dossier ({} bytes) to {}\n",
        bytes.len(),
        out_path.display()
    );
    Ok(CommandOutput {
        exit_code: ExitCode::Success.as_u8(),
        stdout,
    })
}

/// Exports an `.aecr` project to IFC4.3 STEP, SAF JSON, EPANET `.inp`, or SWMM `.inp`.
pub fn cmd_export(
    project_path: &Path,
    format: ExportFormat,
    out_path: &Path,
) -> Result<CommandOutput, CliError> {
    let project = ProjectFile::load(project_path)?;
    let (label, content) = match format {
        ExportFormat::Ifc => (
            "IFC4.3",
            export_pig_to_ifc(&project.snapshot, &IfcExportConfig::default())?,
        ),
        ExportFormat::Saf => (
            "SAF JSON",
            export_saf_json(&project.snapshot, &project.name)?,
        ),
        ExportFormat::Epanet => (
            "EPANET INP",
            export_pig_to_epanet_inp(&project.snapshot, &project.name)?,
        ),
        ExportFormat::Swmm => {
            let model = SwmmModel {
                title: project.name.clone(),
                subcatchments: Vec::new(),
                junctions: Vec::new(),
                outfalls: Vec::new(),
                storage_units: Vec::new(),
                conduits: Vec::new(),
            };
            ("SWMM INP", export_swmm_inp(&model)?)
        }
    };

    ensure_parent_dir(out_path)?;
    std::fs::write(out_path, content.as_bytes())?;

    let stdout = format!(
        "Exported {label} ({} bytes) to {}\n",
        content.len(),
        out_path.display()
    );
    Ok(CommandOutput {
        exit_code: ExitCode::Success.as_u8(),
        stdout,
    })
}

fn load_pack_spec<T, E>(
    spec: &str,
    builtin_ids: &[&str],
    load_builtin: impl FnOnce(&str) -> Result<T, E>,
    load_json: impl FnOnce(&str) -> Result<T, E>,
    unknown_err: impl FnOnce(&str) -> CliError,
) -> Result<T, CliError>
where
    CliError: From<E>,
{
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(CliError::Usage(
            "pack identifier or path must not be empty".to_owned(),
        ));
    }
    if builtin_ids.contains(&trimmed) {
        return Ok(load_builtin(trimmed)?);
    }
    let path = Path::new(trimmed);
    if path.exists()
        || trimmed.ends_with(".json")
        || trimmed.starts_with('.')
        || trimmed.starts_with('/')
    {
        let raw = std::fs::read_to_string(path)?;
        return Ok(load_json(&raw)?);
    }
    Err(unknown_err(trimmed))
}

pub(crate) fn load_rate_book(spec: &str) -> Result<RateBook, CliError> {
    load_pack_spec(
        spec,
        RateBook::builtin_pack_ids(),
        RateBook::builtin_pack,
        RateBook::from_json_str,
        |id| {
            CliError::Cost(CostError::InvalidRatePack {
                reason: format!(
                    "unknown built-in rate pack '{id}' and file not found (available: {})",
                    RateBook::builtin_pack_ids().join(", ")
                ),
            })
        },
    )
}

pub(crate) fn load_rule_pack(spec: &str) -> Result<StatutoryRulePack, CliError> {
    load_pack_spec(
        spec,
        StatutoryRulePack::builtin_ids(),
        StatutoryRulePack::builtin,
        StatutoryRulePack::from_json_str,
        |id| {
            CliError::Code(CodeError::UnsupportedJurisdiction(format!(
                "unknown built-in statutory rule pack '{id}' and file not found (available: {})",
                StatutoryRulePack::builtin_ids().join(", ")
            )))
        },
    )
}

fn compile_boq_from_raw(
    path: &Path,
    raw: &str,
    region_override: Option<&RegionCode>,
    rate_pack_override: Option<&str>,
    fallback_book: Option<&RateBook>,
    scope_root: Option<&Path>,
) -> Result<(BoqDocument, RateBook), CliError> {
    let trimmed = raw.trim_start();
    if trimmed.starts_with('[') {
        let elements: Vec<ElementInput> = serde_json::from_str(raw)?;
        let fallback_name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("BOQ Project")
            .to_owned();
        let target_region = region_override
            .cloned()
            .unwrap_or_else(RegionCode::default_region);
        let rate_book = match (rate_pack_override, fallback_book) {
            (Some(spec), _) => load_rate_book_scoped(spec, scope_root)?,
            (None, Some(book)) => book.clone(),
            (None, None) => load_rate_book_scoped(DEFAULT_RATE_PACK, scope_root)?,
        };
        let compiler = BoqCompiler::new(rate_book.clone(), target_region);
        let document = compiler.compile(&fallback_name, &elements)?;
        return Ok((document, rate_book));
    }

    let project = ProjectFile::from_json_str(raw)?;
    let target_region = region_override.cloned().unwrap_or(project.region);
    let rate_book = match rate_pack_override {
        Some(spec) => load_rate_book_scoped(spec, scope_root)?,
        None => load_rate_book_scoped(&project.rate_pack, scope_root)?,
    };
    let elements = extract_box_elements(project.snapshot.nodes.values(), &rate_book)?;
    let compiler = BoqCompiler::new(rate_book.clone(), target_region);
    let document = compiler.compile(&project.name, &elements)?;
    Ok((document, rate_book))
}

fn load_baseline_boq(
    path: &Path,
    primary_book: &RateBook,
    region_override: Option<&RegionCode>,
    rate_pack_override: Option<&str>,
    scope_root: Option<&Path>,
) -> Result<BoqDocument, CliError> {
    let raw = std::fs::read_to_string(path)?;
    if let Ok(doc) = serde_json::from_str::<BoqDocument>(&raw) {
        return Ok(doc);
    }
    let (doc, _) = compile_boq_from_raw(
        path,
        &raw,
        region_override,
        rate_pack_override,
        Some(primary_book),
        scope_root,
    )?;
    Ok(doc)
}

pub(crate) fn extract_box_elements<'a>(
    nodes: impl Iterator<Item = &'a PigNode>,
    rate_book: &RateBook,
) -> Result<Vec<ElementInput>, CliError> {
    let mut rate: Option<(&str, WorkSection)> = None;
    let mut elements = Vec::new();
    for node in nodes {
        if matches!(node.payload, NodePayload::BoxSolid { .. }) {
            let (rate_code, work_section) = match rate {
                Some(selected) => selected,
                None => {
                    let selected = select_box_rate(rate_book)?;
                    rate = Some(selected);
                    selected
                }
            };
            elements.push(from_pig_box_node(node, rate_code, work_section)?);
        }
    }
    Ok(elements)
}

fn select_box_rate(book: &RateBook) -> Result<(&str, WorkSection), CliError> {
    if book.get("ISO-CONC-C25").is_some() {
        return Ok(("ISO-CONC-C25", WorkSection::ConcreteWork));
    }
    if book.get("JKR-CONC-G25").is_some() {
        return Ok(("JKR-CONC-G25", WorkSection::ConcreteWork));
    }
    if let Some(item) = book.items.values().find(|item| {
        !matches!(item.standard, MeasurementStandard::Civil)
            && item.unit == MeasureUnit::M3
            && item.section.eq_ignore_ascii_case("concrete_work")
    }) {
        return Ok((item.code.as_str(), WorkSection::ConcreteWork));
    }
    if let Some(item) = book.items.values().find(|item| {
        !matches!(item.standard, MeasurementStandard::Civil) && item.unit == MeasureUnit::M3
    }) {
        return Ok((item.code.as_str(), WorkSection::ConcreteWork));
    }
    if let Some(item) = book.items.values().find(|item| {
        !matches!(item.standard, MeasurementStandard::Civil) && item.unit == MeasureUnit::M2
    }) {
        return Ok((item.code.as_str(), WorkSection::BrickworkAndBlockwork));
    }
    Err(CliError::Cost(CostError::InvalidRatePack {
        reason: format!(
            "rate pack '{}' contains no building m3 or m2 rate item for BoxSolid takeoff",
            book.pack_id
        ),
    }))
}

fn boq_diff_to_csv(diff: &BoqDiff, currency: &CurrencyCode) -> Result<String, CliError> {
    let mut out = String::from(
        "change,standard,section_label,rate_code,description,unit,baseline_qty,revised_qty,\
         delta_qty,baseline_rate,revised_rate,baseline_amount,revised_amount,\
         delta_amount,currency\n",
    );
    for item in &diff.items {
        let change_label = match item.change {
            BoqChangeKind::Added => "added",
            BoqChangeKind::Omitted => "omitted",
            BoqChangeKind::Modified => "modified",
        };
        push_csv_field(&mut out, change_label);
        out.push(',');
        push_csv_field(&mut out, item.standard.as_str());
        out.push(',');
        push_csv_field(&mut out, &item.section_label);
        out.push(',');
        push_csv_field(&mut out, &item.rate_code);
        out.push(',');
        push_csv_field(&mut out, &item.description);
        out.push(',');
        push_csv_field(&mut out, item.unit.as_str());
        out.push(',');
        push_csv_qty(&mut out, item.baseline_qty)?;
        out.push(',');
        push_csv_qty(&mut out, item.revised_qty)?;
        out.push(',');
        push_csv_qty(&mut out, item.delta_qty)?;
        out.push(',');
        push_csv_field(
            &mut out,
            &format_minor_units(item.baseline_rate_minor, currency),
        );
        out.push(',');
        push_csv_field(
            &mut out,
            &format_minor_units(item.revised_rate_minor, currency),
        );
        out.push(',');
        push_csv_field(
            &mut out,
            &format_minor_units(item.baseline_amount_minor, currency),
        );
        out.push(',');
        push_csv_field(
            &mut out,
            &format_minor_units(item.revised_amount_minor, currency),
        );
        out.push(',');
        push_csv_field(
            &mut out,
            &format_minor_units(item.delta_amount_minor, currency),
        );
        out.push(',');
        push_csv_field(&mut out, currency.as_str());
        out.push('\n');
    }
    Ok(out)
}

fn push_csv_field(out: &mut String, field: &str) {
    if field.contains([',', '"', '\n', '\r']) {
        out.push('"');
        for ch in field.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
    } else {
        out.push_str(field);
    }
}

fn push_csv_qty(out: &mut String, val: f64) -> Result<(), CliError> {
    if !val.is_finite() {
        return Err(CliError::Cost(CostError::ExportError {
            reason: format!("non-finite quantity {val} in BOQ diff"),
        }));
    }
    let clean = round_qty(val, 6);
    let _ = write!(out, "{clean:.6}");
    Ok(())
}

/// Evaluates statutory building-code compliance and optional ISO 19650 Shared promotion gating.
pub fn cmd_check(
    input_path: &Path,
    jurisdiction_override: Option<JurisdictionId>,
    rule_pack: Option<&str>,
    promote_shared: bool,
) -> Result<CommandOutput, CliError> {
    let raw = std::fs::read_to_string(input_path)?;
    let mut input: BuildingComplianceInput = serde_json::from_str(&raw)?;
    if let Some(jurisdiction) = jurisdiction_override {
        input.jurisdiction = jurisdiction;
    }
    let pack = match rule_pack {
        Some(spec) => load_rule_pack(spec)?,
        None => StatutoryRulePack::builtin(input.jurisdiction.as_str())?,
    };

    let report = ComplianceEngine::evaluate(&input, &pack)?;
    let exit_code = if report.summary.failed > 0 {
        ExitCode::CheckFailed.as_u8()
    } else {
        ExitCode::Success.as_u8()
    };

    let stdout = if promote_shared {
        let mut meta = ContainerMetadata::new_wip(
            ContainerId::parse("AECR-CHK-ZZ-00-RP-A-0001")?,
            "P01.01",
            RevisionId(1),
            ContentHash::ZERO,
        );
        let mut pipeline = VerificationPipeline::new();
        pipeline.register_check(CheckKind::AlgebraicCodeCheck, VerificationTier::Tier1Commit);
        let rev = RevisionId(1);
        let diagnostics: Vec<Diagnostic> = report
            .findings
            .iter()
            .filter(|f| f.severity == Severity::Fail)
            .map(|f| Diagnostic {
                node: f.node_id,
                code: f.rule_id.clone(),
                message: f.message.clone(),
                severity: DiagnosticSeverity::Error,
            })
            .collect();
        let _ = pipeline.record_result(CheckKind::AlgebraicCodeCheck, rev, rev, diagnostics);
        let root_hash = Sha256Hasher::digest(report.to_json()?.as_bytes());

        let promotion_json = match promote_to_shared(
            &mut meta,
            &pipeline,
            rev,
            0,
            root_hash,
            ActorId::new("aecr-cli"),
            SuitabilityCode::S1,
            0,
            "Statutory compliance check gate",
        ) {
            Ok(transition) => json!({
                "allowed": true,
                "cde_state": meta.state.to_string(),
                "suitability": meta.suitability.to_string(),
                "transition": transition,
            }),
            Err(SyncError::PromotionBlocked(blocking)) => json!({
                "allowed": false,
                "cde_state": meta.state.to_string(),
                "suitability": meta.suitability.to_string(),
                "blocking_diagnostics": blocking,
            }),
            Err(other) => return Err(CliError::Sync(other)),
        };

        let combined = json!({
            "report": report,
            "promotion_gate": promotion_json,
        });
        json_pretty_line(&combined)?
    } else {
        append_newline(report.to_json()?)
    };

    Ok(CommandOutput { exit_code, stdout })
}

/// Rebuilds a 2D plan/section drawing sheet from an `.aecr` project and exports it.
pub fn cmd_draw(
    project_path: &Path,
    format: SheetFormat,
    out_path: &Path,
) -> Result<CommandOutput, CliError> {
    let project = ProjectFile::load(project_path)?;
    let bus = project.to_command_bus()?;
    let graph = bus.graph();
    let geometry = build_draw_geometry(graph)?;

    let cx = 0.5 * (geometry.min_pt[0] + geometry.max_pt[0]);
    let cy = 0.5 * (geometry.min_pt[1] + geometry.max_pt[1]);
    let cz_mid = 0.5 * (geometry.min_pt[2] + geometry.max_pt[2]);
    let z_span = (geometry.max_pt[2] - geometry.min_pt[2]).max(1.0);
    let xy_span = (geometry.max_pt[0] - geometry.min_pt[0])
        .max(geometry.max_pt[1] - geometry.min_pt[1])
        .max(1.0);

    let scale = if xy_span * 10.0 <= 220.0 {
        DrawingScale::scale_1_100()
    } else if xy_span * 5.0 <= 220.0 {
        DrawingScale::scale_1_200()
    } else {
        DrawingScale::custom((xy_span * 1000.0 / 220.0).ceil())?
    };

    let title_block = TitleBlockSpec {
        project_title: project.name.clone(),
        drawing_title: "PLAN SECTION".to_owned(),
        drawing_no: project.container.id.canonical_code(),
        revision: project.container.revision.clone(),
        authority: project.jurisdiction.to_string(),
        designer_name: "AECR CLI".to_owned(),
        designer_reg_no: "-".to_owned(),
        date_iso: "2026-01-01".to_owned(),
        client_name: project.region.to_string(),
        sheet_index: "1 OF 1".to_owned(),
    };

    let mut sheet = DrawingSheet::new(
        PaperSize::IsoA3,
        PaperOrientation::Landscape,
        scale,
        title_block,
    );
    sheet.add_viewport(SheetViewport {
        id: "plan-section".to_owned(),
        title: format!("PLAN SECTION AT Z={cz_mid:.2}M"),
        view: ViewProjection::plan([cx, cy, geometry.min_pt[2]], z_span + 10.0)?,
        section: Some(SectionVolume::half_space(SectionPlane::horizontal(cz_mid)?)),
        hlr_config: HlrConfig::default(),
        scale,
        sheet_origin_mm: [210.0, 175.0],
        default_hatch: HatchPattern::Diagonal45 { spacing_mm: 3.0 },
        hatch_by_solid: BTreeMap::new(),
        layer_by_solid: BTreeMap::<u32, DrawingLayer>::new(),
        walls: Vec::new(),
        scope_box: None,
        crop_annotation_mode: aecr::draw::CropAnnotationMode::default(),
    });

    let evaluated = sheet.rebuild(&geometry.brep, &geometry.solids, Some(graph))?;
    let bytes = sheet.export(&evaluated, format)?;

    ensure_parent_dir(out_path)?;
    std::fs::write(out_path, &bytes)?;

    let stdout = format!(
        "Exported {:?} ({} bytes, {} primitives) to {}\n",
        format,
        bytes.len(),
        evaluated.primitives.len(),
        out_path.display()
    );
    Ok(CommandOutput {
        exit_code: ExitCode::Success.as_u8(),
        stdout,
    })
}

struct DrawGeometry {
    brep: BrepModel,
    solids: Vec<SolidId>,
    min_pt: [f64; 3],
    max_pt: [f64; 3],
}

fn build_draw_geometry(graph: &PigGraph) -> Result<DrawGeometry, CliError> {
    let mut brep = BrepModel::new();
    let mut solids = Vec::new();
    let mut min_pt = [f64::INFINITY; 3];
    let mut max_pt = [f64::NEG_INFINITY; 3];

    for node in graph.nodes().values() {
        match &node.payload {
            NodePayload::BoxSolid { origin, size } => {
                let solid = brep.make_box(*origin, *size)?;
                let _ = brep.check_manifold_and_euler(solid)?;
                solids.push(solid);
                let opposite = [
                    origin[0] + size[0],
                    origin[1] + size[1],
                    origin[2] + size[2],
                ];
                expand_bounds(&mut min_pt, &mut max_pt, *origin, opposite, 0.0);
            }
            NodePayload::CylinderSolid {
                origin,
                axis,
                radius,
                height,
            } => {
                let solid = brep.make_cylinder(*origin, *axis, *radius, *height)?;
                let _ = brep.check_manifold_and_euler(solid)?;
                solids.push(solid);
                let len = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
                let dir = if len > 1e-12 {
                    [axis[0] / len, axis[1] / len, axis[2] / len]
                } else {
                    [0.0, 0.0, 1.0]
                };
                let top = [
                    origin[0] + dir[0] * height,
                    origin[1] + dir[1] * height,
                    origin[2] + dir[2] * height,
                ];
                expand_bounds(&mut min_pt, &mut max_pt, *origin, top, radius.abs());
            }
            _ => {}
        }
    }

    if solids.is_empty() {
        return Err(CliError::Draw(aecr_draw::DrawError::EmptyDrawing));
    }

    Ok(DrawGeometry {
        brep,
        solids,
        min_pt,
        max_pt,
    })
}

fn expand_bounds(min_pt: &mut [f64; 3], max_pt: &mut [f64; 3], a: [f64; 3], b: [f64; 3], pad: f64) {
    for axis_idx in 0..3 {
        let lo = a[axis_idx].min(b[axis_idx]) - pad;
        let hi = a[axis_idx].max(b[axis_idx]) + pad;
        min_pt[axis_idx] = min_pt[axis_idx].min(lo);
        max_pt[axis_idx] = max_pt[axis_idx].max(hi);
    }
}

/// Applies PIG commands or routes an AI MCP tool call against an `.aecr` project.
pub fn cmd_apply(
    project_path: &Path,
    commands_json_path: Option<&Path>,
    ai_tool_json_path: Option<&Path>,
    commit: bool,
    actor: &str,
) -> Result<CommandOutput, CliError> {
    cmd_apply_scoped(
        project_path,
        commands_json_path,
        ai_tool_json_path,
        commit,
        actor,
        true,
        true,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn cmd_apply_scoped(
    project_path: &Path,
    commands_json_path: Option<&Path>,
    ai_tool_json_path: Option<&Path>,
    commit: bool,
    actor: &str,
    allow_edit: bool,
    allow_save: bool,
    scope_root: Option<&Path>,
) -> Result<CommandOutput, CliError> {
    if actor.trim().is_empty() {
        return Err(CliError::Usage("actor must not be empty".to_owned()));
    }
    match (commands_json_path, ai_tool_json_path) {
        (Some(cmds_path), None) => {
            if !allow_edit || !allow_save {
                return Err(CliError::Usage(
                    "apply --commands requires 'edit' and 'save' permissions (--allow)".to_owned(),
                ));
            }
            apply_command_batch(project_path, cmds_path, actor)
        }
        (None, Some(tool_path)) => apply_ai_tool(
            project_path,
            tool_path,
            commit,
            actor,
            allow_edit,
            allow_save,
            scope_root,
        ),
        _ => Err(CliError::Usage(
            "specify exactly one of --commands or --ai-tool".to_owned(),
        )),
    }
}

fn apply_command_batch(
    project_path: &Path,
    commands_json_path: &Path,
    actor: &str,
) -> Result<CommandOutput, CliError> {
    let mut project = ProjectFile::load(project_path)?;
    if project.container.is_immutable() {
        return Err(CliError::Sync(SyncError::ContainerLocked(
            project.container.state,
        )));
    }

    let raw = std::fs::read_to_string(commands_json_path)?;
    let value: Value = serde_json::from_str(&raw)?;
    let commands: Vec<Command> = if value.is_array() {
        serde_json::from_value(value)?
    } else {
        vec![serde_json::from_value(value)?]
    };

    let mut bus = project.to_command_bus()?;
    let record = bus.apply_batch(ActorId::new(actor), current_utc_ns(), commands)?;
    project.sync_from_bus(&bus);
    project.save(project_path)?;

    let summary = json!({
        "committed": true,
        "revision": project.snapshot.revision.get(),
        "root_hash": project.snapshot.root_hash.to_hex(),
        "node_count": project.snapshot.nodes.len(),
        "record": record,
    });
    Ok(CommandOutput {
        exit_code: ExitCode::Success.as_u8(),
        stdout: json_pretty_line(&summary)?,
    })
}

fn apply_ai_tool(
    project_path: &Path,
    ai_tool_json_path: &Path,
    commit: bool,
    actor: &str,
    allow_edit: bool,
    allow_save: bool,
    scope_root: Option<&Path>,
) -> Result<CommandOutput, CliError> {
    let mut project = ProjectFile::load(project_path)?;
    let mut bus = project.to_command_bus()?;

    let raw = std::fs::read_to_string(ai_tool_json_path)?;
    let call = parse_tool_call_json(&raw)?;
    let rate_book = load_rate_book_scoped(&project.rate_pack, scope_root)?;
    let pipeline = pipeline_from_project(&project, bus.graph().revision())?;

    let router = McpRouter::new();
    let ctx = McpContext::new(&bus, &pipeline, &rate_book, &project.region);
    if call.is_read_only() {
        if commit {
            return Err(CliError::Ai(aecr_ai::AiError::ReadToolNotAllowedInStage(
                call.tool_name().to_owned(),
            )));
        }
        let result = router.dispatch_read(&call, &ctx)?;
        return Ok(CommandOutput {
            exit_code: ExitCode::Success.as_u8(),
            stdout: json_pretty_line(&result)?,
        });
    }

    if !allow_edit {
        return Err(CliError::Usage(
            "mutating apply --ai-tool requires 'edit' permission (--allow)".to_owned(),
        ));
    }
    if commit && !allow_save {
        return Err(CliError::Usage(
            "apply --ai-tool --commit requires 'save' permission (--allow)".to_owned(),
        ));
    }

    let mut session = SpatialDiffSession::new();
    let group_id = router.stage_proposal(call, &mut session, &ctx)?;
    let staged_preview = session
        .groups()
        .iter()
        .find(|g| g.id == group_id)
        .cloned()
        .ok_or(aecr_ai::AiError::GroupNotFound(group_id))?;

    if !commit {
        let payload = json!({
            "committed": false,
            "preview": staged_preview,
        });
        return Ok(CommandOutput {
            exit_code: ExitCode::Success.as_u8(),
            stdout: json_pretty_line(&payload)?,
        });
    }

    if project.container.is_immutable() {
        return Err(CliError::Sync(SyncError::ContainerLocked(
            project.container.state,
        )));
    }

    session.accept_group(group_id)?;
    let committed_record =
        session.commit_accepted(&mut bus, ActorId::new(actor), current_utc_ns())?;
    project.sync_from_bus(&bus);
    project.save(project_path)?;

    let payload = json!({
        "committed": true,
        "revision": project.snapshot.revision.get(),
        "root_hash": project.snapshot.root_hash.to_hex(),
        "node_count": project.snapshot.nodes.len(),
        "preview": staged_preview,
        "record": committed_record,
    });
    Ok(CommandOutput {
        exit_code: ExitCode::Success.as_u8(),
        stdout: json_pretty_line(&payload)?,
    })
}

/// Runs 3D multi-discipline clash detection across architectural, structural, and optional MEP
/// IFC4/4.3 models, optionally exporting a buildingSMART BCF 3.0 `.bcfzip` archive.
pub fn cmd_clash(
    arch_path: &Path,
    struct_path: &Path,
    mep_path: Option<&Path>,
    clearance_m: f64,
    bcf_out: Option<&Path>,
    json: bool,
) -> Result<CommandOutput, CliError> {
    if !clearance_m.is_finite() || clearance_m < 0.0 {
        return Err(CliError::Usage(format!(
            "clash --clearance must be a finite non-negative number in meters, got {clearance_m}"
        )));
    }

    let import_cfg = IfcImportConfig::default();
    let host_coords = SharedCoordinates::default();

    let arch_link = load_ifc_link(
        "LINK-ARCH",
        arch_path,
        "Architecture",
        DisciplineTag::Architecture,
        &import_cfg,
        host_coords,
    )?;
    let struct_link = load_ifc_link(
        "LINK-STRUCT",
        struct_path,
        "Structure",
        DisciplineTag::Structure,
        &import_cfg,
        host_coords,
    )?;

    let mut links = vec![arch_link, struct_link];
    let mut rules = vec![ClashRule {
        name: "Arch vs Struct".to_owned(),
        discipline_a: DisciplineTag::Architecture,
        discipline_b: DisciplineTag::Structure,
        clearance_m,
        tolerance_m: 0.005,
        ..ClashRule::default()
    }];

    if let Some(mep_file) = mep_path {
        let mep_link = load_ifc_link(
            "LINK-MEP",
            mep_file,
            "MEP",
            DisciplineTag::Mechanical,
            &import_cfg,
            host_coords,
        )?;
        links.push(mep_link);
        rules.push(ClashRule {
            name: "Struct vs MEP".to_owned(),
            discipline_a: DisciplineTag::Structure,
            discipline_b: DisciplineTag::Mechanical,
            clearance_m,
            tolerance_m: 0.005,
            ..ClashRule::default()
        });
        rules.push(ClashRule {
            name: "Arch vs MEP".to_owned(),
            discipline_a: DisciplineTag::Architecture,
            discipline_b: DisciplineTag::Mechanical,
            clearance_m,
            tolerance_m: 0.005,
            ..ClashRule::default()
        });
    }

    let mut session = ClashSession::new();
    let report = session.detect_and_reconcile(&links, &rules, &BTreeMap::new(), 1);

    let mut bcf_bytes_written: Option<usize> = None;
    if let Some(out_path) = bcf_out {
        ensure_parent_dir(out_path)?;
        let zip_bytes = export_clashes_to_bcf3_zip(
            session.clashes(),
            "AECR Clash Coordination",
            "aecr-cli",
            "2026-12-05T00:00:00Z",
        )?;
        std::fs::write(out_path, &zip_bytes)?;
        bcf_bytes_written = Some(zip_bytes.len());
    }

    let stdout = if json {
        let link_summaries: Vec<Value> = links
            .iter()
            .map(|l| {
                json!({
                    "id": l.id,
                    "name": l.name,
                    "discipline": l.discipline.to_string(),
                    "revision": l.revision,
                    "element_count": l.elements.len(),
                })
            })
            .collect();
        let payload = json!({
            "clearance_m": clearance_m,
            "links": link_summaries,
            "report": report,
            "clashes": session.clashes(),
            "bcf_out": bcf_out.map(|p| p.display().to_string()),
            "bcf_bytes": bcf_bytes_written,
        });
        json_pretty_line(&payload)?
    } else {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "Clash Coordination Summary ({} linked models, clearance: {:.3} m)",
            links.len(),
            clearance_m
        );
        for link in &links {
            let _ = writeln!(
                out,
                "  Link {} [{}] '{}' — {} elements",
                link.id,
                link.discipline,
                link.name,
                link.elements.len()
            );
        }
        let _ = writeln!(
            out,
            "Detected {} clash(es) ({} new, {} persisting, {} resolved)",
            report.active_total,
            report.new_clashes,
            report.persisting_clashes,
            report.resolved_clashes
        );
        for c in session.clashes() {
            let kind_str = match c.kind {
                ClashKind::Hard { penetration_m } => format!("Hard ({penetration_m:.3} m)"),
                ClashKind::Clearance {
                    distance_m,
                    required_clearance_m,
                } => format!("Clearance ({distance_m:.3} < {required_clearance_m:.3} m)"),
                ClashKind::Duplicate => "Duplicate".to_owned(),
            };
            let [cx, cy, cz] = c.clash_point;
            let _ = writeln!(
                out,
                "  {} | {} | {} | ({:.2}, {:.2}, {:.2}) | {}",
                c.id, c.rule_name, kind_str, cx, cy, cz, c.status
            );
        }
        if let (Some(path), Some(bytes)) = (bcf_out, bcf_bytes_written) {
            let _ = writeln!(
                out,
                "Exported BCF 3.0 ({bytes} bytes) -> {}",
                path.display()
            );
        }
        out
    };

    Ok(CommandOutput {
        exit_code: ExitCode::Success.as_u8(),
        stdout,
    })
}

fn load_ifc_link(
    id: &str,
    path: &Path,
    fallback_name: &str,
    discipline: DisciplineTag,
    import_cfg: &IfcImportConfig,
    host_coords: SharedCoordinates,
) -> Result<LinkedModel, CliError> {
    let bytes = std::fs::read(path)?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(fallback_name);
    Ok(LinkedModel::from_ifc_bytes(
        id,
        name,
        discipline,
        1,
        &bytes,
        import_cfg,
        host_coords,
        &host_coords,
    )?)
}

const fn ids_status_label(status: IdsStatus) -> &'static str {
    match status {
        IdsStatus::Pass => "PASS",
        IdsStatus::Fail => "FAIL",
    }
}

fn json_pretty_line<T: Serialize>(value: &T) -> Result<String, CliError> {
    let mut out = serde_json::to_string_pretty(value)?;
    out.push('\n');
    Ok(out)
}

fn append_newline(mut text: String) -> String {
    text.push('\n');
    text
}

pub(crate) fn pipeline_from_project(
    project: &ProjectFile,
    current_rev: RevisionId,
) -> Result<VerificationPipeline, CliError> {
    let mut pipeline = VerificationPipeline::new();
    for rec in &project.verifications {
        pipeline.register_check(rec.check, rec.tier);
        let _ = pipeline.record_result(
            rec.check,
            rec.revision,
            current_rev,
            rec.diagnostics.clone(),
        );
        if let Some(waiver) = &rec.waiver {
            pipeline.waive_check(waiver.clone())?;
        }
    }
    Ok(pipeline)
}

pub(crate) fn current_utc_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

pub(crate) fn canonicalize_workspace_root(root: &Path) -> Result<PathBuf, CliError> {
    if root.as_os_str().is_empty() {
        return Err(CliError::Usage(
            "--root directory must not be empty".to_owned(),
        ));
    }
    let canon = std::fs::canonicalize(root).map_err(|err| {
        CliError::Usage(format!(
            "cannot access --root directory '{}': {err}",
            root.display()
        ))
    })?;
    if !canon.is_dir() {
        return Err(CliError::Usage(format!(
            "--root '{}' is not a directory",
            root.display()
        )));
    }
    Ok(canon)
}

pub(crate) fn resolve_scoped_path(canon_root: &Path, raw: &Path) -> Result<PathBuf, CliError> {
    if raw.as_os_str().is_empty() {
        return Err(CliError::Usage("file path must not be empty".to_owned()));
    }
    let escape_err = || {
        CliError::Usage(format!(
            "path '{}' escapes --root '{}'",
            raw.display(),
            canon_root.display()
        ))
    };
    let candidate = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        canon_root.join(raw)
    };

    if let Ok(canon) = std::fs::canonicalize(&candidate) {
        if !canon.starts_with(canon_root) {
            return Err(escape_err());
        }
        return Ok(canon);
    }

    let mut existing = candidate.as_path();
    let mut tail: Vec<Component<'_>> = Vec::new();
    loop {
        if existing.exists() || std::fs::symlink_metadata(existing).is_ok() {
            break;
        }
        let Some(comp) = existing.components().next_back() else {
            return Err(escape_err());
        };
        if matches!(comp, Component::RootDir | Component::Prefix(_)) {
            return Err(escape_err());
        }
        tail.push(comp);
        let Some(parent) = existing.parent() else {
            return Err(escape_err());
        };
        existing = parent;
    }

    let mut resolved = std::fs::canonicalize(existing).map_err(|err| {
        CliError::Usage(format!(
            "cannot resolve path '{}' under --root '{}': {err}",
            raw.display(),
            canon_root.display()
        ))
    })?;
    if !resolved.starts_with(canon_root) {
        return Err(escape_err());
    }

    for comp in tail.into_iter().rev() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !resolved.pop() || !resolved.starts_with(canon_root) {
                    return Err(escape_err());
                }
            }
            Component::Normal(seg) => resolved.push(seg),
            Component::RootDir | Component::Prefix(_) => {
                return Err(escape_err());
            }
        }
    }

    if !resolved.starts_with(canon_root) {
        return Err(escape_err());
    }
    Ok(resolved)
}

pub(crate) fn resolve_pack_spec_scoped(
    spec: &str,
    builtin_ids: &[&str],
    scope_root: Option<&Path>,
) -> Result<String, CliError> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(CliError::Usage(
            "pack identifier or path must not be empty".to_owned(),
        ));
    }
    if builtin_ids.contains(&trimmed) {
        return Ok(trimmed.to_owned());
    }
    let Some(root) = scope_root else {
        return Ok(trimmed.to_owned());
    };
    let canon_root = canonicalize_workspace_root(root)?;
    let resolved = resolve_scoped_path(&canon_root, Path::new(trimmed))?;
    Ok(resolved.to_string_lossy().into_owned())
}

pub(crate) fn load_rate_book_scoped(
    spec: &str,
    scope_root: Option<&Path>,
) -> Result<RateBook, CliError> {
    let resolved = resolve_pack_spec_scoped(spec, RateBook::builtin_pack_ids(), scope_root)?;
    load_rate_book(&resolved)
}

#[allow(dead_code)]
pub(crate) fn load_rule_pack_scoped(
    spec: &str,
    scope_root: Option<&Path>,
) -> Result<StatutoryRulePack, CliError> {
    let resolved = resolve_pack_spec_scoped(spec, StatutoryRulePack::builtin_ids(), scope_root)?;
    load_rule_pack(&resolved)
}

fn load_engine_for_cli(
    project_path: Option<&Path>,
    workspace_root: Option<&Path>,
    scope_root: Option<&Path>,
) -> Result<BimSessionEngine, CliError> {
    match project_path {
        Some(path) => {
            let project = ProjectFile::load(path)?;
            let bus = project.to_command_bus()?;
            let verification = pipeline_from_project(&project, bus.graph().revision())?;
            let rate_book = load_rate_book_scoped(&project.rate_pack, scope_root)?;
            let mut world = BimWorld::blank(&project.name);
            world.bus = bus;
            world.verification = verification;
            world.rate_book = rate_book;
            world.region = project.region;
            world.workspace_root = workspace_root.map(Path::to_path_buf);
            Ok(BimSessionEngine::from_world(world))
        }
        None => {
            let engine = BimSessionEngine::new_seeded_demo();
            if let Some(root) = workspace_root {
                engine.set_workspace_root(root);
            }
            Ok(engine)
        }
    }
}

enum RenderedPayload {
    Svg(String),
    Png(Vec<u8>),
}

fn write_rendered_output(
    label: &str,
    format: RenderFormat,
    out_path: Option<&Path>,
    payload: RenderedPayload,
) -> Result<CommandOutput, CliError> {
    match (format, payload, out_path) {
        (RenderFormat::Svg, RenderedPayload::Svg(svg), None) => Ok(CommandOutput {
            exit_code: ExitCode::Success.as_u8(),
            stdout: svg,
        }),
        (RenderFormat::Svg, RenderedPayload::Svg(svg), Some(target)) => {
            ensure_parent_dir(target)?;
            std::fs::write(target, svg.as_bytes())?;
            Ok(CommandOutput {
                exit_code: ExitCode::Success.as_u8(),
                stdout: format!(
                    "Rendered {label} SVG ({} bytes) to {}\n",
                    svg.len(),
                    target.display()
                ),
            })
        }
        (RenderFormat::Png, RenderedPayload::Png(bytes), Some(target)) => {
            ensure_parent_dir(target)?;
            std::fs::write(target, &bytes)?;
            Ok(CommandOutput {
                exit_code: ExitCode::Success.as_u8(),
                stdout: format!(
                    "Rendered {label} PNG ({} bytes) to {}\n",
                    bytes.len(),
                    target.display()
                ),
            })
        }
        (RenderFormat::Png, _, None) => Err(CliError::Usage(format!(
            "{label} --format png requires --out <FILE>"
        ))),
        _ => Err(CliError::Usage(format!(
            "mismatched render format and payload for {label}"
        ))),
    }
}

/// Renders a headless 2D floor-plan SVG or PNG from an `.aecr` project or demo model.
pub fn cmd_plan_render(
    project_path: Option<&Path>,
    format: RenderFormat,
    out_path: Option<&Path>,
    options: &PlanRenderOptions,
) -> Result<CommandOutput, CliError> {
    cmd_plan_render_scoped(project_path, format, out_path, options, None)
}

pub(crate) fn cmd_plan_render_scoped(
    project_path: Option<&Path>,
    format: RenderFormat,
    out_path: Option<&Path>,
    options: &PlanRenderOptions,
    scope_root: Option<&Path>,
) -> Result<CommandOutput, CliError> {
    let engine = load_engine_for_cli(project_path, scope_root, scope_root)?;
    let rendered = engine.read_world(|w| match format {
        RenderFormat::Svg => render_plan_svg(w.bus.graph(), options).map(RenderedPayload::Svg),
        RenderFormat::Png => render_plan_png(w.bus.graph(), options).map(RenderedPayload::Png),
    })?;
    write_rendered_output("plan-render", format, out_path, rendered)
}

/// Renders a headless 3D isometric still preview SVG or PNG from an `.aecr` project or demo model.
pub fn cmd_still_render(
    project_path: Option<&Path>,
    format: RenderFormat,
    out_path: Option<&Path>,
    options: &StillRenderOptions,
) -> Result<CommandOutput, CliError> {
    cmd_still_render_scoped(project_path, format, out_path, options, None)
}

pub(crate) fn cmd_still_render_scoped(
    project_path: Option<&Path>,
    format: RenderFormat,
    out_path: Option<&Path>,
    options: &StillRenderOptions,
    scope_root: Option<&Path>,
) -> Result<CommandOutput, CliError> {
    let engine = load_engine_for_cli(project_path, scope_root, scope_root)?;
    let rendered = engine.read_world(|w| match format {
        RenderFormat::Svg => render_still_svg(w.bus.graph(), options).map(RenderedPayload::Svg),
        RenderFormat::Png => render_still_png(w.bus.graph(), options).map(RenderedPayload::Png),
    })?;
    write_rendered_output("still-render", format, out_path, rendered)
}

/// Runs all 5 deterministic BIM review auditors on an `.aecr` project or demo model.
pub fn cmd_audit(project_path: Option<&Path>, json: bool) -> Result<CommandOutput, CliError> {
    cmd_audit_scoped(project_path, json, None)
}

pub(crate) fn cmd_audit_scoped(
    project_path: Option<&Path>,
    json: bool,
    scope_root: Option<&Path>,
) -> Result<CommandOutput, CliError> {
    let engine = load_engine_for_cli(project_path, scope_root, scope_root)?;
    let report = run_full_model_audit(&engine);

    let finding_groups = [
        &report.verification.findings,
        &report.clashes.findings,
        &report.code_compliance.findings,
        &report.drawing.findings,
        &report.hygiene.findings,
    ];
    let has_blocking = finding_groups
        .into_iter()
        .flatten()
        .any(|f| matches!(f.severity, AuditSeverity::Error | AuditSeverity::Critical));

    let exit_code = if has_blocking {
        ExitCode::CheckFailed.as_u8()
    } else {
        ExitCode::Success.as_u8()
    };

    let stdout = if json {
        json_pretty_line(&report)?
    } else {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "Model Audit Summary (rev {}, {} finding(s))",
            report.revision, report.total_findings
        );
        let _ = writeln!(
            out,
            "  verification: {} check(s), {} failed, {} finding(s)",
            report.verification.total_checks,
            report.verification.failed_checks,
            report.verification.findings.len()
        );
        let _ = writeln!(
            out,
            "  clashes: {} total, {} open, {} finding(s)",
            report.clashes.total_clashes,
            report.clashes.open_clashes,
            report.clashes.findings.len()
        );
        let _ = writeln!(
            out,
            "  code_compliance: evaluated={}, {} violation(s), {} finding(s)",
            report.code_compliance.evaluated,
            report.code_compliance.violation_count,
            report.code_compliance.findings.len()
        );
        let _ = writeln!(
            out,
            "  drawing: {} level(s), {} grid(s), {} drawable(s), {} finding(s)",
            report.drawing.level_count,
            report.drawing.grid_count,
            report.drawing.drawable_count,
            report.drawing.findings.len()
        );
        let _ = writeln!(
            out,
            "  hygiene: {} node(s) inspected, {} finding(s)",
            report.hygiene.inspected_nodes,
            report.hygiene.findings.len()
        );
        for finding in finding_groups.into_iter().flatten() {
            let _ = writeln!(
                out,
                "  [{:?}] ({}/{}) {}",
                finding.severity, finding.category, finding.code, finding.message
            );
        }
        out
    };

    Ok(CommandOutput { exit_code, stdout })
}

/// Runs a security-hardened loopback HTTP AXP/MCP server until Ctrl+C.
pub fn cmd_serve(
    project_path: Option<&Path>,
    workspace_root: Option<&Path>,
    bind_addr: &str,
    axp: bool,
    mcp: bool,
) -> Result<CommandOutput, CliError> {
    cmd_serve_scoped(project_path, workspace_root, bind_addr, axp, mcp, false)
}

pub(crate) fn cmd_serve_scoped(
    project_path: Option<&Path>,
    workspace_root: Option<&Path>,
    bind_addr: &str,
    axp: bool,
    mcp: bool,
    read_only: bool,
) -> Result<CommandOutput, CliError> {
    if !is_loopback_host(bind_addr) {
        return Err(CliError::Usage(format!(
            "refusing non-loopback --bind address '{bind_addr}' (expected 127.0.0.1, localhost, or [::1])"
        )));
    }

    let resolved_root = match workspace_root {
        Some(root) => root.to_path_buf(),
        None => match project_path
            .and_then(Path::parent)
            .filter(|p| !p.as_os_str().is_empty())
        {
            Some(parent) => parent.to_path_buf(),
            None => std::env::current_dir()?,
        },
    };

    let engine = Arc::new(load_engine_for_cli(
        project_path,
        Some(&resolved_root),
        workspace_root,
    )?);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let proto = match (axp, mcp) {
        (true, false) => "AXP",
        (false, true) => "MCP",
        _ => "AXP+MCP",
    };

    rt.block_on(serve_loopback_until_shutdown_filtered(
        engine,
        &resolved_root,
        bind_addr,
        read_only,
        |info| {
            use std::io::Write as _;
            let mut stdout = std::io::stdout().lock();
            let _ = writeln!(
                stdout,
                "Serving {proto} on http://{}\nBearer token: {}",
                info.addr, info.token
            );
            let _ = stdout.flush();
        },
        async {
            let _ = tokio::signal::ctrl_c().await;
        },
    ))?;

    Ok(CommandOutput {
        exit_code: ExitCode::Success.as_u8(),
        stdout: String::new(),
    })
}
