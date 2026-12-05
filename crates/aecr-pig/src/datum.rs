//! Semantic datum anchors, topology tag mirrors, and persistent face resolution over `cadr::brep`.

use std::f64::consts::PI;

use cadr::brep::{
    BrepModel, CoEdgeId, Curve, EvolutionHistory, EvolutionKind, Face, FaceId, FaceSignature,
    Surface, SurfaceKind, TopoTag,
};
use serde::{Deserialize, Serialize};

use crate::ids::{ElementGuid, NodeId};

/// Serde-serializable mirror of [`cadr::brep::TopoTag`] for persistent topological naming.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TopoTagRef {
    /// Source model or modeling step identifier (`0` = operand A, `1` = operand B).
    pub source: u32,
    /// Raw slot index of the referenced source entity.
    pub index: u32,
    /// Slot generation of the referenced source entity.
    pub generation: u32,
}

impl TopoTagRef {
    /// Creates a [`TopoTagRef`] from raw topology tag components.
    #[inline]
    pub const fn new(source: u32, index: u32, generation: u32) -> Self {
        Self {
            source,
            index,
            generation,
        }
    }
}

impl From<TopoTag> for TopoTagRef {
    #[inline]
    fn from(tag: TopoTag) -> Self {
        Self {
            source: tag.source,
            index: tag.index,
            generation: tag.generation,
        }
    }
}

impl From<TopoTagRef> for TopoTag {
    #[inline]
    fn from(tag: TopoTagRef) -> Self {
        Self::new(tag.source, tag.index, tag.generation)
    }
}

/// Serde-serializable mirror of [`cadr::brep::SurfaceKind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SurfaceKindRef {
    /// Planar analytic surface.
    Plane,
    /// Circular cylindrical surface.
    Cylinder,
    /// Circular conical surface.
    Cone,
    /// Spherical surface.
    Sphere,
    /// Toroidal surface.
    Torus,
    /// Rational B-spline (NURBS) surface.
    Nurbs,
}

impl From<SurfaceKind> for SurfaceKindRef {
    #[inline]
    fn from(kind: SurfaceKind) -> Self {
        match kind {
            SurfaceKind::Plane => Self::Plane,
            SurfaceKind::Cylinder => Self::Cylinder,
            SurfaceKind::Cone => Self::Cone,
            SurfaceKind::Sphere => Self::Sphere,
            SurfaceKind::Torus => Self::Torus,
            SurfaceKind::Nurbs => Self::Nurbs,
        }
    }
}

impl From<SurfaceKindRef> for SurfaceKind {
    #[inline]
    fn from(kind: SurfaceKindRef) -> Self {
        match kind {
            SurfaceKindRef::Plane => Self::Plane,
            SurfaceKindRef::Cylinder => Self::Cylinder,
            SurfaceKindRef::Cone => Self::Cone,
            SurfaceKindRef::Sphere => Self::Sphere,
            SurfaceKindRef::Torus => Self::Torus,
            SurfaceKindRef::Nurbs => Self::Nurbs,
        }
    }
}

/// Serde-serializable mirror of [`cadr::brep::FaceSignature`] for split-face disambiguation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FaceSignatureRef {
    /// Analytic surface classification of the referenced face.
    pub kind: SurfaceKindRef,
    /// Outward unit normal vector of the face.
    pub normal: [f64; 3],
    /// Approximate boundary centroid in 3D world meters.
    pub centroid: [f64; 3],
    /// Surface area of the face in square meters.
    pub area: f64,
}

impl From<FaceSignature> for FaceSignatureRef {
    fn from(sig: FaceSignature) -> Self {
        Self {
            kind: sig.kind.into(),
            normal: sig.normal,
            centroid: sig.centroid,
            area: sig.area,
        }
    }
}

impl From<FaceSignatureRef> for FaceSignature {
    fn from(sig: FaceSignatureRef) -> Self {
        Self {
            kind: sig.kind.into(),
            normal: sig.normal,
            centroid: sig.centroid,
            area: sig.area,
        }
    }
}

