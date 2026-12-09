//! Bridges `aecr_civil::sewerage` hydraulic reports into decoupled `aecr_draw::sewerage_sheets`
//! longitudinal section (L-section) and manhole/pipe schedule sheet inputs.

use std::collections::HashMap;

use aecr_civil::sewerage::{
    ManholeScheduleRow, SewerNetwork, SewerNetworkReport, SewerPipeScheduleRow,
};
use aecr_draw::error::DrawError;
use aecr_draw::paper::{PaperOrientation, PaperSize, TitleBlockSpec};
use aecr_draw::sewerage_sheets::{
    SewerBackdropDrop, SewerLongSectionInput, SewerLongSectionSheetSpec, SewerManholeNode,
    SewerManholeScheduleInput, SewerPipeSpan, build_sewer_long_section_sheet,
    build_sewer_schedule_sheet,
};
use aecr_draw::sheet::EvaluatedSheet;

/// Converts a [`SewerNetwork`] and evaluated [`SewerNetworkReport`] into a decoupled
/// [`SewerManholeScheduleInput`] ready for [`build_sewer_schedule_sheet`].
#[must_use]
pub fn sewer_report_to_schedule_input(
    project_name: impl Into<String>,
    network: &SewerNetwork,
    report: &SewerNetworkReport,
) -> SewerManholeScheduleInput {
    let manholes: Vec<SewerManholeNode> = report
        .manhole_schedule
        .iter()
        .map(|row| manhole_row_to_dto(row, 0.0, network))
        .collect();

    let pipes: Vec<SewerPipeSpan> = report.pipe_schedule.iter().map(pipe_row_to_dto).collect();

    SewerManholeScheduleInput {
        project_name: project_name.into(),
        code_name: report.code_name.clone(),
        manholes,
        pipes,
        total_length_m: report.total_length_m,
        total_pe: report.total_pe,
        outfall_pwwf_l_s: report.outfall_pwwf_m3s * 1000.0,
        passes_all_checks: report.passes_all_checks,
    }
}

/// Extracts an ordered trunk line (`manhole_chain`, upstream to downstream) from `network` and
/// `report` into a [`SewerLongSectionInput`] ready for [`build_sewer_long_section_sheet`].
pub fn sewer_trunk_to_long_section_input(
    line_name: impl Into<String>,
    manhole_chain: &[&str],
    network: &SewerNetwork,
    report: &SewerNetworkReport,
) -> Result<SewerLongSectionInput, DrawError> {
    if manhole_chain.len() < 2 {
        return Err(DrawError::InvalidSheet(
            "sewer trunk long section requires at least 2 manhole IDs".to_owned(),
        ));
    }

    let mh_map: HashMap<&str, &ManholeScheduleRow> = report
        .manhole_schedule
        .iter()
        .map(|row| (row.manhole_id.as_str(), row))
        .collect();

    let mut manholes = Vec::with_capacity(manhole_chain.len());
    let mut pipes = Vec::with_capacity(manhole_chain.len() - 1);
    let mut chainage_m = 0.0_f64;

    for (idx, &mh_id) in manhole_chain.iter().enumerate() {
        let mh_row = mh_map.get(mh_id).copied().ok_or_else(|| {
            DrawError::InvalidSheet(format!(
                "unknown manhole '{mh_id}' in sewer report schedule"
            ))
        })?;

        if idx > 0 {
            let prev_id = manhole_chain[idx - 1];
            let pipe_row = report
                .pipe_schedule
                .iter()
                .find(|p| p.from_manhole == prev_id && p.to_manhole == mh_id)
                .ok_or_else(|| {
                    DrawError::InvalidSheet(format!(
                        "no gravity sewer pipe connecting '{prev_id}' -> '{mh_id}'"
                    ))
                })?;
            chainage_m += pipe_row.length_m;
            pipes.push(pipe_row_to_dto(pipe_row));
        }

        manholes.push(manhole_row_to_dto(mh_row, chainage_m, network));
    }

    Ok(SewerLongSectionInput {
        line_name: line_name.into(),
        code_name: report.code_name.clone(),
        manholes,
        pipes,
    })
}

