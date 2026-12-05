//! Pure-Rust headless file I/O for `.aecr` project stores, IFC4/4.3 STEP, 2D vector sheets, and
//! 5D BOQ CSV export.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use aecr::analytical::{export_pig_to_epanet_inp, export_saf_json};
use aecr::coordination::export_clashes_to_bcf3_zip;
use aecr::ifc::{
    IfcExportConfig, IfcImportConfig, IfcImportReport, export_pig_to_ifc, import_ifc_into_bus,
};
use aecr_cost::rebar::{
    BarBendingSchedule, bbs_to_csv, compile_bbs, generate_beam_cage, generate_column_cage,
};
use aecr_draw::dossier::{
    BeamDiagramSeries, CheckAuditRow, DossierHeader, EngineeringDossier, export_dossier_pdf_a2b,
};
use aecr_draw::{
    DimensionChain, DimensionTick, DrawingLayer, DrawingScale, DrawingSheet, EvaluatedSheet,
    HatchPattern, PaperOrientation, PaperSize, SheetFormat, SheetViewport, TitleBlockSpec,
};
use aecr_pig::store::{InFlightDraft, PigStore, StartupRecoveryReport};
use aecr_pig::{ActorId, NodePayload, VerificationState};
use cadr::brep::BrepModel;
use cadr::hlr::{HlrConfig, SectionPlane, SectionVolume, ViewProjection};
use electr::core::{Branch, BranchId, BranchKind, Bus, BusId, BusKind, Load, LoadId, PowerNetwork};
use mepr::duct::{
    DuctSectionId, DuctSizingMethod, DuctTreeConfig, DuctTreeSection, size_duct_tree,
};

use crate::error::AppError;
use crate::state::AppState;

/// Supported 2D vector drawing sheet export formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SheetExportFormat {
    /// Deterministic Scalable Vector Graphics (SVG).
    Svg,
    /// Pure-Rust ISO 19005-2 PDF/A-2b archival vector document.
    PdfA2b,
    /// Pure-ASCII AutoCAD DXF Release 2000 (`AC1015`).
    DxfR2000,
}

impl SheetExportFormat {
    const fn to_draw_format(self) -> SheetFormat {
        match self {
            Self::Svg => SheetFormat::Svg,
            Self::PdfA2b => SheetFormat::PdfA2b,
            Self::DxfR2000 => SheetFormat::DxfR2000,
        }
    }
}

/// Persists the complete [`AppState`] graph and [`aecr_pig::CommandBus`] history into an ACID
/// `redb` + `rkyv` `.aecr` project store at `path`, clearing any prior in-flight draft WAL.
pub fn save_project_store(state: &AppState, path: &Path) -> Result<(), AppError> {
    let store = PigStore::open(path)?;
    store.save_full(&state.bus)?;
    store.clear_in_flight_draft()?;
    Ok(())
}

/// Writes an in-flight autosave draft payload to the `DRAFT_WAL` table of the `.aecr` project
/// store at `path` without modifying acknowledged commit history.
pub fn autosave_project_draft(
    state: &AppState,
    path: &Path,
    payload_json: &str,
) -> Result<InFlightDraft, AppError> {
    let store = PigStore::open(path)?;
    let graph = state.bus.graph();
    let saved_at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    let draft = InFlightDraft {
        base_revision: graph.revision().get(),
        base_root_hash: graph.root_hash().0,
        saved_at_ms,
        payload_json: payload_json.to_owned(),
    };
    store.write_in_flight_draft(&draft)?;
    Ok(draft)
}

/// Opens an `.aecr` project store at `path`, executes schema migration and crash recovery,
/// verifies Merkle integrity, and returns both the restored [`AppState`] and
/// [`StartupRecoveryReport`].
pub fn recover_project_store(path: &Path) -> Result<(AppState, StartupRecoveryReport), AppError> {
    if !path.exists() {
        return Err(AppError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("project store not found: {}", path.display()),
        )));
    }
    let store = PigStore::open(path)?;
    let report = store.recover_on_startup()?;
    let mut notes = Vec::new();
    if report.migration.migrated {
        notes.push(format!(
            "migrated v{}->v{}",
            report.migration.from_version, report.migration.to_version
        ));
    }
    if report.in_flight_draft.is_some() {
        let status = if report.draft_matches_head {
            "in-flight draft ready"
        } else {
            "stale in-flight draft"
        };
        notes.push(status.to_owned());
    }
    let status_message = if notes.is_empty() {
        format!("Opened {}", path.display())
    } else {
        format!("Opened {} ({})", path.display(), notes.join(", "))
    };
    let mut state = AppState::from_bus(report.bus.clone(), status_message.clone())?;
    state.status_message = status_message;
    Ok((state, report))
}