/// Semantic datum anchor binding a parametric element to grids, levels, hosts, or B-Rep faces.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DatumAnchor {
    /// Offset measured perpendicular to a structural grid axis node.
    GridLine {
        /// Referenced grid axis node identifier.
        grid_id: NodeId,
        /// Lateral offset from the grid axis in meters.
        offset_m: f64,
    },
    /// Intersection of two orthogonal/skew grid axes on a given datum level.
    GridIntersection {
        /// Primary grid axis node identifier.
        grid_u: NodeId,
        /// Secondary grid axis node identifier.
        grid_v: NodeId,
        /// Datum level node identifier.
        level: NodeId,
    },
    /// Elevation offset relative to a building storey datum level.
    LevelDatum {
        /// Referenced datum level node identifier.
        level_id: NodeId,
        /// Vertical offset above or below the level elevation in meters.
        elevation_offset_m: f64,
    },
    /// Normalized parameter and lateral offset along a host centerline.
    CenterlineParam {
        /// Host element node identifier.
        host_id: NodeId,
        /// Normalized parameter along the host centerline (`0.0..=1.0`).
        t: f64,
        /// Signed lateral offset from the centerline in meters.
        lateral_offset_m: f64,
    },
    /// Associative host binding to an opening identified by its persistent IFC GlobalId.
    OpeningAnchor {
        /// Persistent IFC GlobalId of the hosted opening.
        opening_guid: ElementGuid,
    },
    /// Persistent topological face anchor combining a tag with a geometric signature fallback.
    FaceAnchor {
        /// Host solid node identifier owning the referenced B-Rep.
        host_id: NodeId,
        /// Topological evolution tag identifying the source face.
        topo_tag: TopoTagRef,
        /// Geometric signature used to disambiguate split faces and reject mismatches.
        fallback_signature: FaceSignatureRef,
    },
}

/// Diagnostic classification explaining why a [`DatumAnchor`] became orphaned.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OrphanReason {
    /// Target face was removed during a modeling or Boolean operation.
    FaceDeleted,
    /// No evolution record exists for the anchor's topology tag.
    MissingHistory,
    /// Candidate face handle does not resolve in the live B-Rep model.
    MissingModelEntity,
    /// Surviving candidate faces failed surface-kind or normal-orientation compatibility checks.
    IncompatibleGeometry,
}

/// Resolution result for a semantic datum anchor against live B-Rep topology.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AnchorStatus {
    /// Anchor resolved cleanly; `face` carries the live B-Rep face index when face-hosted.
    Bound {
        /// Live B-Rep face slot index, or `None` for non-face datum anchors.
        face: Option<u32>,
    },
    /// Anchor failed to bind and requires manual rehosting rather than silent snapping.
    Orphaned(OrphanReason),
}

/// Resolves `anchor` across a `cadr::brep` [`EvolutionHistory`] and resulting [`BrepModel`].
///
/// Non-face anchors return `AnchorStatus::Bound { face: None }`. Face anchors query
/// `history.faces_for(tag)`, verify compatibility against `fallback_signature` (`SurfaceKind`
/// match and outward normal agreement), disambiguate split faces by geometric signature distance,
/// and return `AnchorStatus::Orphaned` when deleted, missing, or geometrically incompatible.
pub fn resolve_face_anchor(
    anchor: &DatumAnchor,
    history: &EvolutionHistory,
    model: &BrepModel,
) -> AnchorStatus {
    let DatumAnchor::FaceAnchor {
        topo_tag,
        fallback_signature,
        ..
    } = anchor
    else {
        return AnchorStatus::Bound { face: None };
    };

    let entries = history.faces_for((*topo_tag).into());
    if entries.is_empty() {
        return AnchorStatus::Orphaned(OrphanReason::MissingHistory);
    }

    let mut has_non_deleted = false;
    let mut has_live = false;
    let mut best: Option<(f64, FaceId)> = None;

    for entry in &entries {
        if entry.kind == EvolutionKind::Deleted {
            continue;
        }
        for &fid in &entry.results {
            has_non_deleted = true;
            let Some(sig) = model_face_signature(model, fid) else {
                continue;
            };
            has_live = true;
            let Some(score) = signature_distance(fallback_signature, &sig) else {
                continue;
            };
            let replace = match best {
                None => true,
                Some((best_score, best_fid)) => {
                    score < best_score
                        || ((score - best_score).abs() <= 1e-12
                            && (fid.index(), fid.generation())
                                < (best_fid.index(), best_fid.generation()))
                }
            };
            if replace {
                best = Some((score, fid));
            }
        }
    }

    if !has_non_deleted {
        return AnchorStatus::Orphaned(OrphanReason::FaceDeleted);
    }
    if !has_live {
        return AnchorStatus::Orphaned(OrphanReason::MissingModelEntity);
    }

    match best {
        Some((_, fid)) => AnchorStatus::Bound {
            face: Some(fid.index()),
        },
        None => AnchorStatus::Orphaned(OrphanReason::IncompatibleGeometry),
    }
}

