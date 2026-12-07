//! Tier 1 deterministic structural and architectural algebraic code checks.
//!
//! Evaluates beam span-to-depth ratio (`L/d`), column slenderness (`H/b_min`), minimum concrete
//! cover, and wall aspect ratio (`H/t`) directly from [`PigSnapshot`] node geometry and specs.

use serde::{Deserialize, Serialize};
use serde_json::Map;

use crate::graph::{NodePayload, PigNode, PigSnapshot};
use crate::ids::{NodeId, RevisionId};
use crate::physics::parse_physics_spec;
use crate::physics::schema::{PigPhysicsSpec, StructuralMemberDesign, resolve_node_position};
use crate::verify::{
    CheckKind, Diagnostic, DiagnosticSeverity, VerificationPipeline, VerificationTier,
};

/// Configurable engineering thresholds for Tier 1 [`CheckKind::AlgebraicCodeCheck`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AlgebraicCheckConfig {
    /// Beam span-to-effective-depth (`L/d`) warning threshold.
    pub beam_span_depth_warn: f64,
    /// Beam span-to-effective-depth (`L/d`) maximum permissible error threshold.
    pub beam_span_depth_max: f64,
    /// Column slenderness (`H/b_min`) warning threshold.
    pub column_slenderness_warn: f64,
    /// Column slenderness (`H/b_min`) maximum permissible error threshold.
    pub column_slenderness_max: f64,
    /// Minimum clear concrete cover in millimeters below which an error is emitted.
    pub min_concrete_cover_mm: f64,
    /// Low concrete cover warning threshold in millimeters.
    pub warn_concrete_cover_mm: f64,
    /// Wall height-to-thickness aspect ratio (`H/t`) warning threshold.
    pub wall_aspect_ratio_warn: f64,
    /// Wall height-to-thickness aspect ratio (`H/t`) maximum permissible error threshold.
    pub wall_aspect_ratio_max: f64,
}

impl Default for AlgebraicCheckConfig {
    fn default() -> Self {
        Self {
            beam_span_depth_warn: 16.0,
            beam_span_depth_max: 20.0,
            column_slenderness_warn: 12.0,
            column_slenderness_max: 20.0,
            min_concrete_cover_mm: 25.0,
            warn_concrete_cover_mm: 30.0,
            wall_aspect_ratio_warn: 20.0,
            wall_aspect_ratio_max: 25.0,
        }
    }
}

/// Deterministic summary and diagnostics returned by [`evaluate_algebraic_code_checks`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlgebraicCheckReport {
    /// Snapshot revision evaluated.
    pub revision: RevisionId,
    /// Sorted identifiers of all nodes inspected by algebraic code rules.
    pub checked_nodes: Vec<NodeId>,
    /// Number of checked nodes that produced zero warning or error diagnostics.
    pub passed_count: usize,
    /// Total number of warning diagnostics emitted.
    pub warning_count: usize,
    /// Total number of error diagnostics emitted.
    pub error_count: usize,
    /// Ordered diagnostics emitted across all checked nodes.
    pub diagnostics: Vec<Diagnostic>,
}

/// Runs all Tier 1 deterministic algebraic code checks on `snapshot`.
///
/// Checks supported:
/// - Beam span-to-depth ratio (`L/d`) and concrete cover (`PigPhysicsSpec::StructuralBeam` or
///   `CustomJson` with `category = "beam"`).
/// - Column slenderness (`H/b_min`) and concrete cover (`PigPhysicsSpec::StructuralColumn` or
///   `CustomJson` with `category = "column"`).
/// - Wall aspect ratio (`H/t`) and optional concrete cover (`CustomJson` with `thickness_m`
///   and `height_m`, or `category = "wall"`).
#[must_use]
pub fn evaluate_algebraic_code_checks(
    snapshot: &PigSnapshot,
    config: &AlgebraicCheckConfig,
) -> AlgebraicCheckReport {
    let mut checked_nodes = Vec::new();
    let mut diagnostics = Vec::new();
    let mut passed_count = 0_usize;

    for (&node_id, node) in &snapshot.nodes {
        let mut node_diags = Vec::new();
        let checked = check_node(snapshot, node, config, &mut node_diags);
        if checked {
            checked_nodes.push(node_id);
            let has_warn_or_err = node_diags.iter().any(|d| {
                matches!(
                    d.severity,
                    DiagnosticSeverity::Warning | DiagnosticSeverity::Error
                )
            });
            if !has_warn_or_err {
                passed_count += 1;
            }
            diagnostics.extend(node_diags);
        }
    }

    let warning_count = diagnostics
        .iter()
        .filter(|d| d.severity == DiagnosticSeverity::Warning)
        .count();
    let error_count = diagnostics
        .iter()
        .filter(|d| d.severity == DiagnosticSeverity::Error)
        .count();

    AlgebraicCheckReport {
        revision: snapshot.revision,
        checked_nodes,
        passed_count,
        warning_count,
        error_count,
        diagnostics,
    }
}