/// Opens an `.aecr` project store at `path`, verifies Merkle integrity, restores the full
/// [`aecr_pig::PigGraph`] and [`aecr_pig::CommandBus`] history, and rebuilds CPU BVH and BOQ.
pub fn open_project_store(path: &Path) -> Result<AppState, AppError> {
    let (state, _report) = recover_project_store(path)?;
    Ok(state)
}

/// Exports the active [`AppState`] graph snapshot as IFC4.3 ADD2 STEP Part 21 to `path`,
/// returning the number of bytes written.
pub fn export_ifc_file(state: &AppState, path: &Path) -> Result<usize, AppError> {
    let snapshot = state.bus.snapshot();
    let step = export_pig_to_ifc(&snapshot, &IfcExportConfig::default())?;
    std::fs::write(path, step.as_bytes())?;
    Ok(step.len())
}

/// Imports an IFC4 / IFC4.3 ADD2 STEP Part 21 file from `path` into `state.bus` as a single atomic
/// undoable transaction, rebuilding scene BVH, BOQ, and verification checks.
pub fn import_ifc_file(state: &mut AppState, path: &Path) -> Result<IfcImportReport, AppError> {
    let bytes = std::fs::read(path)?;
    let ts = state.alloc_timestamp();
    let (record, report) = import_ifc_into_bus(
        &bytes,
        &mut state.bus,
        ActorId::new("ifc-import"),
        ts,
        &IfcImportConfig::default(),
    )?;
    let msg = format!(
        "Imported IFC '{}' ({} node(s), rev {})",
        path.display(),
        record.affected_nodes.len(),
        record.revision.get()
    );
    state.finish_external_mutation(&record.affected_nodes, msg)?;
    Ok(report)
}

/// Builds a configured 2D architectural plan [`DrawingSheet`] (ISO A3 Landscape, `1:100`, title
/// block, main horizontal cut viewport, and structural span dimension chains) from `state`.
pub fn compile_plan_sheet(state: &AppState) -> Result<DrawingSheet, AppError> {
    let graph = state.bus.graph();
    let cut_z = if state.world_bounds.is_empty() {
        1.2
    } else {
        (state.world_bounds.min[2] + 1.2)
            .min(0.5 * (state.world_bounds.min[2] + state.world_bounds.max[2]))
    };
    let rev_label = format!("R{}", graph.revision().get());
    let mut sheet = DrawingSheet::new(
        PaperSize::IsoA3,
        PaperOrientation::Landscape,
        DrawingScale::scale_1_100(),
        TitleBlockSpec {
            project_title: "AECR STUDIO PAVILION".to_owned(),
            drawing_title: "GROUND FLOOR PLAN".to_owned(),
            drawing_no: "A-101".to_owned(),
            revision: rev_label,
            authority: "AECR".to_owned(),
            designer_name: "AECR STUDIO".to_owned(),
            designer_reg_no: "ISO-19650".to_owned(),
            date_iso: "2026-12-05".to_owned(),
            client_name: "OFFICE BLOCK".to_owned(),
            sheet_index: "1 OF 1".to_owned(),
        },
    );

    let view = ViewProjection::plan([0.0, 0.0, 0.0], 25.0).map_err(aecr_draw::DrawError::from)?;
    let section_plane = SectionPlane::horizontal(cut_z).map_err(aecr_draw::DrawError::from)?;
    sheet.add_viewport(SheetViewport {
        id: "plan-main".to_owned(),
        title: format!("FLOOR PLAN CUT AT {cut_z:+.2}M"),
        view,
        section: Some(SectionVolume::half_space(section_plane)),
        hlr_config: HlrConfig::default(),
        scale: DrawingScale::scale_1_100(),
        sheet_origin_mm: [120.0, 120.0],
        default_hatch: HatchPattern::Diagonal45 { spacing_mm: 2.5 },
        hatch_by_solid: BTreeMap::new(),
        layer_by_solid: BTreeMap::new(),
        walls: Vec::new(),
    });

    if !state.world_bounds.is_empty() {
        let min_x = state.world_bounds.min[0].max(0.0);
        let max_x = state.world_bounds.max[0].min(12.0).max(min_x + 1.0);
        let min_y = state.world_bounds.min[1].max(0.0);
        let max_y = state.world_bounds.max[1].min(8.0).max(min_y + 1.0);

        let x_ticks = if (max_x - min_x) >= 11.5 {
            vec![
                DimensionTick {
                    label: None,
                    world_point: [0.0, 0.0, 0.0],
                    anchor: None,
                },
                DimensionTick {
                    label: None,
                    world_point: [4.0, 0.0, 0.0],
                    anchor: None,
                },
                DimensionTick {
                    label: None,
                    world_point: [8.0, 0.0, 0.0],
                    anchor: None,
                },
                DimensionTick {
                    label: None,
                    world_point: [12.0, 0.0, 0.0],
                    anchor: None,
                },
            ]
        } else {
            vec![
                DimensionTick {
                    label: None,
                    world_point: [min_x, min_y, 0.0],
                    anchor: None,
                },
                DimensionTick {
                    label: None,
                    world_point: [max_x, min_y, 0.0],
                    anchor: None,
                },
            ]
        };
        sheet.add_dimension(
            "plan-main",
            DimensionChain {
                id: "dim-south".to_owned(),
                ticks: x_ticks,
                offset_mm: -16.0,
                layer: DrawingLayer::Dim,
            },
        );

        let y_ticks = if (max_y - min_y) >= 7.5 {
            vec![
                DimensionTick {
                    label: None,
                    world_point: [0.0, 0.0, 0.0],
                    anchor: None,
                },
                DimensionTick {
                    label: None,
                    world_point: [0.0, 4.0, 0.0],
                    anchor: None,
                },
                DimensionTick {
                    label: None,
                    world_point: [0.0, 8.0, 0.0],
                    anchor: None,
                },
            ]
        } else {
            vec![
                DimensionTick {
                    label: None,
                    world_point: [min_x, min_y, 0.0],
                    anchor: None,
                },
                DimensionTick {
                    label: None,
                    world_point: [min_x, max_y, 0.0],
                    anchor: None,
                },
            ]
        };
        sheet.add_dimension(
            "plan-main",
            DimensionChain {
                id: "dim-west".to_owned(),
                ticks: y_ticks,
                offset_mm: 16.0,
                layer: DrawingLayer::Dim,
            },
        );
    }

    Ok(sheet)
}