fn signature_distance(expected: &FaceSignatureRef, candidate: &FaceSignatureRef) -> Option<f64> {
    if expected.kind != candidate.kind {
        return None;
    }
    let exp_n = normalize3(expected.normal)?;
    let cand_n = normalize3(candidate.normal)?;
    let normal_dot =
        (exp_n[0] * cand_n[0] + exp_n[1] * cand_n[1] + exp_n[2] * cand_n[2]).clamp(-1.0, 1.0);
    if !normal_dot.is_finite() || normal_dot < 0.5 {
        return None;
    }
    if !expected.centroid.iter().all(|v| v.is_finite())
        || !candidate.centroid.iter().all(|v| v.is_finite())
    {
        return None;
    }

    let dx = candidate.centroid[0] - expected.centroid[0];
    let dy = candidate.centroid[1] - expected.centroid[1];
    let dz = candidate.centroid[2] - expected.centroid[2];
    let centroid_dist = (dx * dx + dy * dy + dz * dz).sqrt();
    let normal_penalty = (1.0 - normal_dot) * 10.0;

    let area_penalty = if expected.area.is_finite()
        && candidate.area.is_finite()
        && expected.area > 0.0
        && candidate.area > 0.0
    {
        let min_a = expected.area.min(candidate.area);
        let max_a = expected.area.max(candidate.area);
        1.0 - (min_a / max_a)
    } else {
        0.0
    };

    let total = normal_penalty + centroid_dist + area_penalty;
    total.is_finite().then_some(total)
}

fn model_face_signature(model: &BrepModel, face_id: FaceId) -> Option<FaceSignatureRef> {
    let face = model.faces.get(face_id)?;
    let kind = SurfaceKindRef::from(face.surface.kind());
    let normal = face.face_normal_at(0.0, 0.0);
    let outer_ces = model.loop_coedges(face.outer_loop).ok()?;

    match &face.surface {
        Surface::Plane { .. } => plane_face_signature(model, face, &outer_ces, kind, normal),
        Surface::Cylinder {
            origin,
            axis,
            radius,
            ..
        } => cylinder_face_signature(model, &outer_ces, kind, normal, *origin, *axis, *radius),
        Surface::Cone { apex, .. } => Some(FaceSignatureRef {
            kind,
            normal,
            centroid: *apex,
            area: 0.0,
        }),
        Surface::Sphere { center, radius, .. } => Some(FaceSignatureRef {
            kind,
            normal,
            centroid: *center,
            area: 4.0 * PI * *radius * *radius,
        }),
        Surface::Torus {
            center,
            major_radius,
            minor_radius,
            ..
        } => Some(FaceSignatureRef {
            kind,
            normal,
            centroid: *center,
            area: 4.0 * PI * PI * *major_radius * *minor_radius,
        }),
        Surface::Nurbs(ns) => {
            let (u0, u1) = ns.domain_u();
            let (v0, v1) = ns.domain_v();
            let centroid = ns.eval(0.5 * (u0 + u1), 0.5 * (v0 + v1)).ok()?;
            Some(FaceSignatureRef {
                kind,
                normal,
                centroid,
                area: 0.0,
            })
        }
    }
}

fn single_curve_center_and_area(
    model: &BrepModel,
    ce_id: CoEdgeId,
) -> Option<Option<([f64; 3], f64)>> {
    let ce = model.coedges.get(ce_id)?;
    let edge = model.edges.get(ce.edge)?;
    let res = match &edge.curve {
        Curve::Circle { center, radius, .. } => Some((*center, PI * *radius * *radius)),
        Curve::Ellipse {
            center,
            major_radius,
            minor_radius,
            ..
        } => Some((*center, PI * *major_radius * *minor_radius)),
        Curve::Line { .. } | Curve::Nurbs(_) => None,
    };
    Some(res)
}

