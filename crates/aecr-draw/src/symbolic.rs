//! Symbolic 2D architectural wall plan/section slicing, composite layer hatching, and fenestration symbols.

use std::collections::BTreeSet;
use std::f64::consts::{PI, TAU};

use aecr_arch::{DoorSwing, LayerFunction, OpeningKind, OpeningSpec, WallLayer, WallSpec};
use aecr_pig::{ElementGuid, NodeKind, NodePayload, PigGraph};
use cadr::hlr::{SectionVolume, ViewKind, ViewProjection};
use serde::Deserialize;

use crate::error::DrawError;
use crate::hatch::{HatchPattern, hatch_sheet_rings};
use crate::layers::DrawingLayer;
use crate::paper::{DrawingScale, SheetPrimitive, world_2d_to_sheet_mm};

/// Extracts all valid [`WallSpec`] entries stored as `SolidFeature` `CustomJson` nodes in `pig`.
#[must_use]
pub fn extract_walls_from_pig(pig: &PigGraph) -> Vec<WallSpec> {
    let mut walls = Vec::new();
    for node in pig.nodes().values() {
        if node.kind != NodeKind::SolidFeature {
            continue;
        }
        let NodePayload::CustomJson(val) = &node.payload else {
            continue;
        };
        if let Ok(mut wall) = WallSpec::deserialize(val) {
            let mut resolved = wall.clone();
            if resolved.resolve_datums(pig).is_ok() {
                wall = resolved;
            }
            walls.push(wall);
        }
    }
    walls
}

pub(crate) fn collect_symbolic_walls(
    explicit_walls: &[WallSpec],
    pig: Option<&PigGraph>,
) -> Vec<WallSpec> {
    let mut combined = Vec::with_capacity(explicit_walls.len());
    let mut seen: BTreeSet<ElementGuid> = BTreeSet::new();
    for wall in explicit_walls {
        if seen.insert(wall.guid.clone()) {
            combined.push(wall.clone());
        }
    }
    if let Some(graph) = pig {
        for wall in extract_walls_from_pig(graph) {
            if seen.insert(wall.guid.clone()) {
                combined.push(wall);
            }
        }
    }
    combined
}

/// Emits 2D architectural symbolic primitives for `walls` in `view`.
///
/// In [`ViewKind::Plan`], partitions each wall across its multi-layer [`WallLayer`] thickness,
/// subtracts openings active at the cut height (`sill_m <= z_rel <= head_m`), emits interior layer
/// separator lines on [`DrawingLayer::WallElev`], material hatches on [`DrawingLayer::Hatch`],
/// and door/window architectural symbols on [`DrawingLayer::DoorWind`].
///
/// In [`ViewKind::Section`] and [`ViewKind::Elevation`], emits cross-sectional wall layer hatches,
/// window sill/head frames with centerline glazing, and door frames on [`DrawingLayer::DoorWind`].
pub fn emit_symbolic_walls(
    walls: &[WallSpec],
    view: &ViewProjection,
    section: Option<&SectionVolume>,
    scale: DrawingScale,
    sheet_origin_mm: [f64; 2],
) -> Result<Vec<SheetPrimitive>, DrawError> {
    if !sheet_origin_mm[0].is_finite() || !sheet_origin_mm[1].is_finite() {
        return Err(DrawError::InvalidSheet(
            "symbolic sheet_origin_mm must be finite".to_owned(),
        ));
    }
    if walls.is_empty() {
        return Ok(Vec::new());
    }

    let proj = SheetProjector {
        view,
        scale,
        origin_mm: sheet_origin_mm,
    };
    let mut out = Vec::new();
    for wall in walls {
        wall.validate()?;
        let frame = WallFrame::from_spec(wall)?;
        match view.kind() {
            ViewKind::Plan => {
                emit_wall_plan(wall, &frame, &proj, section, &mut out)?;
            }
            ViewKind::Section | ViewKind::Elevation => {
                emit_wall_section_or_elevation(wall, &frame, &proj, section, &mut out)?;
            }
            ViewKind::Axonometric | ViewKind::Perspective => {}
        }
    }
    Ok(out)
}

#[derive(Clone, Copy)]
struct SheetProjector<'a> {
    view: &'a ViewProjection,
    scale: DrawingScale,
    origin_mm: [f64; 2],
}

impl SheetProjector<'_> {
    #[inline]
    fn pt(&self, world: [f64; 3]) -> Result<[f64; 2], DrawError> {
        let (p2, _) = self.view.project_point(world)?;
        Ok(world_2d_to_sheet_mm(p2, self.scale, self.origin_mm))
    }

    fn line(
        &self,
        a3: [f64; 3],
        b3: [f64; 3],
        layer: DrawingLayer,
        out: &mut Vec<SheetPrimitive>,
    ) -> Result<(), DrawError> {
        let a = self.pt(a3)?;
        let b = self.pt(b3)?;
        out.push(SheetPrimitive::Line { a, b, layer });
        Ok(())
    }
}

struct WallFrame {
    start: [f64; 2],
    u: [f64; 2],
    n: [f64; 2],
    length_m: f64,
    total_t: f64,
    half_t: f64,
    base_z: f64,
    height_m: f64,
}