fn rebuild_plan_sheet(
    sheet: &mut DrawingSheet,
    state: &AppState,
) -> Result<EvaluatedSheet, AppError> {
    let graph = state.bus.graph();
    let mut brep = BrepModel::new();
    let mut solids = Vec::new();
    for node in graph.nodes().values() {
        match &node.payload {
            NodePayload::BoxSolid { origin, size } => {
                if let Ok(sid) = brep.make_box(*origin, *size) {
                    solids.push(sid);
                }
            }
            NodePayload::CylinderSolid {
                origin,
                axis,
                radius,
                height,
            } => {
                if let Ok(sid) = brep.make_cylinder(*origin, *axis, *radius, *height) {
                    solids.push(sid);
                }
            }
            _ => {}
        }
    }

    let evaluated = sheet.rebuild(&brep, &solids, Some(graph))?;
    Ok(evaluated)
}

/// Evaluates the 2D plan [`DrawingSheet`] for `state` against live B-Rep solids and `PigGraph`
/// datums, returning vector primitives in sheet millimeters.
pub fn evaluate_plan_sheet(state: &AppState) -> Result<EvaluatedSheet, AppError> {
    let mut sheet = compile_plan_sheet(state)?;
    rebuild_plan_sheet(&mut sheet, state)
}

/// Compiles a 2D plan drawing sheet from `state.bus.graph()` via `aecr-draw` into raw bytes in
/// the requested [`SheetExportFormat`].
pub fn compile_plan_sheet_bytes(
    state: &AppState,
    format: SheetExportFormat,
) -> Result<Vec<u8>, AppError> {
    let mut sheet = compile_plan_sheet(state)?;
    let evaluated = rebuild_plan_sheet(&mut sheet, state)?;
    let bytes = sheet.export(&evaluated, format.to_draw_format())?;
    Ok(bytes)
}

/// Compiles a 2D plan drawing sheet from `state.bus.graph()` via `aecr-draw` and writes the
/// requested vector [`SheetExportFormat`] to `path`, returning the number of bytes written.
pub fn export_sheet_file(
    state: &AppState,
    path: &Path,
    format: SheetExportFormat,
) -> Result<usize, AppError> {
    let bytes = compile_plan_sheet_bytes(state, format)?;
    std::fs::write(path, &bytes)?;
    Ok(bytes.len())
}

/// Runs `export_fn` to a deterministic temp file `<temp_dir>/<stem>.<ext>` and writes the
/// resulting export or error message into `state.status_message`.
pub(crate) fn export_to_temp_status(
    state: &mut AppState,
    stem: &str,
    ext: &str,
    ok_label: &str,
    err_label: &str,
    export_fn: impl FnOnce(&AppState, &Path) -> Result<usize, AppError>,
) {
    let path = std::env::temp_dir().join(format!("{stem}.{ext}"));
    state.status_message = match export_fn(state, &path) {
        Ok(bytes) => format!("Exported {ok_label} ({bytes} B) -> {}", path.display()),
        Err(err) => format!("{err_label} export error: {err}"),
    };
}