/// Runs Tier 1 [`CheckKind::AlgebraicCodeCheck`] on `snapshot` and records the result in `pipeline`.
pub fn run_tier1_algebraic_code_check(
    snapshot: &PigSnapshot,
    pipeline: &mut VerificationPipeline,
    config: &AlgebraicCheckConfig,
) -> AlgebraicCheckReport {
    let report = evaluate_algebraic_code_checks(snapshot, config);
    pipeline.register_check_for_nodes(
        CheckKind::AlgebraicCodeCheck,
        VerificationTier::Tier1Commit,
        &report.checked_nodes,
    );
    let _ = pipeline.record_result(
        CheckKind::AlgebraicCodeCheck,
        snapshot.revision,
        snapshot.revision,
        report.diagnostics.clone(),
    );
    report
}

fn check_node(
    snapshot: &PigSnapshot,
    node: &PigNode,
    config: &AlgebraicCheckConfig,
    out: &mut Vec<Diagnostic>,
) -> bool {
    if let Ok(Some(spec)) = parse_physics_spec(node) {
        match spec {
            PigPhysicsSpec::StructuralBeam {
                start_node,
                end_node,
                section,
                member_design,
                ..
            } => {
                check_structural_beam(
                    snapshot,
                    node.id,
                    start_node,
                    end_node,
                    &section,
                    member_design,
                    config,
                    out,
                );
                return true;
            }
            PigPhysicsSpec::StructuralColumn {
                start_node,
                end_node,
                section,
                member_design,
                ..
            } => {
                check_structural_column(
                    snapshot,
                    node.id,
                    start_node,
                    end_node,
                    &section,
                    member_design,
                    config,
                    out,
                );
                return true;
            }
            _ => {}
        }
    }

    if let NodePayload::CustomJson(serde_json::Value::Object(map)) = &node.payload {
        return check_custom_json_element(node.id, map, config, out);
    }

    false
}

#[allow(clippy::too_many_arguments)]
fn check_structural_beam(
    snapshot: &PigSnapshot,
    node_id: NodeId,
    start_node: NodeId,
    end_node: NodeId,
    section: &crate::physics::schema::StructuralSectionSpec,
    member_design: Option<StructuralMemberDesign>,
    config: &AlgebraicCheckConfig,
    out: &mut Vec<Diagnostic>,
) {
    let span_m = member_length_m(snapshot, start_node, end_node);
    let raw_depth_m = match member_design {
        Some(StructuralMemberDesign::RcBeam {
            depth_m: Some(d), ..
        }) => Some(d),
        _ => section.dimensions_m().map(|(_, d)| d),
    };

    let effective_depth_m = match (raw_depth_m, member_design) {
        (
            Some(h),
            Some(StructuralMemberDesign::RcBeam {
                cover_m,
                link_dia_mm,
                main_bar_dia_mm,
                ..
            }),
        ) => {
            check_cover_mm(node_id, cover_m * 1000.0, config, out);
            let d = h - cover_m - (link_dia_mm * 0.001) - (0.5 * main_bar_dia_mm * 0.001);
            if d > 0.0 { Some(d) } else { Some(h) }
        }
        (Some(h), _) => Some(h),
        (None, Some(StructuralMemberDesign::RcBeam { cover_m, .. })) => {
            check_cover_mm(node_id, cover_m * 1000.0, config, out);
            None
        }
        (None, _) => None,
    };

    if let (Some(span), Some(depth)) = (span_m, effective_depth_m) {
        check_beam_span_to_depth(node_id, span, depth, config, out);
    }
}