impl WallFrame {
    fn from_spec(wall: &WallSpec) -> Result<Self, DrawError> {
        let dx = wall.end[0] - wall.start[0];
        let dy = wall.end[1] - wall.start[1];
        let len = dx.hypot(dy);
        if !len.is_finite() || len <= 1e-6 {
            return Err(DrawError::InvalidSheet(format!(
                "wall '{}' has degenerate centerline length",
                wall.id
            )));
        }
        let ux = dx / len;
        let uy = dy / len;
        let total_t = wall.assembly.total_thickness_m();
        Ok(Self {
            start: wall.start,
            u: [ux, uy],
            n: [-uy, ux],
            length_m: len,
            total_t,
            half_t: 0.5 * total_t,
            base_z: wall.base_elevation_m,
            height_m: wall.height_m,
        })
    }

    #[inline]
    fn world_pt(&self, s_m: f64, t_m: f64, z_m: f64) -> [f64; 3] {
        [
            self.start[0] + s_m * self.u[0] + t_m * self.n[0],
            self.start[1] + s_m * self.u[1] + t_m * self.n[1],
            z_m,
        ]
    }
}

fn emit_wall_plan(
    wall: &WallSpec,
    frame: &WallFrame,
    proj: &SheetProjector<'_>,
    section: Option<&SectionVolume>,
    out: &mut Vec<SheetPrimitive>,
) -> Result<(), DrawError> {
    let cut_z = if let Some(vol) = section
        && vol.plane.normal[2].abs() > 0.9
    {
        vol.plane.origin[2] + vol.front_offset * vol.plane.normal[2]
    } else {
        frame.base_z + 1.20_f64.min(0.5 * frame.height_m)
    };

    let z_rel = cut_z - frame.base_z;
    if z_rel < -1e-6 || z_rel > frame.height_m + 1e-6 {
        return Ok(());
    }

    let mut active_openings: Vec<&OpeningSpec> = Vec::new();
    let mut cut_intervals: Vec<(f64, f64)> = Vec::new();
    for op in &wall.openings {
        if op.sill_m - 1e-9 <= z_rel && z_rel <= op.head_m + 1e-9 {
            active_openings.push(op);
            let s0 = op.offset_along_m.clamp(0.0, frame.length_m);
            let s1 = (op.offset_along_m + op.width_m).clamp(0.0, frame.length_m);
            if s1 - s0 > 1e-6 {
                cut_intervals.push((s0, s1));
            }
        }
    }

    let solid_spans = subtract_intervals(0.0, frame.length_m, &mut cut_intervals);
    let mm_per_m = proj.scale.mm_per_meter();

    // Multi-layer composite wall hatching and layer separators across each solid span.
    for (sa, sb) in solid_spans {
        let mut offset = -frame.half_t;
        for (idx, layer) in wall.assembly.layers.iter().enumerate() {
            let t0 = offset;
            let t1 = offset + layer.thickness_m;
            offset = t1;

            if idx > 0 {
                proj.line(
                    frame.world_pt(sa, t0, cut_z),
                    frame.world_pt(sb, t0, cut_z),
                    DrawingLayer::WallElev,
                    out,
                )?;
            }

            if let Some(pattern) = layer_hatch_pattern(layer, layer.thickness_m * mm_per_m) {
                let ring = vec![
                    proj.pt(frame.world_pt(sa, t0, cut_z))?,
                    proj.pt(frame.world_pt(sb, t0, cut_z))?,
                    proj.pt(frame.world_pt(sb, t1, cut_z))?,
                    proj.pt(frame.world_pt(sa, t1, cut_z))?,
                ];
                out.extend(hatch_sheet_rings(&[ring], pattern)?);
            }
        }
    }

    // Active opening symbols in Plan view on DrawingLayer::DoorWind.
    for op in active_openings {
        match op.kind {
            OpeningKind::Door { swing, .. } => {
                emit_plan_door(frame, op, swing, cut_z, proj, out)?;
            }
            OpeningKind::Window { .. } | OpeningKind::Skylight => {
                emit_plan_window(frame, op, cut_z, proj, out)?;
            }
        }
    }

    Ok(())
}