/// Convenience helper that extracts `manhole_chain` from `network`/`report` and renders a
/// sanitary sewerage Longitudinal Section [`EvaluatedSheet`].
pub fn build_sewer_long_section_sheet_from_report(
    spec: &SewerLongSectionSheetSpec,
    line_name: impl Into<String>,
    manhole_chain: &[&str],
    network: &SewerNetwork,
    report: &SewerNetworkReport,
) -> Result<EvaluatedSheet, DrawError> {
    let input = sewer_trunk_to_long_section_input(line_name, manhole_chain, network, report)?;
    build_sewer_long_section_sheet(spec, &input)
}

/// Convenience helper that converts `network`/`report` and renders a Manhole & Gravity Sewer
/// Schedule [`EvaluatedSheet`].
pub fn build_sewer_schedule_sheet_from_report(
    paper: PaperSize,
    orientation: PaperOrientation,
    title_block: &TitleBlockSpec,
    project_name: impl Into<String>,
    network: &SewerNetwork,
    report: &SewerNetworkReport,
) -> Result<EvaluatedSheet, DrawError> {
    let input = sewer_report_to_schedule_input(project_name, network, report);
    build_sewer_schedule_sheet(paper, orientation, title_block, &input)
}

fn manhole_row_to_dto(
    row: &ManholeScheduleRow,
    chainage_m: f64,
    network: &SewerNetwork,
) -> SewerManholeNode {
    let backdrop = if row.requires_backdrop {
        let mut best: Option<(&str, f64, f64)> = None;
        for pipe in &network.pipes {
            if pipe.to_manhole == row.manhole_id {
                let drop_m = pipe.downstream_invert_m - row.invert_elevation_m;
                if best.is_none_or(|b| drop_m > b.2) {
                    best = Some((pipe.id.as_str(), pipe.downstream_invert_m, drop_m));
                }
            }
        }
        best.map(|(pipe_id, in_inv, drop_m)| SewerBackdropDrop {
            incoming_pipe_id: pipe_id.to_owned(),
            incoming_invert_m: in_inv,
            outgoing_invert_m: row.invert_elevation_m,
            drop_m: drop_m.max(row.max_incoming_drop_m),
        })
    } else {
        None
    };

    SewerManholeNode {
        manhole_id: row.manhole_id.clone(),
        chainage_m,
        east_m: row.x,
        north_m: row.y,
        ground_level_m: row.rim_elevation_m,
        invert_level_m: row.invert_elevation_m,
        depth_m: row.depth_m,
        diameter_m: row.diameter_m,
        hgl_m: row.hgl_m,
        local_pe: row.local_pe,
        cumulative_pe: row.cumulative_pe,
        local_point_flow_l_s: row.local_point_flow_l_s,
        backdrop,
    }
}

fn pipe_row_to_dto(row: &SewerPipeScheduleRow) -> SewerPipeSpan {
    SewerPipeSpan {
        pipe_id: row.pipe_id.clone(),
        from_manhole: row.from_manhole.clone(),
        to_manhole: row.to_manhole.clone(),
        material_label: row.material.label().to_owned(),
        diameter_m: row.diameter_m,
        length_m: row.length_m,
        upstream_invert_m: row.upstream_invert_m,
        downstream_invert_m: row.downstream_invert_m,
        slope: row.slope,
        slope_one_in: row.slope_one_in,
        cumulative_pe: row.cumulative_pe,
        pwwf_l_s: row.pwwf_m3s * 1000.0,
        full_capacity_l_s: row.full_capacity_m3s * 1000.0,
        velocity_ms: row.velocity_ms,
        depth_ratio_d_over_d: row.depth_ratio_d_over_d,
        upstream_cover_m: row.upstream_cover_m,
        downstream_cover_m: row.downstream_cover_m,
        upstream_hgl_m: row.upstream_hgl_m,
        downstream_hgl_m: row.downstream_hgl_m,
    }
}