fn plane_face_signature(
    model: &BrepModel,
    face: &Face,
    outer_ces: &[CoEdgeId],
    kind: SurfaceKindRef,
    normal: [f64; 3],
) -> Option<FaceSignatureRef> {
    if outer_ces.len() == 1 {
        let (centroid, area) = single_curve_center_and_area(model, outer_ces[0])??;
        return Some(FaceSignatureRef {
            kind,
            normal,
            centroid,
            area,
        });
    }

    let outer_pts = loop_points(model, outer_ces)?;
    if outer_pts.len() < 3 {
        return None;
    }
    let centroid = mean_point(&outer_pts);
    let outer_area = planar_polygon_signed_area(&outer_pts, normal).abs();
    let mut inner_area = 0.0_f64;
    for &inner_lid in &face.inner_loops {
        let inner_ces = model.loop_coedges(inner_lid).ok()?;
        if inner_ces.len() == 1 {
            if let Some((_, area)) = single_curve_center_and_area(model, inner_ces[0])? {
                inner_area += area;
            }
        } else if let Some(inner_pts) = loop_points(model, &inner_ces) {
            inner_area += planar_polygon_signed_area(&inner_pts, normal).abs();
        }
    }

    Some(FaceSignatureRef {
        kind,
        normal,
        centroid,
        area: (outer_area - inner_area).max(0.0),
    })
}

fn cylinder_face_signature(
    model: &BrepModel,
    outer_ces: &[CoEdgeId],
    kind: SurfaceKindRef,
    normal: [f64; 3],
    origin: [f64; 3],
    axis: [f64; 3],
    radius: f64,
) -> Option<FaceSignatureRef> {
    let mut v_min = f64::INFINITY;
    let mut v_max = f64::NEG_INFINITY;
    for &ce_id in outer_ces {
        let ce = model.coedges.get(ce_id)?;
        let edge = model.edges.get(ce.edge)?;
        for vid in [edge.start, edge.end] {
            let p = model.vertices.get(vid)?.point;
            let rel = [p[0] - origin[0], p[1] - origin[1], p[2] - origin[2]];
            let v = rel[0] * axis[0] + rel[1] * axis[1] + rel[2] * axis[2];
            v_min = v_min.min(v);
            v_max = v_max.max(v);
        }
    }
    if !v_min.is_finite() || !v_max.is_finite() || v_max <= v_min {
        return None;
    }
    let h = v_max - v_min;
    let mid_v = 0.5 * (v_min + v_max);
    Some(FaceSignatureRef {
        kind,
        normal,
        centroid: [
            origin[0] + axis[0] * mid_v,
            origin[1] + axis[1] * mid_v,
            origin[2] + axis[2] * mid_v,
        ],
        area: 2.0 * PI * radius * h,
    })
}

fn loop_points(model: &BrepModel, coedges: &[CoEdgeId]) -> Option<Vec<[f64; 3]>> {
    let mut pts = Vec::with_capacity(coedges.len());
    for &ce_id in coedges {
        let ce = model.coedges.get(ce_id)?;
        let edge = model.edges.get(ce.edge)?;
        let vid = if ce.sense { edge.start } else { edge.end };
        let v = model.vertices.get(vid)?;
        pts.push(v.point);
    }
    Some(pts)
}

fn mean_point(pts: &[[f64; 3]]) -> [f64; 3] {
    if pts.is_empty() {
        return [0.0, 0.0, 0.0];
    }
    let mut sum = [0.0_f64; 3];
    for p in pts {
        sum[0] += p[0];
        sum[1] += p[1];
        sum[2] += p[2];
    }
    let inv = 1.0 / (pts.len() as f64);
    [sum[0] * inv, sum[1] * inv, sum[2] * inv]
}

fn planar_polygon_signed_area(pts: &[[f64; 3]], normal: [f64; 3]) -> f64 {
    if pts.len() < 3 {
        return 0.0;
    }
    let o = pts[0];
    let mut area_vec = [0.0_f64; 3];
    for pair in pts[1..].windows(2) {
        let a = [pair[0][0] - o[0], pair[0][1] - o[1], pair[0][2] - o[2]];
        let b = [pair[1][0] - o[0], pair[1][1] - o[1], pair[1][2] - o[2]];
        area_vec[0] += 0.5 * (a[1] * b[2] - a[2] * b[1]);
        area_vec[1] += 0.5 * (a[2] * b[0] - a[0] * b[2]);
        area_vec[2] += 0.5 * (a[0] * b[1] - a[1] * b[0]);
    }
    area_vec[0] * normal[0] + area_vec[1] * normal[1] + area_vec[2] * normal[2]
}