fn emit_plan_door(
    frame: &WallFrame,
    op: &OpeningSpec,
    swing: DoorSwing,
    cut_z: f64,
    proj: &SheetProjector<'_>,
    out: &mut Vec<SheetPrimitive>,
) -> Result<(), DrawError> {
    let s0 = op.offset_along_m;
    let s1 = op.offset_along_m + op.width_m;
    let w = op.width_m;

    // Jamb ticks across wall thickness at both opening sides.
    proj.line(
        frame.world_pt(s0, -frame.half_t, cut_z),
        frame.world_pt(s0, frame.half_t, cut_z),
        DrawingLayer::DoorWind,
        out,
    )?;
    proj.line(
        frame.world_pt(s1, -frame.half_t, cut_z),
        frame.world_pt(s1, frame.half_t, cut_z),
        DrawingLayer::DoorWind,
        out,
    )?;

    match swing {
        DoorSwing::LeftIn => emit_door_leaf_and_arc(
            frame.world_pt(s0, frame.half_t, cut_z),
            frame.world_pt(s1, frame.half_t, cut_z),
            frame.world_pt(s0, frame.half_t + w, cut_z),
            proj,
            out,
        )?,
        DoorSwing::LeftOut => emit_door_leaf_and_arc(
            frame.world_pt(s0, -frame.half_t, cut_z),
            frame.world_pt(s1, -frame.half_t, cut_z),
            frame.world_pt(s0, -frame.half_t - w, cut_z),
            proj,
            out,
        )?,
        DoorSwing::RightIn => emit_door_leaf_and_arc(
            frame.world_pt(s1, frame.half_t, cut_z),
            frame.world_pt(s0, frame.half_t, cut_z),
            frame.world_pt(s1, frame.half_t + w, cut_z),
            proj,
            out,
        )?,
        DoorSwing::RightOut => emit_door_leaf_and_arc(
            frame.world_pt(s1, -frame.half_t, cut_z),
            frame.world_pt(s0, -frame.half_t, cut_z),
            frame.world_pt(s1, -frame.half_t - w, cut_z),
            proj,
            out,
        )?,
        DoorSwing::Double => {
            let s_mid = 0.5 * (s0 + s1);
            let half_w = 0.5 * w;
            emit_door_leaf_and_arc(
                frame.world_pt(s0, frame.half_t, cut_z),
                frame.world_pt(s_mid, frame.half_t, cut_z),
                frame.world_pt(s0, frame.half_t + half_w, cut_z),
                proj,
                out,
            )?;
            emit_door_leaf_and_arc(
                frame.world_pt(s1, frame.half_t, cut_z),
                frame.world_pt(s_mid, frame.half_t, cut_z),
                frame.world_pt(s1, frame.half_t + half_w, cut_z),
                proj,
                out,
            )?;
        }
        DoorSwing::Sliding => {
            let panel_off = (0.18 * frame.half_t).clamp(0.008, 0.35 * frame.half_t);
            // Two overlapping sliding panels.
            proj.line(
                frame.world_pt(s0, -panel_off, cut_z),
                frame.world_pt(s0 + 0.55 * w, -panel_off, cut_z),
                DrawingLayer::DoorWind,
                out,
            )?;
            proj.line(
                frame.world_pt(s0 + 0.45 * w, panel_off, cut_z),
                frame.world_pt(s1, panel_off, cut_z),
                DrawingLayer::DoorWind,
                out,
            )?;
            // Direction arrow along wall centerline.
            let tail_s = s0 + 0.15 * w;
            let head_s = s0 + 0.85 * w;
            let arrow_len = (0.12 * w).min(0.12);
            let arrow_w = (0.06 * w).min(0.45 * frame.half_t);
            proj.line(
                frame.world_pt(tail_s, 0.0, cut_z),
                frame.world_pt(head_s, 0.0, cut_z),
                DrawingLayer::DoorWind,
                out,
            )?;
            proj.line(
                frame.world_pt(head_s, 0.0, cut_z),
                frame.world_pt(head_s - arrow_len, arrow_w, cut_z),
                DrawingLayer::DoorWind,
                out,
            )?;
            proj.line(
                frame.world_pt(head_s, 0.0, cut_z),
                frame.world_pt(head_s - arrow_len, -arrow_w, cut_z),
                DrawingLayer::DoorWind,
                out,
            )?;
        }
    }

    Ok(())
}

fn emit_door_leaf_and_arc(
    hinge_3d: [f64; 3],
    closed_3d: [f64; 3],
    open_3d: [f64; 3],
    proj: &SheetProjector<'_>,
    out: &mut Vec<SheetPrimitive>,
) -> Result<(), DrawError> {
    let h_mm = proj.pt(hinge_3d)?;
    let c_mm = proj.pt(closed_3d)?;
    let o_mm = proj.pt(open_3d)?;

    let radius_mm = (c_mm[0] - h_mm[0]).hypot(c_mm[1] - h_mm[1]);
    if radius_mm <= 1e-6 {
        return Ok(());
    }

    out.push(SheetPrimitive::Line {
        a: h_mm,
        b: o_mm,
        layer: DrawingLayer::DoorWind,
    });

    let ang_c = (c_mm[1] - h_mm[1]).atan2(c_mm[0] - h_mm[0]);
    let ang_o = (o_mm[1] - h_mm[1]).atan2(o_mm[0] - h_mm[0]);
    let ccw_c_to_o = (ang_o - ang_c).rem_euclid(TAU);
    let (start_angle_rad, end_angle_rad) = if ccw_c_to_o <= PI + 1e-9 {
        (ang_c, ang_o)
    } else {
        (ang_o, ang_c)
    };

    out.push(SheetPrimitive::Arc {
        center: h_mm,
        radius: radius_mm,
        start_angle_rad,
        end_angle_rad,
        layer: DrawingLayer::DoorWind,
    });
    Ok(())
}

fn emit_plan_window(
    frame: &WallFrame,
    op: &OpeningSpec,
    cut_z: f64,
    proj: &SheetProjector<'_>,
    out: &mut Vec<SheetPrimitive>,
) -> Result<(), DrawError> {
    let s0 = op.offset_along_m;
    let s1 = op.offset_along_m + op.width_m;
    let glaze_off = (0.12 * op.frame_depth_m.min(frame.total_t)).clamp(0.006, 0.30 * frame.half_t);

    // Outer sill lines along both wall faces.
    proj.line(
        frame.world_pt(s0, -frame.half_t, cut_z),
        frame.world_pt(s1, -frame.half_t, cut_z),
        DrawingLayer::DoorWind,
        out,
    )?;
    proj.line(
        frame.world_pt(s0, frame.half_t, cut_z),
        frame.world_pt(s1, frame.half_t, cut_z),
        DrawingLayer::DoorWind,
        out,
    )?;

    // Jamb frame ticks at both opening ends.
    proj.line(
        frame.world_pt(s0, -frame.half_t, cut_z),
        frame.world_pt(s0, frame.half_t, cut_z),
        DrawingLayer::DoorWind,
        out,
    )?;
    proj.line(
        frame.world_pt(s1, -frame.half_t, cut_z),
        frame.world_pt(s1, frame.half_t, cut_z),
        DrawingLayer::DoorWind,
        out,
    )?;

    // Double center glazing lines.
    proj.line(
        frame.world_pt(s0, -glaze_off, cut_z),
        frame.world_pt(s1, -glaze_off, cut_z),
        DrawingLayer::DoorWind,
        out,
    )?;
    proj.line(
        frame.world_pt(s0, glaze_off, cut_z),
        frame.world_pt(s1, glaze_off, cut_z),
        DrawingLayer::DoorWind,
        out,
    )?;

    Ok(())
}