#[cfg(test)]
mod tests {
    use aecr_civil::pipe_network::Manhole;
    use aecr_civil::sewerage::{
        ManholeInflow, SewerDesignCode, SewerNetwork, SewerPipe, SewerPipeMaterial,
    };
    use aecr_draw::error::DrawError;
    use aecr_draw::export_svg::to_svg;
    use aecr_draw::paper::{DrawingScale, PaperOrientation, PaperSize, TitleBlockSpec};
    use aecr_draw::sewerage_sheets::SewerLongSectionSheetSpec;

    use super::{
        build_sewer_long_section_sheet_from_report, build_sewer_schedule_sheet_from_report,
    };

    #[test]
    fn bridges_sewer_network_report_to_l_section_and_schedule_sheets() -> Result<(), DrawError> {
        let manholes = vec![
            Manhole {
                id: "MH-1".to_owned(),
                x: 0.0,
                y: 0.0,
                rim_elevation_m: 15.0,
                invert_elevation_m: 13.2,
                diameter_m: 1.2,
            },
            Manhole {
                id: "MH-2".to_owned(),
                x: 50.0,
                y: 0.0,
                rim_elevation_m: 14.5,
                invert_elevation_m: 11.8,
                diameter_m: 1.2,
            },
            Manhole {
                id: "MH-3".to_owned(),
                x: 100.0,
                y: 0.0,
                rim_elevation_m: 14.0,
                invert_elevation_m: 11.3,
                diameter_m: 1.5,
            },
        ];
        let pipes = vec![
            SewerPipe {
                id: "S-1".to_owned(),
                from_manhole: "MH-1".to_owned(),
                to_manhole: "MH-2".to_owned(),
                diameter_m: 0.225,
                material: SewerPipeMaterial::Vcp,
                upstream_invert_m: 13.2,
                downstream_invert_m: 12.7,
            },
            SewerPipe {
                id: "S-2".to_owned(),
                from_manhole: "MH-2".to_owned(),
                to_manhole: "MH-3".to_owned(),
                diameter_m: 0.225,
                material: SewerPipeMaterial::Vcp,
                upstream_invert_m: 11.8,
                downstream_invert_m: 11.3,
            },
        ];
        let inflows = vec![
            ManholeInflow {
                manhole_id: "MH-1".to_owned(),
                population_equivalent: 300.0,
                point_flow_l_s: 0.0,
            },
            ManholeInflow {
                manhole_id: "MH-2".to_owned(),
                population_equivalent: 200.0,
                point_flow_l_s: 0.0,
            },
        ];

        let network = SewerNetwork::new(manholes, pipes, inflows)
            .map_err(|e| DrawError::InvalidSheet(e.to_string()))?;
        let report = network
            .analyze(&SewerDesignCode::msig_vol3(), None)
            .map_err(|e| DrawError::InvalidSheet(e.to_string()))?;

        let spec = SewerLongSectionSheetSpec {
            paper: PaperSize::IsoA1,
            orientation: PaperOrientation::Landscape,
            horizontal_scale: DrawingScale::custom(500.0)?,
            vertical_exaggeration: 5.0,
            elevation_grid_interval_m: 1.0,
            title_block: TitleBlockSpec::default(),
        };

        let lsec = build_sewer_long_section_sheet_from_report(
            &spec,
            "TRUNK A",
            &["MH-1", "MH-2", "MH-3"],
            &network,
            &report,
        )?;
        let lsec_svg = to_svg(&lsec)?;
        assert!(lsec_svg.contains("TRUNK A"));
        assert!(lsec_svg.contains("BACKDROP DROP 0.90m (S-1)"));

        let sched = build_sewer_schedule_sheet_from_report(
            PaperSize::IsoA3,
            PaperOrientation::Landscape,
            &TitleBlockSpec::default(),
            "PARCEL A",
            &network,
            &report,
        )?;
        let sched_svg = to_svg(&sched)?;
        assert!(sched_svg.contains("MANHOLE SCHEDULE"));
        assert!(sched_svg.contains("GRAVITY SEWER SCHEDULE"));
        assert!(sched_svg.contains("S-1"));
        assert!(sched_svg.contains("S-2"));
        Ok(())
    }
}