fn normalize3(v: [f64; 3]) -> Option<[f64; 3]> {
    if !v.iter().all(|c| c.is_finite()) {
        return None;
    }
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if !len.is_finite() || len <= 1e-12 {
        return None;
    }
    Some([v[0] / len, v[1] / len, v[2] / len])
}

#[cfg(test)]
mod tests {
    use cadr::brep::{
        BooleanOp, BrepError, BrepModel, EvolutionHistory, EvolutionKind, FaceEvolution,
        SurfaceKind, TopoTag, boolean_solids,
    };

    use super::{
        AnchorStatus, DatumAnchor, FaceSignatureRef, OrphanReason, SurfaceKindRef, TopoTagRef,
        model_face_signature, resolve_face_anchor,
    };
    use crate::ids::NodeId;

    #[test]
    fn mirror_dtos_convert_losslessly_with_cadr_brep() {
        let tag = TopoTag::new(1, 7, 3);
        let tag_ref = TopoTagRef::from(tag);
        let back: TopoTag = tag_ref.into();
        assert_eq!(back, tag);

        let kind_ref = SurfaceKindRef::from(SurfaceKind::Cylinder);
        let kind_back: SurfaceKind = kind_ref.into();
        assert_eq!(kind_back, SurfaceKind::Cylinder);
    }