fn emit_wall_section_or_elevation(
    wall: &WallSpec,
    frame: &WallFrame,
    proj: &SheetProjector<'_>,
    section: Option<&SectionVolume>,
    out: &mut Vec<SheetPrimitive>,
) -> Result<(), DrawError> {
    // Check if an active vertical section plane slices across the wall centerline at s_cut.
    if let Some(vol) = section
        && vol.plane.normal[2].abs() < 0.9
    {
        let eff_origin = [
            vol.plane.origin[0] + vol.front_offset * vol.plane.normal[0],
            vol.plane.origin[1] + vol.front_offset * vol.plane.normal[1],
            vol.plane.origin[2] + vol.front_offset * vol.plane.normal[2],
        ];
        let p_a = frame.world_pt(0.0, 0.0, frame.base_z);
        let p_b = frame.world_pt(frame.length_m, 0.0, frame.base_z);
        let d_a = dot3_diff(p_a, eff_origin, vol.plane.normal);
        let d_b = dot3_diff(p_b, eff_origin, vol.plane.normal);
        let dd = d_b - d_a;
        if dd.abs() > 1e-6 {
            let t_hit = -d_a / dd;
            if (-1e-6..=1.0 + 1e-6).contains(&t_hit) {
                let s_cut = (t_hit * frame.length_m).clamp(0.0, frame.length_m);
                return emit_wall_cross_section(wall, frame, s_cut, proj, out);
            }
            if d_a < -1e-6 && d_b < -1e-6 {
                return Ok(());
            }
        }
    }

    // Longitudinal section or elevation view looking onto the wall face.
    emit_wall_elevation_openings(wall, frame, proj, out)
}

fn emit_wall_cross_section(
    wall: &WallSpec,
    frame: &WallFrame,
    s_cut: f64,
    proj: &SheetProjector<'_>,
    out: &mut Vec<SheetPrimitive>,
) -> Result<(), DrawError> {
    let mut z_cutouts: Vec<(f64, f64)> = Vec::new();
    let mut hit_openings: Vec<&OpeningSpec> = Vec::new();
    for op in &wall.openings {
        let s0 = op.offset_along_m;
        let s1 = op.offset_along_m + op.width_m;
        if s0 - 1e-6 <= s_cut && s_cut <= s1 + 1e-6 {
            hit_openings.push(op);
            z_cutouts.push((
                op.sill_m.clamp(0.0, frame.height_m),
                op.head_m.clamp(0.0, frame.height_m),
            ));
        }
    }

    let z_spans = subtract_intervals(0.0, frame.height_m, &mut z_cutouts);
    let mm_per_m = proj.scale.mm_per_meter();

    for (za, zb) in z_spans {
        let z0 = frame.base_z + za;
        let z1 = frame.base_z + zb;
        let mut offset = -frame.half_t;
        for (idx, layer) in wall.assembly.layers.iter().enumerate() {
            let t0 = offset;
            let t1 = offset + layer.thickness_m;
            offset = t1;

            if idx > 0 {
                proj.line(
                    frame.world_pt(s_cut, t0, z0),
                    frame.world_pt(s_cut, t0, z1),
                    DrawingLayer::WallElev,
                    out,
                )?;
            }

            if let Some(pattern) = layer_hatch_pattern(layer, layer.thickness_m * mm_per_m) {
                let ring = vec![
                    proj.pt(frame.world_pt(s_cut, t0, z0))?,
                    proj.pt(frame.world_pt(s_cut, t1, z0))?,
                    proj.pt(frame.world_pt(s_cut, t1, z1))?,
                    proj.pt(frame.world_pt(s_cut, t0, z1))?,
                ];
                out.extend(hatch_sheet_rings(&[ring], pattern)?);
            }
        }
    }

    for op in hit_openings {
        let z_sill = frame.base_z + op.sill_m;
        let z_head = frame.base_z + op.head_m;
        let frame_half_d = 0.5 * op.frame_depth_m.min(frame.total_t);
        let frame_h = 0.05_f64.min(0.15 * (op.head_m - op.sill_m));

        match op.kind {
            OpeningKind::Window { .. } | OpeningKind::Skylight => {
                proj.line(
                    frame.world_pt(s_cut, -frame.half_t, z_sill),
                    frame.world_pt(s_cut, frame.half_t, z_sill),
                    DrawingLayer::DoorWind,
                    out,
                )?;
                proj.line(
                    frame.world_pt(s_cut, -frame.half_t, z_head),
                    frame.world_pt(s_cut, frame.half_t, z_head),
                    DrawingLayer::DoorWind,
                    out,
                )?;
                emit_section_frame_box(
                    frame,
                    s_cut,
                    -frame_half_d..frame_half_d,
                    z_sill..(z_sill + frame_h),
                    proj,
                    out,
                )?;
                emit_section_frame_box(
                    frame,
                    s_cut,
                    -frame_half_d..frame_half_d,
                    (z_head - frame_h)..z_head,
                    proj,
                    out,
                )?;
                proj.line(
                    frame.world_pt(s_cut, 0.0, z_sill + frame_h),
                    frame.world_pt(s_cut, 0.0, z_head - frame_h),
                    DrawingLayer::DoorWind,
                    out,
                )?;
            }
            OpeningKind::Door { .. } => {
                emit_section_frame_box(
                    frame,
                    s_cut,
                    -frame_half_d..frame_half_d,
                    (z_head - frame_h)..z_head,
                    proj,
                    out,
                )?;
                proj.line(
                    frame.world_pt(s_cut, 0.0, z_sill),
                    frame.world_pt(s_cut, 0.0, z_head - frame_h),
                    DrawingLayer::DoorWind,
                    out,
                )?;
            }
        }
    }

    Ok(())
}