/// Exports the compiled 5D Bill of Quantities as RFC 4180 CSV to `path`, returning bytes written.
pub fn export_boq_csv(state: &AppState, path: &Path) -> Result<usize, AppError> {
    let boq = state
        .boq
        .as_ref()
        .ok_or_else(|| AppError::InvalidInput("no compiled BOQ available to export".to_owned()))?;
    let csv = aecr_cost::to_csv(boq)?;
    std::fs::write(path, csv.as_bytes())?;
    Ok(csv.len())
}

/// Exports the compiled 5D Bill of Quantities as a multi-sheet OOXML `.xlsx` workbook to `path`,
/// returning the number of bytes written.
pub fn export_boq_xlsx(state: &AppState, path: &Path) -> Result<usize, AppError> {
    let boq = state
        .boq
        .as_ref()
        .ok_or_else(|| AppError::InvalidInput("no compiled BOQ available to export".to_owned()))?;
    let bytes = aecr_cost::to_xlsx_bytes(boq, "AECR Studio Pavilion")?;
    std::fs::write(path, &bytes)?;
    Ok(bytes.len())
}

/// Builds a structured [`EngineeringDossier`] from the active workbench verification registry,
/// structural beam diagram (`BM-01`), ISO 19650 container metadata, and 5D BOQ total.
#[must_use]
pub fn build_engineering_dossier(state: &AppState) -> EngineeringDossier {
    let rev = state.bus.graph().revision().get();
    let header = DossierHeader {
        project_name: "AECR Studio Pavilion".to_owned(),
        container_id: state.cde.container_id().to_string(),
        revision: format!("R{rev}"),
        date_iso: "2026-12-05".to_owned(),
        engineer: state.cde.actor.as_str().to_owned(),
        authority_ref: "EN 1992-1-1 / ISO 19650".to_owned(),
    };

    let checks = state
        .verification
        .records()
        .values()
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
                for (idx, d) in rec.diagnostics.iter().enumerate() {
                    if idx > 0 {
                        out.push_str("; ");
                    }
                    let _ = write!(out, "[{}] {}", d.code, d.message);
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

    let bm01 = BeamDiagramSeries::simply_supported_udl(
        "BM-01 Primary Roof Beam (w = 18.0 kN/m)",
        6.0,
        18.0,
        0.72,
        25,
    );

    let boq_total_label = state
        .boq
        .as_ref()
        .map(|doc| format!("{} {}", doc.currency.0, doc.total_formatted()));

    EngineeringDossier {
        header,
        checks,
        diagrams: vec![bm01],
        boq_total_label,
    }
}

/// Exports the active engineering calculation dossier as ISO 19005-2 PDF/A-2b to `path`,
/// returning the number of bytes written.
pub fn export_dossier_pdf(state: &AppState, path: &Path) -> Result<usize, AppError> {
    let dossier = build_engineering_dossier(state);
    let bytes = export_dossier_pdf_a2b(&dossier)?;
    std::fs::write(path, &bytes)?;
    Ok(bytes.len())
}

/// Compiles a BS 8666:2020 Bar Bending Schedule for the pavilion's 3 structural columns (`C1..C3`)
/// and 3 primary roof beams (`BM-01..BM-03`) derived from live `PigGraph` solid dimensions.
pub fn compile_pavilion_bbs(state: &AppState) -> Result<BarBendingSchedule, AppError> {
    let mut entries = Vec::new();
    let mut col_idx = 0_u32;
    let mut beam_idx = 0_u32;

    for node in state.bus.graph().nodes().values() {
        let lower = node.name.to_ascii_lowercase();
        match &node.payload {
            NodePayload::CylinderSolid { radius, height, .. } if lower.contains("col") => {
                col_idx += 1;
                let member_ref = format!("C{col_idx}");
                let dia_mm = (2.0 * radius.abs() * 1000.0).max(200.0);
                let height_mm = (height.abs() * 1000.0).max(500.0);
                entries.extend(generate_column_cage(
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
            NodePayload::BoxSolid { size, .. } if lower.contains("beam") => {
                beam_idx += 1;
                let member_ref = format!("BM-{beam_idx:02}");
                let span_mm = (size[0].abs().max(size[1].abs()) * 1000.0).max(1000.0);
                let width_mm = (size[0].abs().min(size[1].abs()) * 1000.0).max(200.0);
                let depth_mm = (size[2].abs() * 1000.0).max(250.0);
                entries.extend(generate_beam_cage(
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

    if entries.is_empty() {
        for idx in 1..=3_u32 {
            entries.extend(generate_column_cage(
                &format!("C{idx}"),
                480.0,
                480.0,
                3200.0,
                40.0,
                20,
                6,
                10,
                150.0,
            )?);
        }
        for (idx, span_mm) in [(1_u32, 7800.0), (2, 7400.0), (3, 7250.0)] {
            entries.extend(generate_beam_cage(
                &format!("BM-{idx:02}"),
                300.0,
                320.0,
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
    }

    Ok(compile_bbs("AECR Studio Pavilion", &entries)?)
}

/// Exports the pavilion BS 8666:2020 Bar Bending Schedule as RFC 4180 CSV to `path`,
/// returning the number of bytes written.
pub fn export_bbs_csv(state: &AppState, path: &Path) -> Result<usize, AppError> {
    let bbs = compile_pavilion_bbs(state)?;
    let csv = bbs_to_csv(&bbs);
    std::fs::write(path, csv.as_bytes())?;
    Ok(csv.len())
}

/// Exports structural analytical elements in `state` as SAF 2.x JSON to `path`,
/// returning the number of bytes written.
pub fn export_saf_file(state: &AppState, path: &Path) -> Result<usize, AppError> {
    let snapshot = state.bus.snapshot();
    let json = export_saf_json(&snapshot, "AECR Studio Pavilion")?;
    std::fs::write(path, json.as_bytes())?;
    Ok(json.len())
}

/// Exports pressurized pipe network elements in `state` as an EPANET 2.2 `.inp` file to `path`,
/// returning the number of bytes written.
pub fn export_epanet_file(state: &AppState, path: &Path) -> Result<usize, AppError> {
    let snapshot = state.bus.snapshot();
    let inp = export_pig_to_epanet_inp(&snapshot, "AECR Studio Pavilion")?;
    std::fs::write(path, inp.as_bytes())?;
    Ok(inp.len())
}

/// Exports all clashes tracked in `state.clash_session` as a buildingSMART BCF 3.0 `.bcfzip`
/// archive to `path`, returning the number of bytes written.
pub fn export_bcf3_file(state: &AppState, path: &Path) -> Result<usize, AppError> {
    let bytes = export_clashes_to_bcf3_zip(
        state.clash_session.clashes(),
        "AECR Studio Pavilion",
        state.cde.actor.as_str(),
        "2026-12-05T00:00:00Z",
    )?;
    std::fs::write(path, &bytes)?;
    Ok(bytes.len())
}

/// Summary readout from `mepr::duct::size_duct_tree` for the pavilion's 3-branch supply duct tree.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PavilionDuctSummary {
    /// Total AHU supply airflow in `m^3/s`.
    pub total_airflow_m3_s: f64,
    /// Critical-path total static pressure required at the AHU in pascals (`Pa`).
    pub critical_path_static_pressure_pa: f64,
    /// Estimated fan input power in watts (`W`).
    pub fan_power_w: f64,
    /// Number of sized duct sections (root trunk + diffuser branches).
    pub section_count: usize,
    /// `true` when every duct section satisfies its velocity compliance limit.
    pub all_velocity_compliant: bool,
}

/// Builds the pavilion's 11 kV / 0.4 kV distribution [`PowerNetwork`] (Utility Grid -> 11 kV HV
/// Bus -> 500 kVA Dyn11 Transformer -> 0.4 kV MSB -> DB-Lighting & DB-ACMV) and exports a crisp
/// IEC 60617 Single-Line Diagram SVG via [`electr::export_sld_svg`] to `path`.
pub fn export_sld_svg_file(state: &AppState, path: &Path) -> Result<usize, AppError> {
    let rev = state.bus.graph().revision().get();
    let mut net = PowerNetwork::new(format!("AECR Studio Pavilion R{rev}"), 1.0, 50.0);

    net.add_bus(Bus::new(BusId(1), "11 kV HV Bus", BusKind::Slack, 11.0))?;
    net.add_bus(Bus::new(BusId(2), "0.4 kV MSB", BusKind::Pq, 0.4))?;
    net.add_bus(Bus::new(BusId(3), "DB-Lighting", BusKind::Pq, 0.4))?;
    net.add_bus(Bus::new(BusId(4), "DB-ACMV", BusKind::Pq, 0.4))?;

    net.add_branch(Branch {
        id: BranchId(1),
        from: BusId(1),
        to: BusId(2),
        kind: BranchKind::Transformer {
            r_pu: 0.012,
            x_pu: 0.045,
            r0_pu: 0.012,
            x0_pu: 0.045,
            tap_ratio: 1.0,
            phase_shift_rad: 0.0,
            rating_mva: 0.5,
            vector_group: "Dyn11".to_owned(),
        },
        in_service: true,
    })?;
    net.add_branch(Branch {
        id: BranchId(2),
        from: BusId(2),
        to: BusId(3),
        kind: BranchKind::Line {
            r_pu: 0.018,
            x_pu: 0.012,
            b_charging_pu: 0.0,
            r0_pu: 0.054,
            x0_pu: 0.036,
            rating_mva: 0.15,
        },
        in_service: true,
    })?;
    net.add_branch(Branch {
        id: BranchId(3),
        from: BusId(2),
        to: BusId(4),
        kind: BranchKind::Line {
            r_pu: 0.015,
            x_pu: 0.010,
            b_charging_pu: 0.0,
            r0_pu: 0.045,
            x0_pu: 0.030,
            rating_mva: 0.25,
        },
        in_service: true,
    })?;

    net.add_load(Load {
        id: LoadId(1),
        bus: BusId(3),
        p_mw: 0.085,
        q_mvar: 0.025,
        diversity_factor: 0.9,
    })?;
    net.add_load(Load {
        id: LoadId(2),
        bus: BusId(4),
        p_mw: 0.180,
        q_mvar: 0.085,
        diversity_factor: 0.85,
    })?;

    let svg = electr::export_sld_svg(&net, "AECR Studio Pavilion — Main SLD")?;
    std::fs::write(path, svg.as_bytes())?;
    Ok(svg.len())
}

/// Runs [`mepr::duct::size_duct_tree`] on the pavilion's 3-branch supply duct tree (AHU Main
/// trunk feeding North, South, and Atrium diffusers) and returns the sizing summary.
pub fn pavilion_duct_summary() -> Result<PavilionDuctSummary, AppError> {
    let ahu_main = DuctSectionId::new(1);
    let sections = [
        DuctTreeSection {
            id: ahu_main,
            parent: None,
            terminal_airflow_m3_s: 0.0,
            length_m: 10.0,
            fitting_loss_coeffs: vec![0.35],
            terminal_pressure_drop_pa: 0.0,
            aspect_ratio: Some(1.5),
            max_velocity_m_s: Some(7.5),
        },
        DuctTreeSection {
            id: DuctSectionId::new(2),
            parent: Some(ahu_main),
            terminal_airflow_m3_s: 0.45,
            length_m: 12.0,
            fitting_loss_coeffs: vec![0.45, 0.25],
            terminal_pressure_drop_pa: 25.0,
            aspect_ratio: Some(1.5),
            max_velocity_m_s: Some(5.0),
        },
        DuctTreeSection {
            id: DuctSectionId::new(3),
            parent: Some(ahu_main),
            terminal_airflow_m3_s: 0.40,
            length_m: 10.0,
            fitting_loss_coeffs: vec![0.45, 0.25],
            terminal_pressure_drop_pa: 25.0,
            aspect_ratio: Some(1.5),
            max_velocity_m_s: Some(5.0),
        },
        DuctTreeSection {
            id: DuctSectionId::new(4),
            parent: Some(ahu_main),
            terminal_airflow_m3_s: 0.65,
            length_m: 14.0,
            fitting_loss_coeffs: vec![0.50, 0.30],
            terminal_pressure_drop_pa: 30.0,
            aspect_ratio: Some(1.5),
            max_velocity_m_s: Some(5.5),
        },
    ];

    let config = DuctTreeConfig {
        method: DuctSizingMethod::EqualFriction {
            target_friction_rate_pa_per_m: 0.9,
        },
        default_max_velocity_m_s: Some(7.5),
        size_increment_m: Some(0.025),
        fan_total_efficiency: 0.65,
        ahu_internal_loss_pa: 180.0,
        ..DuctTreeConfig::default()
    };

    let sol = size_duct_tree(&sections, &config)?;
    Ok(PavilionDuctSummary {
        total_airflow_m3_s: sol.total_airflow_m3_s,
        critical_path_static_pressure_pa: sol.critical_path_static_pressure_pa,
        fan_power_w: sol.fan_power_w,
        section_count: sol.sections.len(),
        all_velocity_compliant: sol.all_velocity_compliant,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{
        SheetExportFormat, autosave_project_draft, compile_pavilion_bbs, export_bbs_csv,
        export_bcf3_file, export_boq_csv, export_boq_xlsx, export_dossier_pdf, export_epanet_file,
        export_ifc_file, export_saf_file, export_sheet_file, export_sld_svg_file, import_ifc_file,
        open_project_store, pavilion_duct_summary, recover_project_store, save_project_store,
    };
    use crate::error::AppError;
    use crate::state::AppState;

    static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(1);

    fn temp_file(stem: &str, ext: &str) -> PathBuf {
        let id = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        std::env::temp_dir().join(format!("aecr_app_io_{pid}_{id}_{stem}.{ext}"))
    }

    #[test]
    fn save_and_open_project_store_preserves_graph_hash_history_and_boq() -> Result<(), AppError> {
        let mut state = AppState::with_demo_scene()?;
        let _ = state.create_wall("Store Wall", [1.0, 2.0], [5.0, 2.0], 3.0, 0.2)?;
        let expected_hash = state.bus.graph().root_hash();
        let expected_nodes = state.bus.graph().nodes().len();
        let expected_history = state.bus.history().len();

        let path = temp_file("project", "aecr");
        let _ = std::fs::remove_file(&path);
        save_project_store(&state, &path)?;

        let reopened = open_project_store(&path)?;
        let _ = std::fs::remove_file(&path);

        assert_eq!(reopened.bus.graph().root_hash(), expected_hash);
        assert_eq!(reopened.bus.graph().nodes().len(), expected_nodes);
        assert_eq!(reopened.bus.history().len(), expected_history);
        assert!(reopened.boq.is_some());
        assert!(reopened.bvh.triangle_count() > 0);
        Ok(())
    }

    #[test]
    fn ifc_export_and_import_roundtrip_is_single_step_undoable() -> Result<(), AppError> {
        let state = AppState::with_demo_scene()?;
        let ifc_path = temp_file("roundtrip", "ifc");
        let written = export_ifc_file(&state, &ifc_path)?;
        assert!(written > 0);

        let mut target = AppState::from_bus(aecr_pig::CommandBus::new(), "empty")?;
        let empty_hash = target.bus.graph().root_hash();

        let report = import_ifc_file(&mut target, &ifc_path)?;
        let _ = std::fs::remove_file(&ifc_path);

        assert!(report.storeys + report.generic_solids + report.walls + report.slabs > 0);
        assert!(!target.bus.graph().nodes().is_empty());

        // Single-step atomic undo restores the empty graph bit-for-bit.
        target.undo()?;
        assert_eq!(target.bus.graph().root_hash(), empty_hash);
        Ok(())
    }

    #[test]
    fn sheet_exports_svg_pdf_dxf_and_boq_csv_to_temp_files() -> Result<(), AppError> {
        let mut state = AppState::with_demo_scene()?;
        let _ = state.create_wall("Plan Wall", [1.0, 1.0], [6.0, 1.0], 3.0, 0.2)?;

        let svg_path = temp_file("plan", "svg");
        let pdf_path = temp_file("plan", "pdf");
        let dxf_path = temp_file("plan", "dxf");
        let csv_path = temp_file("boq", "csv");
        let xlsx_path = temp_file("boq", "xlsx");
        let dossier_path = temp_file("dossier", "pdf");

        let svg_bytes = export_sheet_file(&state, &svg_path, SheetExportFormat::Svg)?;
        let pdf_bytes = export_sheet_file(&state, &pdf_path, SheetExportFormat::PdfA2b)?;
        let dxf_bytes = export_sheet_file(&state, &dxf_path, SheetExportFormat::DxfR2000)?;
        let csv_bytes = export_boq_csv(&state, &csv_path)?;
        let xlsx_bytes = export_boq_xlsx(&state, &xlsx_path)?;
        let dossier_bytes = export_dossier_pdf(&state, &dossier_path)?;

        assert!(svg_bytes > 0);
        assert!(pdf_bytes > 0);
        assert!(dxf_bytes > 0);
        assert!(csv_bytes > 0);
        assert!(xlsx_bytes > 0);
        assert!(dossier_bytes > 0);

        let svg_text = std::fs::read_to_string(&svg_path)?;
        assert!(svg_text.contains("<svg"));
        let pdf_raw = std::fs::read(&pdf_path)?;
        assert!(pdf_raw.starts_with(b"%PDF-"));
        let dxf_text = std::fs::read_to_string(&dxf_path)?;
        assert!(dxf_text.contains("SECTION"));
        let csv_text = std::fs::read_to_string(&csv_path)?;
        assert!(csv_text.starts_with("item_no,standard,"));
        let xlsx_raw = std::fs::read(&xlsx_path)?;
        assert!(xlsx_raw.starts_with(b"PK\x03\x04"));
        let dossier_raw = std::fs::read(&dossier_path)?;
        assert!(dossier_raw.starts_with(b"%PDF-1.7"));

        let _ = std::fs::remove_file(&svg_path);
        let _ = std::fs::remove_file(&pdf_path);
        let _ = std::fs::remove_file(&dxf_path);
        let _ = std::fs::remove_file(&csv_path);
        let _ = std::fs::remove_file(&xlsx_path);
        let _ = std::fs::remove_file(&dossier_path);
        Ok(())
    }

    #[test]
    fn pavilion_bbs_saf_and_epanet_exports_succeed() -> Result<(), AppError> {
        let state = AppState::with_demo_scene()?;
        let bbs = compile_pavilion_bbs(&state)?;
        // 3 columns x 2 bar marks + 3 beams x 3 bar marks = 15 schedule lines.
        assert_eq!(bbs.lines.len(), 15);
        assert!(bbs.total_mass_kg > 0.0);
        assert!(bbs.total_tonnes > 0.0);

        let bbs_path = temp_file("pavilion_bbs", "csv");
        let saf_path = temp_file("pavilion_struct", "saf.json");
        let epanet_path = temp_file("pavilion_mep", "inp");

        let bbs_bytes = export_bbs_csv(&state, &bbs_path)?;
        let saf_bytes = export_saf_file(&state, &saf_path)?;
        let epanet_bytes = export_epanet_file(&state, &epanet_path)?;

        assert!(bbs_bytes > 0);
        assert!(saf_bytes > 0);
        assert!(epanet_bytes > 0);

        let bbs_text = std::fs::read_to_string(&bbs_path)?;
        assert!(bbs_text.starts_with("member_ref,bar_mark,type_size,"));
        assert!(bbs_text.contains("C1,01,"));
        assert!(bbs_text.contains("C3,02,"));
        assert!(bbs_text.contains("BM-01,01,"));
        assert!(bbs_text.contains("BM-03,03,"));

        let saf_text = std::fs::read_to_string(&saf_path)?;
        assert!(saf_text.contains("\"AECR Studio Pavilion\""));

        let epanet_text = std::fs::read_to_string(&epanet_path)?;
        assert!(epanet_text.contains("[TITLE]"));

        let _ = std::fs::remove_file(&bbs_path);
        let _ = std::fs::remove_file(&saf_path);
        let _ = std::fs::remove_file(&epanet_path);
        Ok(())
    }

    #[test]
    fn pavilion_sld_svg_export_and_duct_summary_succeed() -> Result<(), AppError> {
        let state = AppState::with_demo_scene()?;
        let sld_path = temp_file("pavilion_sld", "svg");

        let sld_bytes = export_sld_svg_file(&state, &sld_path)?;
        assert!(sld_bytes > 0);
        let svg_text = std::fs::read_to_string(&sld_path)?;
        let _ = std::fs::remove_file(&sld_path);

        assert!(svg_text.starts_with("<svg"));
        assert!(svg_text.contains("AECR Studio Pavilion"));
        assert!(svg_text.contains("11 kV HV Bus"));
        assert!(svg_text.contains("0.4 kV MSB"));
        assert!(svg_text.contains("DB-Lighting"));
        assert!(svg_text.contains("DB-ACMV"));
        assert!(svg_text.contains("Dyn11"));
        assert!(svg_text.contains("IEC 60617 SLD"));

        let duct = pavilion_duct_summary()?;
        assert_eq!(duct.section_count, 4);
        assert!((duct.total_airflow_m3_s - 1.50).abs() < 1.0e-6);
        assert!(duct.critical_path_static_pressure_pa > 180.0);
        assert!(duct.fan_power_w > 0.0);
        assert!(duct.all_velocity_compliant);
        Ok(())
    }

    #[test]
    fn export_bcf3_file_writes_valid_bcf3_archive() -> Result<(), AppError> {
        let state = AppState::with_demo_scene()?;
        let bcf_path = temp_file("pavilion_clashes", "bcfzip");

        let written = export_bcf3_file(&state, &bcf_path)?;
        assert!(written > 0);
        let bytes = std::fs::read(&bcf_path)?;
        let _ = std::fs::remove_file(&bcf_path);

        assert!(bytes.starts_with(b"PK\x03\x04"));
        let topics = aecr::coordination::import_bcf3_zip(&bytes)?;
        assert_eq!(topics.len(), state.clash_session.clashes().len());
        assert_eq!(topics.len(), 3);
        Ok(())
    }

    #[test]
    fn autosave_draft_survives_reopen_and_clears_on_save() -> Result<(), AppError> {
        let state = AppState::with_demo_scene()?;
        let store_path = temp_file("autosave_recovery", "aecr");

        save_project_store(&state, &store_path)?;
        let expected_hash = state.bus.graph().root_hash();

        let draft = autosave_project_draft(
            &state,
            &store_path,
            r#"{"pending_command":"wall W-99 0,0 4,0 3.2"}"#,
        )?;
        assert_eq!(draft.base_root_hash, expected_hash.0);

        let (recovered, report) = recover_project_store(&store_path)?;
        assert_eq!(recovered.bus.graph().root_hash(), expected_hash);
        assert!(report.draft_matches_head);
        assert!(report.in_flight_draft.is_some());
        assert!(recovered.status_message.contains("in-flight draft ready"));

        save_project_store(&recovered, &store_path)?;
        let (_clean, clean_report) = recover_project_store(&store_path)?;
        assert!(clean_report.in_flight_draft.is_none());

        let _ = std::fs::remove_file(&store_path);
        Ok(())
    }
}