    #[test]
    fn resolves_modified_split_and_deleted_faces_across_brep_booleans() -> Result<(), BrepError> {
        // Wall: 4.0 x 1.0 x 3.0. Full-height notch cutter at x in [-0.5, 0.5], y in [-0.5, 0.5]
        // splits the front face (y = 0, normal -Y) into left and right halves.
        let mut wall_model = BrepModel::new();
        let wall = wall_model.make_box([-2.0, 0.0, 0.0], [4.0, 1.0, 3.0])?;
        let mut notch_model = BrepModel::new();
        let notch = notch_model.make_box([-0.5, -0.5, -0.5], [1.0, 1.0, 4.0])?;

        let (out_model, history) = boolean_solids(
            &wall_model,
            wall,
            &notch_model,
            notch,
            BooleanOp::Difference,
        )?;

        let wall_shell = wall_model
            .solids
            .get(wall)
            .ok_or_else(|| BrepError::InvalidEntityId("missing wall solid".to_owned()))?
            .outer_shell;
        let wall_faces = &wall_model
            .shells
            .get(wall_shell)
            .ok_or_else(|| BrepError::InvalidEntityId("missing wall shell".to_owned()))?
            .faces;

        // Find the front face (y = 0, normal -Y) that was split into two pieces.
        let mut split_source_face = None;
        for &fid in wall_faces {
            let sig = model_face_signature(&wall_model, fid)
                .ok_or_else(|| BrepError::DegenerateTopology("missing face sig".to_owned()))?;
            if sig.normal[1] < -0.9 {
                split_source_face = Some(fid);
                break;
            }
        }
        let src_face = split_source_face
            .ok_or_else(|| BrepError::DegenerateTopology("missing front wall face".to_owned()))?;
        let tag = TopoTag::from_face(0, src_face);
        let evos = history.faces_for(tag);
        assert_eq!(evos.len(), 1);
        assert_eq!(evos[0].kind, EvolutionKind::Modified);
        assert_eq!(evos[0].results.len(), 2);

        let r0 = evos[0].results[0];
        let r1 = evos[0].results[1];
        let sig0 = model_face_signature(&out_model, r0)
            .ok_or_else(|| BrepError::DegenerateTopology("missing r0 sig".to_owned()))?;
        let sig1 = model_face_signature(&out_model, r1)
            .ok_or_else(|| BrepError::DegenerateTopology("missing r1 sig".to_owned()))?;

        // Anchor matching r1's centroid must select r1 even though r0 shares the same TopoTag.
        let anchor_right = DatumAnchor::FaceAnchor {
            host_id: NodeId(10),
            topo_tag: tag.into(),
            fallback_signature: sig1,
        };
        assert_eq!(
            resolve_face_anchor(&anchor_right, &history, &out_model),
            AnchorStatus::Bound {
                face: Some(r1.index())
            }
        );

        let anchor_left = DatumAnchor::FaceAnchor {
            host_id: NodeId(10),
            topo_tag: tag.into(),
            fallback_signature: sig0,
        };
        assert_eq!(
            resolve_face_anchor(&anchor_left, &history, &out_model),
            AnchorStatus::Bound {
                face: Some(r0.index())
            }
        );

        // Deleted cutter face must report Orphaned(FaceDeleted), never snap to an arbitrary face.
        let notch_shell = notch_model
            .solids
            .get(notch)
            .ok_or_else(|| BrepError::InvalidEntityId("missing notch solid".to_owned()))?
            .outer_shell;
        let notch_faces = &notch_model
            .shells
            .get(notch_shell)
            .ok_or_else(|| BrepError::InvalidEntityId("missing notch shell".to_owned()))?
            .faces;
        let deleted_face = notch_faces
            .iter()
            .copied()
            .find(|&fid| {
                history
                    .faces_for(TopoTag::from_face(1, fid))
                    .first()
                    .is_some_and(|e| e.kind == EvolutionKind::Deleted)
            })
            .ok_or_else(|| BrepError::BooleanError("expected at least one deleted face".into()))?;
        let deleted_sig = model_face_signature(&notch_model, deleted_face)
            .ok_or_else(|| BrepError::DegenerateTopology("missing deleted sig".to_owned()))?;
        let deleted_anchor = DatumAnchor::FaceAnchor {
            host_id: NodeId(11),
            topo_tag: TopoTag::from_face(1, deleted_face).into(),
            fallback_signature: deleted_sig,
        };
        assert_eq!(
            resolve_face_anchor(&deleted_anchor, &history, &out_model),
            AnchorStatus::Orphaned(OrphanReason::FaceDeleted)
        );

        // Geometrically incompatible fallback signature must never snap to an arbitrary face.
        let wrong_normal_anchor = DatumAnchor::FaceAnchor {
            host_id: NodeId(10),
            topo_tag: tag.into(),
            fallback_signature: FaceSignatureRef {
                kind: SurfaceKindRef::Plane,
                normal: [0.0, 1.0, 0.0],
                centroid: [0.0, 0.0, 1.5],
                area: 4.5,
            },
        };
        assert_eq!(
            resolve_face_anchor(&wrong_normal_anchor, &history, &out_model),
            AnchorStatus::Orphaned(OrphanReason::IncompatibleGeometry)
        );

        // Missing history tag reports MissingHistory.
        let missing_anchor = DatumAnchor::FaceAnchor {
            host_id: NodeId(10),
            topo_tag: TopoTagRef::new(9, 99, 0),
            fallback_signature: FaceSignatureRef {
                kind: SurfaceKindRef::Plane,
                normal: [0.0, 0.0, 1.0],
                centroid: [0.0, 0.0, 0.0],
                area: 1.0,
            },
        };
        assert_eq!(
            resolve_face_anchor(&missing_anchor, &EvolutionHistory::new(), &out_model),
            AnchorStatus::Orphaned(OrphanReason::MissingHistory)
        );

        // Non-face semantic datum anchor binds cleanly without a face index.
        let grid_anchor = DatumAnchor::GridLine {
            grid_id: NodeId(1),
            offset_m: 0.25,
        };
        assert_eq!(
            resolve_face_anchor(&grid_anchor, &history, &out_model),
            AnchorStatus::Bound { face: None }
        );

        // Stale history referencing a removed/wrong-generation FaceId reports MissingModelEntity.
        let mut stale_hist = EvolutionHistory::new();
        stale_hist.push_face(FaceEvolution {
            source: TopoTag::new(0, 0, 0),
            kind: EvolutionKind::Modified,
            results: vec![src_face], // wrong model / stale generation if absent
            signature: None,
        });
        let stale_anchor = DatumAnchor::FaceAnchor {
            host_id: NodeId(12),
            topo_tag: TopoTagRef::new(0, 0, 0),
            fallback_signature: FaceSignatureRef {
                kind: SurfaceKindRef::Plane,
                normal: [0.0, 0.0, 1.0],
                centroid: [0.0, 0.0, 0.0],
                area: 1.0,
            },
        };
        let empty_model = BrepModel::new();
        assert_eq!(
            resolve_face_anchor(&stale_anchor, &stale_hist, &empty_model),
            AnchorStatus::Orphaned(OrphanReason::MissingModelEntity)
        );

        Ok(())
    }
}