fn emit_section_frame_box(
    frame: &WallFrame,
    s_cut: f64,
    t_range: std::ops::Range<f64>,
    z_range: std::ops::Range<f64>,
    proj: &SheetProjector<'_>,
    out: &mut Vec<SheetPrimitive>,
) -> Result<(), DrawError> {
    let corners = [
        proj.pt(frame.world_pt(s_cut, t_range.start, z_range.start))?,
        proj.pt(frame.world_pt(s_cut, t_range.end, z_range.start))?,
        proj.pt(frame.world_pt(s_cut, t_range.end, z_range.end))?,
        proj.pt(frame.world_pt(s_cut, t_range.start, z_range.end))?,
    ];
    out.push(SheetPrimitive::Polygon {
        rings: vec![corners.to_vec()],
        layer: DrawingLayer::DoorWind,
        fill: false,
    });
    Ok(())
}

fn emit_wall_elevation_openings(
    wall: &WallSpec,
    frame: &WallFrame,
    proj: &SheetProjector<'_>,
    out: &mut Vec<SheetPrimitive>,
) -> Result<(), DrawError> {
    for op in &wall.openings {
        let s0 = op.offset_along_m;
        let s1 = op.offset_along_m + op.width_m;
        let z_sill = frame.base_z + op.sill_m;
        let z_head = frame.base_z + op.head_m;
        let frame_w = 0.05_f64.min(0.12 * op.width_m);
        let frame_h = 0.05_f64.min(0.12 * (op.head_m - op.sill_m));

        match op.kind {
            OpeningKind::Window { .. } | OpeningKind::Skylight => {
                for (a, b) in [
                    (
                        frame.world_pt(s0, 0.0, z_sill),
                        frame.world_pt(s1, 0.0, z_sill),
                    ),
                    (
                        frame.world_pt(s0, 0.0, z_head),
                        frame.world_pt(s1, 0.0, z_head),
                    ),
                    (
                        frame.world_pt(s0, 0.0, z_sill),
                        frame.world_pt(s0, 0.0, z_head),
                    ),
                    (
                        frame.world_pt(s1, 0.0, z_sill),
                        frame.world_pt(s1, 0.0, z_head),
                    ),
                    (
                        frame.world_pt(s0 + frame_w, 0.0, z_sill + frame_h),
                        frame.world_pt(s1 - frame_w, 0.0, z_sill + frame_h),
                    ),
                    (
                        frame.world_pt(s0 + frame_w, 0.0, z_head - frame_h),
                        frame.world_pt(s1 - frame_w, 0.0, z_head - frame_h),
                    ),
                    (
                        frame.world_pt(s0 + frame_w, 0.0, z_sill + frame_h),
                        frame.world_pt(s0 + frame_w, 0.0, z_head - frame_h),
                    ),
                    (
                        frame.world_pt(s1 - frame_w, 0.0, z_sill + frame_h),
                        frame.world_pt(s1 - frame_w, 0.0, z_head - frame_h),
                    ),
                    (
                        frame.world_pt(0.5 * (s0 + s1), 0.0, z_sill + frame_h),
                        frame.world_pt(0.5 * (s0 + s1), 0.0, z_head - frame_h),
                    ),
                ] {
                    proj.line(a, b, DrawingLayer::DoorWind, out)?;
                }
            }
            OpeningKind::Door { .. } => {
                for (a, b) in [
                    (
                        frame.world_pt(s0, 0.0, z_head),
                        frame.world_pt(s1, 0.0, z_head),
                    ),
                    (
                        frame.world_pt(s0, 0.0, z_sill),
                        frame.world_pt(s0, 0.0, z_head),
                    ),
                    (
                        frame.world_pt(s1, 0.0, z_sill),
                        frame.world_pt(s1, 0.0, z_head),
                    ),
                    (
                        frame.world_pt(s0 + frame_w, 0.0, z_sill),
                        frame.world_pt(s0 + frame_w, 0.0, z_head - frame_h),
                    ),
                    (
                        frame.world_pt(s1 - frame_w, 0.0, z_sill),
                        frame.world_pt(s1 - frame_w, 0.0, z_head - frame_h),
                    ),
                    (
                        frame.world_pt(s0 + frame_w, 0.0, z_head - frame_h),
                        frame.world_pt(s1 - frame_w, 0.0, z_head - frame_h),
                    ),
                ] {
                    proj.line(a, b, DrawingLayer::DoorWind, out)?;
                }
            }
        }
    }
    Ok(())
}