#[allow(clippy::too_many_arguments)]
fn check_structural_column(
    snapshot: &PigSnapshot,
    node_id: NodeId,
    start_node: NodeId,
    end_node: NodeId,
    section: &crate::physics::schema::StructuralSectionSpec,
    member_design: Option<StructuralMemberDesign>,
    config: &AlgebraicCheckConfig,
    out: &mut Vec<Diagnostic>,
) {
    let height_m = member_length_m(snapshot, start_node, end_node);
    let b_min_m = match member_design {
        Some(StructuralMemberDesign::RcColumn {
            cover_m,
            width_m,
            depth_m,
            ..
        }) => {
            check_cover_mm(node_id, cover_m * 1000.0, config, out);
            let sec_dims = section.dimensions_m();
            let w = width_m.or_else(|| sec_dims.map(|(sw, _)| sw));
            let d = depth_m.or_else(|| sec_dims.map(|(_, sd)| sd));
            match (w, d) {
                (Some(wv), Some(dv)) => Some(wv.min(dv)),
                _ => None,
            }
        }
        _ => section.dimensions_m().map(|(w, d)| w.min(d)),
    };

    if let (Some(h), Some(b_min)) = (height_m, b_min_m) {
        check_column_slenderness(node_id, h, b_min, config, out);
    }
}

fn check_custom_json_element(
    node_id: NodeId,
    map: &Map<String, serde_json::Value>,
    config: &AlgebraicCheckConfig,
    out: &mut Vec<Diagnostic>,
) -> bool {
    let category = map
        .get("category")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .map(str::to_ascii_lowercase);

    let mut checked = false;

    match category.as_deref() {
        Some("beam") => {
            if let (Some(span), Some(depth)) = (json_f64(map, "span_m"), json_f64(map, "depth_m")) {
                check_beam_span_to_depth(node_id, span, depth, config, out);
                checked = true;
            }
        }
        Some("column") => {
            if let Some(height) = json_f64(map, "height_m") {
                let b_min = match (
                    json_f64(map, "width_m"),
                    json_f64(map, "depth_m"),
                    json_f64(map, "diameter_m"),
                ) {
                    (Some(w), Some(d), _) => Some(w.min(d)),
                    (_, _, Some(dia)) => Some(dia),
                    (Some(w), None, None) => Some(w),
                    (None, Some(d), None) => Some(d),
                    (None, None, None) => None,
                };
                if let Some(b) = b_min {
                    check_column_slenderness(node_id, height, b, config, out);
                    checked = true;
                }
            }
        }
        Some("wall") => {
            if let (Some(height), Some(thickness)) =
                (json_f64(map, "height_m"), json_f64(map, "thickness_m"))
            {
                check_wall_aspect_ratio(node_id, height, thickness, config, out);
                checked = true;
            }
        }
        _ => {
            // Also detect WallSpec-shaped CustomJson payloads without an explicit category field.
            if let (Some(height), Some(thickness)) =
                (json_f64(map, "height_m"), json_f64(map, "thickness_m"))
            {
                check_wall_aspect_ratio(node_id, height, thickness, config, out);
                checked = true;
            }
        }
    }

    if let Some(cover_mm) =
        json_f64(map, "cover_mm").or_else(|| json_f64(map, "cover_m").map(|m| m * 1000.0))
    {
        check_cover_mm(node_id, cover_mm, config, out);
        checked = true;
    }

    checked
}

fn check_beam_span_to_depth(
    node_id: NodeId,
    span_m: f64,
    depth_m: f64,
    config: &AlgebraicCheckConfig,
    out: &mut Vec<Diagnostic>,
) {
    if !span_m.is_finite() || !depth_m.is_finite() || span_m <= 0.0 || depth_m <= 0.0 {
        out.push(Diagnostic {
            node: Some(node_id),
            code: "ALG_BEAM_INVALID_GEOMETRY".to_owned(),
            message: format!(
                "beam span ({span_m:.3} m) and effective depth ({depth_m:.3} m) must be positive"
            ),
            severity: DiagnosticSeverity::Error,
        });
        return;
    }

    let ratio = span_m / depth_m;
    if ratio > config.beam_span_depth_max {
        out.push(Diagnostic {
            node: Some(node_id),
            code: "ALG_BEAM_SPAN_DEPTH_EXCEEDED".to_owned(),
            message: format!(
                "beam span-to-depth ratio L/d = {ratio:.2} exceeds maximum {:.2} (L={span_m:.3} m, d={depth_m:.3} m)",
                config.beam_span_depth_max
            ),
            severity: DiagnosticSeverity::Error,
        });
    } else if ratio > config.beam_span_depth_warn {
        out.push(Diagnostic {
            node: Some(node_id),
            code: "ALG_BEAM_SPAN_DEPTH_WARNING".to_owned(),
            message: format!(
                "beam span-to-depth ratio L/d = {ratio:.2} exceeds warning limit {:.2} (L={span_m:.3} m, d={depth_m:.3} m)",
                config.beam_span_depth_warn
            ),
            severity: DiagnosticSeverity::Warning,
        });
    }
}