fn layer_hatch_pattern(layer: &WallLayer, layer_thickness_mm: f64) -> Option<HatchPattern> {
    if layer.function == LayerFunction::AirGap {
        return None;
    }

    let mat = layer.material.as_str();
    let course_spacing = (layer_thickness_mm * 0.42).clamp(0.35, 1.8);
    let diag_spacing = (layer_thickness_mm * 0.55).clamp(0.5, 2.0);

    if layer.function == LayerFunction::Insulation
        || contains_ascii_ci(mat, "insul")
        || contains_ascii_ci(mat, "wool")
        || contains_ascii_ci(mat, "foam")
        || contains_ascii_ci(mat, "eps")
        || contains_ascii_ci(mat, "xps")
        || contains_ascii_ci(mat, "pir")
    {
        return Some(HatchPattern::Insulation {
            spacing_mm: (layer_thickness_mm * 0.85).clamp(0.5, 2.5),
        });
    }
    if contains_ascii_ci(mat, "earth")
        || contains_ascii_ci(mat, "soil")
        || contains_ascii_ci(mat, "gravel")
        || contains_ascii_ci(mat, "sand")
    {
        return Some(HatchPattern::Earth {
            spacing_mm: diag_spacing,
        });
    }
    if contains_ascii_ci(mat, "steel")
        || contains_ascii_ci(mat, "metal")
        || contains_ascii_ci(mat, "alum")
        || contains_ascii_ci(mat, "iron")
    {
        return Some(HatchPattern::Steel {
            spacing_mm: diag_spacing,
        });
    }
    if contains_ascii_ci(mat, "brick") || contains_ascii_ci(mat, "clay") {
        return Some(HatchPattern::Brick {
            spacing_mm: course_spacing,
        });
    }
    if contains_ascii_ci(mat, "masonry")
        || contains_ascii_ci(mat, "block")
        || contains_ascii_ci(mat, "cmu")
        || contains_ascii_ci(mat, "stone")
    {
        return Some(HatchPattern::Masonry {
            spacing_mm: course_spacing,
        });
    }
    if contains_ascii_ci(mat, "concrete") || contains_ascii_ci(mat, "rc") {
        return Some(HatchPattern::Concrete {
            spacing_mm: diag_spacing,
        });
    }

    match layer.function {
        LayerFunction::Core | LayerFunction::FinishExterior | LayerFunction::FinishInterior => {
            Some(HatchPattern::Diagonal45 {
                spacing_mm: diag_spacing,
            })
        }
        LayerFunction::Insulation | LayerFunction::AirGap => None,
    }
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

fn subtract_intervals(min_v: f64, max_v: f64, cutouts: &mut [(f64, f64)]) -> Vec<(f64, f64)> {
    cutouts.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    let mut out = Vec::new();
    let mut cursor = min_v;
    for &(a, b) in cutouts.iter() {
        let lo = a.clamp(min_v, max_v);
        let hi = b.clamp(min_v, max_v);
        if hi <= lo + 1e-9 {
            continue;
        }
        if lo > cursor + 1e-6 {
            out.push((cursor, lo));
        }
        cursor = cursor.max(hi);
    }
    if max_v > cursor + 1e-6 {
        out.push((cursor, max_v));
    }
    out
}

#[inline]
fn dot3_diff(p: [f64; 3], origin: [f64; 3], normal: [f64; 3]) -> f64 {
    (p[0] - origin[0]) * normal[0] + (p[1] - origin[1]) * normal[1] + (p[2] - origin[2]) * normal[2]
}

#[cfg(test)]
mod tests {
    use std::f64::consts::FRAC_PI_2;

    use aecr_arch::{
        DoorSwing, LayerFunction, OpeningKind, OpeningSpec, WallAssembly, WallLayer, WallSpec,
    };
    use aecr_cost::WorkSection;
    use aecr_pig::{DatumAnchor, ElementGuid, NodeId, PigGraph};
    use cadr::hlr::{SectionPlane, SectionVolume, ViewProjection};

    use super::{emit_symbolic_walls, extract_walls_from_pig};
    use crate::error::DrawError;
    use crate::layers::DrawingLayer;
    use crate::paper::{DrawingScale, SheetPrimitive};

    fn make_composite_wall(openings: Vec<OpeningSpec>) -> WallSpec {
        let assembly = WallAssembly {
            name: "300mm Insulated Cavity Masonry Wall".to_owned(),
            layers: vec![
                WallLayer::new("Ext Brick", LayerFunction::FinishExterior, 0.10, "Brick"),
                WallLayer::new("Air Cavity", LayerFunction::AirGap, 0.04, "Air"),
                WallLayer::new(
                    "Mineral Wool",
                    LayerFunction::Insulation,
                    0.06,
                    "MineralWool",
                ),
                WallLayer::new("CMU Core", LayerFunction::Core, 0.10, "Masonry"),
            ],
        };
        WallSpec {
            id: "W-COMP-01".to_owned(),
            guid: ElementGuid::from_seed(b"symbolic-wall-01"),
            start: [0.0, 0.0],
            end: [6.0, 0.0],
            base_anchor: DatumAnchor::LevelDatum {
                level_id: NodeId(1),
                elevation_offset_m: 0.0,
            },
            top_anchor: None,
            start_grid: None,
            end_grid: None,
            base_elevation_m: 0.0,
            height_m: 3.0,
            assembly,
            openings,
            work_section: WorkSection::BrickworkAndBlockwork,
            rate_code: "ISO-COMP-300".to_owned(),
            phase: None,
        }
    }

    fn make_door(id: &str, offset_m: f64, swing: DoorSwing) -> OpeningSpec {
        OpeningSpec {
            id: id.to_owned(),
            guid: ElementGuid::from_seed(id.as_bytes()),
            host_wall_id: "W-COMP-01".to_owned(),
            kind: OpeningKind::Door {
                swing,
                is_main_entrance: false,
                leaf_clear_width_mm: 900.0,
            },
            offset_along_m: offset_m,
            width_m: 0.9,
            sill_m: 0.0,
            head_m: 2.1,
            frame_depth_m: 0.15,
            rate_code: "ISO-DR".to_owned(),
            phase: None,
        }
    }

    fn make_window(id: &str, offset_m: f64, sill_m: f64, head_m: f64) -> OpeningSpec {
        OpeningSpec {
            id: id.to_owned(),
            guid: ElementGuid::from_seed(id.as_bytes()),
            host_wall_id: "W-COMP-01".to_owned(),
            kind: OpeningKind::Window {
                glazing_ratio: 0.85,
                openable_vent_ratio: 0.5,
            },
            offset_along_m: offset_m,
            width_m: 1.2,
            sill_m,
            head_m,
            frame_depth_m: 0.12,
            rate_code: "ISO-WIN".to_owned(),
            phase: None,
        }
    }

    #[test]
    fn composite_wall_plan_hatches_skip_airgap_and_active_openings() -> Result<(), DrawError> {
        let door = make_door("D1", 0.6, DoorSwing::LeftIn);
        let win = make_window("WIN1", 2.5, 0.9, 2.1);
        let wall = make_composite_wall(vec![door, win]);

        let mut pig = PigGraph::new();
        let node = wall.to_pig_node(NodeId(10), vec![])?;
        pig.insert_node(node)?;
        let extracted = extract_walls_from_pig(&pig);
        assert_eq!(extracted.len(), 1);
        assert_eq!(extracted[0].id, "W-COMP-01");

        let view = ViewProjection::plan([0.0, 0.0, 0.0], 20.0)?;
        let scale = DrawingScale::scale_1_50(); // 20 mm/m -> x in [10..130], wall y in [47..53]
        let origin = [10.0, 50.0];

        // Cut at z = 1.5 m: both door [0.6..1.5] -> x [22..40] and window [2.5..3.7] -> x [60..84] active.
        let sec = SectionVolume::half_space(SectionPlane::horizontal(1.5)?);
        let prims = emit_symbolic_walls(&extracted, &view, Some(&sec), scale, origin)?;

        // 4 layers => 3 interior separator lines per 3 solid spans = 9 WallElev lines.
        let elev_count = prims
            .iter()
            .filter(|p| {
                matches!(
                    p,
                    SheetPrimitive::Line {
                        layer: DrawingLayer::WallElev,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(elev_count, 9);

        // AirGap layer y in [-0.05.. -0.01] m => [49.0..49.8] mm must have zero hatch lines!
        let hatch_lines: Vec<_> = prims
            .iter()
            .filter_map(|p| match p {
                SheetPrimitive::Line {
                    a,
                    b,
                    layer: DrawingLayer::Hatch,
                } => Some((*a, *b)),
                _ => None,
            })
            .collect();
        assert!(!hatch_lines.is_empty());

        for (a, b) in &hatch_lines {
            let mid_x = 0.5 * (a[0] + b[0]);
            let mid_y = 0.5 * (a[1] + b[1]);
            // Must skip door void [22..40] and window void [60..84].
            assert!(
                !(mid_x > 22.0 + 1e-4 && mid_x < 40.0 - 1e-4),
                "hatch leaked into door void at x={mid_x}"
            );
            assert!(
                !(mid_x > 60.0 + 1e-4 && mid_x < 84.0 - 1e-4),
                "hatch leaked into window void at x={mid_x}"
            );
            // Must skip AirGap band [49.0..49.8] (for layer 1: [-0.15 + 0.10, -0.15 + 0.14] = [-0.05, -0.01] m -> [49.0..49.8] mm).
            assert!(
                !(mid_y > 49.0 + 1e-4 && mid_y < 49.8 - 1e-4),
                "hatch leaked into AirGap at y={mid_y}"
            );
        }

        // Cut at z = 0.5 m (below window sill 0.9 m): door is active, window is NOT subtracted!
        let sec_low = SectionVolume::half_space(SectionPlane::horizontal(0.5)?);
        let prims_low = emit_symbolic_walls(&extracted, &view, Some(&sec_low), scale, origin)?;
        let elev_low = prims_low
            .iter()
            .filter(|p| {
                matches!(
                    p,
                    SheetPrimitive::Line {
                        layer: DrawingLayer::WallElev,
                        ..
                    }
                )
            })
            .count();
        // Only 2 solid spans ([0..0.6] and [1.5..6.0]) * 3 separators = 6 WallElev lines.
        assert_eq!(elev_low, 6);

        Ok(())
    }

    #[test]
    fn door_swing_variants_emit_expected_arcs_leaves_and_sliding_arrows() -> Result<(), DrawError> {
        let view = ViewProjection::plan([0.0, 0.0, 0.0], 20.0)?;
        let sec = SectionVolume::half_space(SectionPlane::horizontal(1.2)?);
        let scale = DrawingScale::scale_1_100(); // 10 mm/m -> 0.9 m door = 9 mm radius
        let origin = [20.0, 50.0];

        for (swing, exp_arcs, exp_lines) in [
            (DoorSwing::LeftIn, 1, 3),   // 2 jamb ticks + 1 leaf
            (DoorSwing::LeftOut, 1, 3),  // 2 jamb ticks + 1 leaf
            (DoorSwing::RightIn, 1, 3),  // 2 jamb ticks + 1 leaf
            (DoorSwing::RightOut, 1, 3), // 2 jamb ticks + 1 leaf
            (DoorSwing::Double, 2, 4),   // 2 jamb ticks + 2 leaves
            (DoorSwing::Sliding, 0, 7),  // 2 jamb ticks + 2 overlapping leaves + 3 arrow segments
        ] {
            let wall = make_composite_wall(vec![make_door("DR", 1.0, swing)]);
            let prims = emit_symbolic_walls(&[wall], &view, Some(&sec), scale, origin)?;
            let door_arcs: Vec<_> = prims
                .iter()
                .filter_map(|p| match p {
                    SheetPrimitive::Arc {
                        radius,
                        start_angle_rad,
                        end_angle_rad,
                        layer: DrawingLayer::DoorWind,
                        ..
                    } => Some((*radius, *start_angle_rad, *end_angle_rad)),
                    _ => None,
                })
                .collect();
            let door_lines = prims
                .iter()
                .filter(|p| {
                    matches!(
                        p,
                        SheetPrimitive::Line {
                            layer: DrawingLayer::DoorWind,
                            ..
                        }
                    )
                })
                .count();
            assert_eq!(door_arcs.len(), exp_arcs, "swing={swing:?}");
            assert_eq!(door_lines, exp_lines, "swing={swing:?}");

            for (rad, sa, ea) in door_arcs {
                let expected_rad = if swing == DoorSwing::Double { 4.5 } else { 9.0 };
                assert!((rad - expected_rad).abs() < 1e-6);
                let sweep = (ea - sa).rem_euclid(std::f64::consts::TAU);
                assert!((sweep - FRAC_PI_2).abs() < 1e-6, "sweep={sweep}");
            }
        }
        Ok(())
    }

    #[test]
    fn window_emits_plan_double_glazing_and_section_frames_with_centerline() -> Result<(), DrawError>
    {
        let win = make_window("WIN-A", 2.0, 0.9, 2.1);
        let wall = make_composite_wall(vec![win]);

        // Plan symbols: 2 outer sill lines + 2 jamb ticks + 2 center glazing lines = 6 DoorWind lines.
        let plan_view = ViewProjection::plan([0.0, 0.0, 0.0], 20.0)?;
        let plan_sec = SectionVolume::half_space(SectionPlane::horizontal(1.5)?);
        let plan_prims = emit_symbolic_walls(
            std::slice::from_ref(&wall),
            &plan_view,
            Some(&plan_sec),
            DrawingScale::scale_1_100(),
            [10.0, 50.0],
        )?;
        let plan_door_wind = plan_prims
            .iter()
            .filter(|p| {
                matches!(
                    p,
                    SheetPrimitive::Line {
                        layer: DrawingLayer::DoorWind,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(plan_door_wind, 6);

        // Cross-section right through window center s = 2.6 m (plane normal = +X).
        let sec_plane = SectionPlane::vertical([2.6, 0.0, 0.0], [1.0, 0.0, 0.0])?;
        let sec_view = ViewProjection::section(&sec_plane, 20.0)?;
        let sec_vol = SectionVolume::half_space(sec_plane);
        let sec_prims = emit_symbolic_walls(
            std::slice::from_ref(&wall),
            &sec_view,
            Some(&sec_vol),
            DrawingScale::scale_1_50(),
            [50.0, 20.0],
        )?;
        let has_frame_polys = sec_prims
            .iter()
            .filter(|p| {
                matches!(
                    p,
                    SheetPrimitive::Polygon {
                        layer: DrawingLayer::DoorWind,
                        fill: false,
                        ..
                    }
                )
            })
            .count();
        let has_glaze_centerline = sec_prims.iter().any(|p| {
            matches!(
                p,
                SheetPrimitive::Line {
                    a,
                    b,
                    layer: DrawingLayer::DoorWind
                } if (a[0] - b[0]).abs() < 1e-6 && (b[1] - a[1]).abs() > 10.0
            )
        });
        assert_eq!(has_frame_polys, 2); // sill frame + head frame
        assert!(has_glaze_centerline);

        // Longitudinal elevation view also renders window frame + vertical centerline.
        let elev_view = ViewProjection::elevation([3.0, 0.0, 1.5], [0.0, 1.0, 0.0], 20.0)?;
        let elev_prims = emit_symbolic_walls(
            &[wall],
            &elev_view,
            None,
            DrawingScale::scale_1_100(),
            [50.0, 20.0],
        )?;
        let elev_dw_lines = elev_prims
            .iter()
            .filter(|p| {
                matches!(
                    p,
                    SheetPrimitive::Line {
                        layer: DrawingLayer::DoorWind,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(elev_dw_lines, 9);
        Ok(())
    }
}