fn check_column_slenderness(
    node_id: NodeId,
    height_m: f64,
    b_min_m: f64,
    config: &AlgebraicCheckConfig,
    out: &mut Vec<Diagnostic>,
) {
    if !height_m.is_finite() || !b_min_m.is_finite() || height_m <= 0.0 || b_min_m <= 0.0 {
        out.push(Diagnostic {
            node: Some(node_id),
            code: "ALG_COLUMN_INVALID_GEOMETRY".to_owned(),
            message: format!(
                "column height ({height_m:.3} m) and minimum dimension ({b_min_m:.3} m) must be positive"
            ),
            severity: DiagnosticSeverity::Error,
        });
        return;
    }

    let ratio = height_m / b_min_m;
    if ratio > config.column_slenderness_max {
        out.push(Diagnostic {
            node: Some(node_id),
            code: "ALG_COLUMN_SLENDERNESS_EXCEEDED".to_owned(),
            message: format!(
                "column slenderness H/b_min = {ratio:.2} exceeds maximum {:.2} (H={height_m:.3} m, b_min={b_min_m:.3} m)",
                config.column_slenderness_max
            ),
            severity: DiagnosticSeverity::Error,
        });
    } else if ratio > config.column_slenderness_warn {
        out.push(Diagnostic {
            node: Some(node_id),
            code: "ALG_COLUMN_SLENDERNESS_WARNING".to_owned(),
            message: format!(
                "column slenderness H/b_min = {ratio:.2} exceeds warning limit {:.2} (H={height_m:.3} m, b_min={b_min_m:.3} m)",
                config.column_slenderness_warn
            ),
            severity: DiagnosticSeverity::Warning,
        });
    }
}

fn check_cover_mm(
    node_id: NodeId,
    cover_mm: f64,
    config: &AlgebraicCheckConfig,
    out: &mut Vec<Diagnostic>,
) {
    if !cover_mm.is_finite() || cover_mm < config.min_concrete_cover_mm {
        out.push(Diagnostic {
            node: Some(node_id),
            code: "ALG_CONCRETE_COVER_INSUFFICIENT".to_owned(),
            message: format!(
                "concrete cover {cover_mm:.1} mm is below minimum {:.1} mm",
                config.min_concrete_cover_mm
            ),
            severity: DiagnosticSeverity::Error,
        });
    } else if cover_mm < config.warn_concrete_cover_mm {
        out.push(Diagnostic {
            node: Some(node_id),
            code: "ALG_CONCRETE_COVER_LOW".to_owned(),
            message: format!(
                "concrete cover {cover_mm:.1} mm is below recommended {:.1} mm",
                config.warn_concrete_cover_mm
            ),
            severity: DiagnosticSeverity::Warning,
        });
    }
}

fn check_wall_aspect_ratio(
    node_id: NodeId,
    height_m: f64,
    thickness_m: f64,
    config: &AlgebraicCheckConfig,
    out: &mut Vec<Diagnostic>,
) {
    if !height_m.is_finite() || !thickness_m.is_finite() || height_m <= 0.0 || thickness_m <= 0.0 {
        out.push(Diagnostic {
            node: Some(node_id),
            code: "ALG_WALL_INVALID_GEOMETRY".to_owned(),
            message: format!(
                "wall height ({height_m:.3} m) and thickness ({thickness_m:.3} m) must be positive"
            ),
            severity: DiagnosticSeverity::Error,
        });
        return;
    }

    let ratio = height_m / thickness_m;
    if ratio > config.wall_aspect_ratio_max {
        out.push(Diagnostic {
            node: Some(node_id),
            code: "ALG_WALL_ASPECT_RATIO_EXCEEDED".to_owned(),
            message: format!(
                "wall aspect ratio H/t = {ratio:.2} exceeds maximum {:.2} (H={height_m:.3} m, t={thickness_m:.3} m)",
                config.wall_aspect_ratio_max
            ),
            severity: DiagnosticSeverity::Error,
        });
    } else if ratio > config.wall_aspect_ratio_warn {
        out.push(Diagnostic {
            node: Some(node_id),
            code: "ALG_WALL_ASPECT_RATIO_WARNING".to_owned(),
            message: format!(
                "wall aspect ratio H/t = {ratio:.2} exceeds warning limit {:.2} (H={height_m:.3} m, t={thickness_m:.3} m)",
                config.wall_aspect_ratio_warn
            ),
            severity: DiagnosticSeverity::Warning,
        });
    }
}

fn member_length_m(snapshot: &PigSnapshot, start: NodeId, end: NodeId) -> Option<f64> {
    let p0 = resolve_structural_node_coords(snapshot, start)?;
    let p1 = resolve_structural_node_coords(snapshot, end)?;
    let dx = p1[0] - p0[0];
    let dy = p1[1] - p0[1];
    let dz = p1[2] - p0[2];
    Some((dx * dx + dy * dy + dz * dz).sqrt())
}

fn resolve_structural_node_coords(snapshot: &PigSnapshot, id: NodeId) -> Option<[f64; 3]> {
    let node = snapshot.nodes.get(&id)?;
    let explicit = match parse_physics_spec(node).ok().flatten() {
        Some(PigPhysicsSpec::StructuralNode { coords_m, .. }) => coords_m,
        _ => None,
    };
    resolve_node_position(snapshot, node, explicit).ok()
}

fn json_f64(map: &Map<String, serde_json::Value>, key: &str) -> Option<f64> {
    map.get(key).and_then(serde_json::Value::as_f64)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        AlgebraicCheckConfig, evaluate_algebraic_code_checks, run_tier1_algebraic_code_check,
    };
    use crate::error::PigError;
    use crate::graph::{NodeKind, NodePayload, PigGraph, PigNode};
    use crate::ids::{ContentHash, ElementGuid, NodeId};
    use crate::physics::schema::{
        PigPhysicsSpec, StructuralMaterialSpec, StructuralMemberDesign, StructuralSectionSpec,
    };
    use crate::verify::{CheckKind, DiagnosticSeverity, VerificationPipeline, VerificationState};

    fn make_node(id: u64, payload: NodePayload) -> PigNode {
        PigNode {
            id: NodeId(id),
            guid: ElementGuid::from_seed(format!("alg-node-{id}").as_bytes()),
            name: format!("Alg-{id}"),
            kind: NodeKind::SolidFeature,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload,
            content_hash: ContentHash::ZERO,
        }
    }

    #[test]
    fn evaluates_beam_column_cover_and_wall_checks() -> Result<(), PigError> {
        let mut graph = PigGraph::new();

        // Structural nodes for 10m beam and 7.5m slender column.
        let n1 = PigPhysicsSpec::StructuralNode {
            coords_m: Some([0.0, 0.0, 3.0]),
            restraint: Default::default(),
            lumped_mass_kg: [0.0; 6],
        };
        let n2 = PigPhysicsSpec::StructuralNode {
            coords_m: Some([10.0, 0.0, 3.0]),
            restraint: Default::default(),
            lumped_mass_kg: [0.0; 6],
        };
        let n3 = PigPhysicsSpec::StructuralNode {
            coords_m: Some([0.0, 0.0, 0.0]),
            restraint: Default::default(),
            lumped_mass_kg: [0.0; 6],
        };
        let n4 = PigPhysicsSpec::StructuralNode {
            coords_m: Some([0.0, 0.0, 7.5]),
            restraint: Default::default(),
            lumped_mass_kg: [0.0; 6],
        };
        graph.insert_node(make_node(
            1,
            NodePayload::CustomJson(serde_json::to_value(&n1)?),
        ))?;
        graph.insert_node(make_node(
            2,
            NodePayload::CustomJson(serde_json::to_value(&n2)?),
        ))?;
        graph.insert_node(make_node(
            3,
            NodePayload::CustomJson(serde_json::to_value(&n3)?),
        ))?;
        graph.insert_node(make_node(
            4,
            NodePayload::CustomJson(serde_json::to_value(&n4)?),
        ))?;

        // Failing beam: L = 10 m, h = 0.40 m, cover = 15 mm (< 25 mm) -> L/d > 20 + low cover error.
        let bad_beam = PigPhysicsSpec::StructuralBeam {
            start_node: NodeId(1),
            end_node: NodeId(2),
            material: StructuralMaterialSpec::ConcreteC30,
            section: StructuralSectionSpec::Rectangular {
                width_m: 0.30,
                depth_m: 0.40,
            },
            member_design: Some(StructuralMemberDesign::RcBeam {
                fck_pa: 30e6,
                fyk_pa: 500e6,
                cover_m: 0.015,
                link_dia_mm: 10.0,
                main_bar_dia_mm: 20.0,
                width_m: None,
                depth_m: None,
            }),
            ref_vector: None,
            timoshenko: false,
        };
        graph.insert_node(make_node(
            10,
            NodePayload::CustomJson(serde_json::to_value(&bad_beam)?),
        ))?;

        // Failing slender column: H = 7.5 m, b_min = 0.30 m -> H/b = 25.0 > 20.0, cover = 28 mm (warning).
        let bad_col = PigPhysicsSpec::StructuralColumn {
            start_node: NodeId(3),
            end_node: NodeId(4),
            material: StructuralMaterialSpec::ConcreteC30,
            section: StructuralSectionSpec::Rectangular {
                width_m: 0.30,
                depth_m: 0.45,
            },
            member_design: Some(StructuralMemberDesign::RcColumn {
                fck_pa: 30e6,
                fyk_pa: 500e6,
                cover_m: 0.028,
                as_total_m2: 0.0024,
                width_m: None,
                depth_m: None,
            }),
            ref_vector: None,
            timoshenko: false,
            story_drift_limit_ratio: None,
        };
        graph.insert_node(make_node(
            11,
            NodePayload::CustomJson(serde_json::to_value(&bad_col)?),
        ))?;

        // Failing wall: H = 4.0 m, t = 0.12 m -> H/t = 33.3 > 25.0.
        graph.insert_node(make_node(
            12,
            NodePayload::CustomJson(json!({
                "category": "Wall",
                "height_m": 4.0,
                "thickness_m": 0.12
            })),
        ))?;

        // Passing wall: H = 3.0 m, t = 0.20 m -> H/t = 15.0 <= 20.0.
        graph.insert_node(make_node(
            13,
            NodePayload::CustomJson(json!({
                "category": "Wall",
                "height_m": 3.0,
                "thickness_m": 0.20
            })),
        ))?;

        let snap = graph.snapshot();
        let mut pipeline = VerificationPipeline::new();
        let report =
            run_tier1_algebraic_code_check(&snap, &mut pipeline, &AlgebraicCheckConfig::default());

        assert_eq!(
            report.checked_nodes,
            vec![NodeId(10), NodeId(11), NodeId(12), NodeId(13)]
        );
        assert_eq!(report.passed_count, 1);
        assert_eq!(report.warning_count, 1);
        assert_eq!(report.error_count, 4);

        let codes: Vec<&str> = report.diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert!(codes.contains(&"ALG_CONCRETE_COVER_INSUFFICIENT"));
        assert!(codes.contains(&"ALG_BEAM_SPAN_DEPTH_EXCEEDED"));
        assert!(codes.contains(&"ALG_CONCRETE_COVER_LOW"));
        assert!(codes.contains(&"ALG_COLUMN_SLENDERNESS_EXCEEDED"));
        assert!(codes.contains(&"ALG_WALL_ASPECT_RATIO_EXCEEDED"));

        assert_eq!(
            pipeline.get(CheckKind::AlgebraicCodeCheck).map(|r| r.state),
            Some(VerificationState::FreshFail)
        );
        assert!(pipeline.can_promote_to_shared(snap.revision, 0).is_err());

        // Passing-only graph yields FreshPass.
        let mut ok_graph = PigGraph::new();
        ok_graph.insert_node(make_node(
            1,
            NodePayload::CustomJson(json!({
                "category": "Beam",
                "span_m": 6.0,
                "depth_m": 0.50,
                "cover_m": 0.035
            })),
        ))?;
        let ok_snap = ok_graph.snapshot();
        let ok_report = evaluate_algebraic_code_checks(&ok_snap, &AlgebraicCheckConfig::default());
        assert_eq!(ok_report.passed_count, 1);
        assert_eq!(ok_report.error_count, 0);
        assert_eq!(ok_report.warning_count, 0);
        assert!(
            ok_report
                .diagnostics
                .iter()
                .all(|d| d.severity == DiagnosticSeverity::Info)
        );
        Ok(())
    }
}
