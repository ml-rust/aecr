//! Associative 2D dimension chains and `PigGraph` structural grid axis projection.

use std::collections::BTreeMap;
use std::f64::consts::FRAC_1_SQRT_2;

use aecr_arch::WallSpec;
use aecr_pig::{DatumAnchor, NodePayload, PigGraph};
use cadr::hlr::{Aabb2, ViewKind, ViewProjection};
use serde::{Deserialize, Serialize};

use crate::error::DrawError;
use crate::layers::DrawingLayer;
use crate::paper::{DrawingScale, SheetPrimitive, TextAlign, world_2d_to_sheet_mm};
use crate::symbolic::collect_symbolic_walls;

/// Single measurement station along an architectural [`DimensionChain`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DimensionTick {
    /// Optional explicit label overriding the auto-formatted span measurement.
    pub label: Option<String>,
    /// 3D world-space tick point in meters.
    pub world_point: [f64; 3],
    /// Optional semantic datum anchor linking this tick to a `PigGraph` entity.
    pub anchor: Option<DatumAnchor>,
}

/// Associative linear dimension chain rendered with extension lines and 45-degree architectural ticks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DimensionChain {
    /// Stable identifier for this dimension chain.
    pub id: String,
    /// Ordered measurement ticks along the chain (requires at least 2 ticks).
    pub ticks: Vec<DimensionTick>,
    /// Perpendicular offset from the tick baseline to the dimension line in sheet millimeters.
    pub offset_mm: f64,
    /// Assigned drawing layer (typically [`DrawingLayer::Dim`]).
    pub layer: DrawingLayer,
}

/// Projects `chain` into sheet millimeters, emitting extension lines, dimension line,
/// 45-degree architectural slash ticks, and exact formatted meter/mm span labels.
pub fn project_dimension_chain(
    chain: &DimensionChain,
    view: &ViewProjection,
    scale: DrawingScale,
    sheet_origin_mm: [f64; 2],
) -> Result<Vec<SheetPrimitive>, DrawError> {
    if !sheet_origin_mm[0].is_finite() || !sheet_origin_mm[1].is_finite() {
        return Err(DrawError::InvalidSheet(
            "dimension sheet_origin_mm must be finite".to_owned(),
        ));
    }
    if chain.ticks.len() < 2 {
        return Err(DrawError::InvalidDimension(format!(
            "dimension chain '{}' requires at least 2 ticks, got {}",
            chain.id,
            chain.ticks.len()
        )));
    }
    if !chain.offset_mm.is_finite() {
        return Err(DrawError::InvalidDimension(format!(
            "dimension chain '{}' offset_mm must be finite",
            chain.id
        )));
    }

    let mut pts_mm = Vec::with_capacity(chain.ticks.len());
    for tick in &chain.ticks {
        let (p2, _) = view.project_point(tick.world_point)?;
        pts_mm.push(world_2d_to_sheet_mm(p2, scale, sheet_origin_mm));
    }

    // Determine primary unit axis from the first non-coincident tick pair.
    let mut axis_vec = [0.0_f64, 0.0_f64];
    let (Some(&first), Some(&last)) = (pts_mm.first(), pts_mm.last()) else {
        return Err(DrawError::InvalidDimension(format!(
            "dimension chain '{}' requires at least 2 ticks",
            chain.id
        )));
    };
    let end_dx = last[0] - first[0];
    let end_dy = last[1] - first[1];
    if end_dx.hypot(end_dy) > 1e-6 {
        axis_vec = [end_dx, end_dy];
    } else {
        for pair in pts_mm.windows(2) {
            if let [pa, pb] = pair {
                let dx = pb[0] - pa[0];
                let dy = pb[1] - pa[1];
                if dx.hypot(dy) > 1e-6 {
                    axis_vec = [dx, dy];
                    break;
                }
            }
        }
    }

    let axis_len = axis_vec[0].hypot(axis_vec[1]);
    if axis_len <= 1e-6 {
        return Err(DrawError::InvalidDimension(format!(
            "dimension chain '{}' has zero projected span",
            chain.id
        )));
    }

    let u = [axis_vec[0] / axis_len, axis_vec[1] / axis_len];
    let n = [-u[1], u[0]];
    let off = [n[0] * chain.offset_mm, n[1] * chain.offset_mm];

    let mut s_vals = Vec::with_capacity(pts_mm.len());
    let mut dim_pts = Vec::with_capacity(pts_mm.len());
    let mut s_min = f64::INFINITY;
    let mut s_max = f64::NEG_INFINITY;

    for &p in &pts_mm {
        let s = (p[0] - first[0]) * u[0] + (p[1] - first[1]) * u[1];
        s_min = s_min.min(s);
        s_max = s_max.max(s);
        s_vals.push(s);
        dim_pts.push([first[0] + off[0] + u[0] * s, first[1] + off[1] + u[1] * s]);
    }

    let mut out = Vec::with_capacity(chain.ticks.len() * 4);

    // 1. Extension lines from each measured point to slightly past the dimension line.
    for (&tick_mm, &dim_pt) in pts_mm.iter().zip(dim_pts.iter()) {
        let dx = dim_pt[0] - tick_mm[0];
        let dy = dim_pt[1] - tick_mm[1];
        let dist = dx.hypot(dy);
        if dist > 1e-6 {
            let ext_u = [dx / dist, dy / dist];
            let gap = if dist > 3.0 { 1.0 } else { 0.0 };
            let ext_a = [tick_mm[0] + ext_u[0] * gap, tick_mm[1] + ext_u[1] * gap];
            let ext_b = [dim_pt[0] + ext_u[0] * 2.0, dim_pt[1] + ext_u[1] * 2.0];
            out.push(SheetPrimitive::Line {
                a: ext_a,
                b: ext_b,
                layer: chain.layer,
            });
        }
    }

    // 2. Main continuous dimension line extending 2 mm past end ticks.
    let line_a = [
        first[0] + off[0] + u[0] * (s_min - 2.0),
        first[1] + off[1] + u[1] * (s_min - 2.0),
    ];
    let line_b = [
        first[0] + off[0] + u[0] * (s_max + 2.0),
        first[1] + off[1] + u[1] * (s_max + 2.0),
    ];
    out.push(SheetPrimitive::Line {
        a: line_a,
        b: line_b,
        layer: chain.layer,
    });

    // 3. 45-degree architectural slash ticks at every station.
    let slash_dir = [(u[0] + n[0]) * FRAC_1_SQRT_2, (u[1] + n[1]) * FRAC_1_SQRT_2];
    let slash_half = 1.5_f64;
    for &dim_pt in &dim_pts {
        out.push(SheetPrimitive::Line {
            a: [
                dim_pt[0] - slash_dir[0] * slash_half,
                dim_pt[1] - slash_dir[1] * slash_half,
            ],
            b: [
                dim_pt[0] + slash_dir[0] * slash_half,
                dim_pt[1] + slash_dir[1] * slash_half,
            ],
            layer: chain.layer,
        });
    }

    // 4. Exact metric/mm span labels for consecutive tick pairs.
    let text_n_offset = if chain.offset_mm >= 0.0 { 1.5 } else { -3.8 };
    for ((tick_pair, s_pair), dim_pair) in chain
        .ticks
        .windows(2)
        .zip(s_vals.windows(2))
        .zip(dim_pts.windows(2))
    {
        let ([ta, tb], [sa, sb], [da, db]) = (tick_pair, s_pair, dim_pair) else {
            continue;
        };
        let span_mm_sheet = (sb - sa).abs();
        if span_mm_sheet <= 1e-6 {
            continue;
        }
        let wa = ta.world_point;
        let wb = tb.world_point;
        let world_span_m =
            ((wb[0] - wa[0]).powi(2) + (wb[1] - wa[1]).powi(2) + (wb[2] - wa[2]).powi(2)).sqrt();

        let label = if let Some(override_lbl) = tb.label.as_ref() {
            override_lbl.clone()
        } else if chain.ticks.len() == 2
            && let Some(override_lbl) = ta.label.as_ref()
        {
            override_lbl.clone()
        } else {
            format_metric_span(world_span_m)
        };

        let mid_pt = [
            0.5 * (da[0] + db[0]) + n[0] * text_n_offset,
            0.5 * (da[1] + db[1]) + n[1] * text_n_offset,
        ];
        out.push(SheetPrimitive::Text {
            pos: mid_pt,
            height_mm: 2.5,
            content: label,
            layer: chain.layer,
            align: TextAlign::Center,
        });
    }

    Ok(out)
}

/// Configuration options for [`project_grid_axes_with_options`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GridOptions {
    /// When `true`, places circular datum bubbles and labels at both ends of each projected grid line.
    pub dual_bubbles: bool,
}

/// Extracts [`NodePayload::GridAxis`] datums from `pig`, projects grid lines clipped to
/// `sheet_bounds`, and emits circular grid bubbles with centered labels on [`DrawingLayer::Grid`].
pub fn project_grid_axes(
    pig: &PigGraph,
    view: &ViewProjection,
    scale: DrawingScale,
    sheet_origin_mm: [f64; 2],
    sheet_bounds: Aabb2,
) -> Result<Vec<SheetPrimitive>, DrawError> {
    project_grid_axes_with_options(
        pig,
        view,
        scale,
        sheet_origin_mm,
        sheet_bounds,
        GridOptions::default(),
    )
}

/// Extracts [`NodePayload::GridAxis`] datums from `pig`, projects grid lines clipped to
/// `sheet_bounds`, and emits single-end or dual-end grid bubbles per `options`.
pub fn project_grid_axes_with_options(
    pig: &PigGraph,
    view: &ViewProjection,
    scale: DrawingScale,
    sheet_origin_mm: [f64; 2],
    sheet_bounds: Aabb2,
    options: GridOptions,
) -> Result<Vec<SheetPrimitive>, DrawError> {
    if !sheet_origin_mm[0].is_finite() || !sheet_origin_mm[1].is_finite() {
        return Err(DrawError::InvalidSheet(
            "grid sheet_origin_mm must be finite".to_owned(),
        ));
    }

    const BUBBLE_RADIUS_MM: f64 = 4.0;
    const TEXT_HEIGHT_MM: f64 = 3.0;

    let mut out = Vec::new();
    let clip_box = inset_clip_bounds(sheet_bounds, BUBBLE_RADIUS_MM);

    for node in pig.nodes().values() {
        let NodePayload::GridAxis { start, end, label } = &node.payload else {
            continue;
        };

        let (a2, _) = view.project_point([start[0], start[1], 0.0])?;
        let (b2, _) = view.project_point([end[0], end[1], 0.0])?;
        let a_mm = world_2d_to_sheet_mm(a2, scale, sheet_origin_mm);
        let b_mm = world_2d_to_sheet_mm(b2, scale, sheet_origin_mm);

        let dx = b_mm[0] - a_mm[0];
        let dy = b_mm[1] - a_mm[1];
        let len = dx.hypot(dy);

        if len > 1e-6 {
            let clipped = if let Some(bounds) = clip_box {
                clip_segment_to_aabb(a_mm, b_mm, bounds)
            } else {
                Some((a_mm, b_mm))
            };
            let Some((p0, p1)) = clipped else {
                continue;
            };
            let seg_dx = p1[0] - p0[0];
            let seg_dy = p1[1] - p0[1];
            let seg_len = seg_dx.hypot(seg_dy);
            if seg_len <= 1e-6 {
                continue;
            }
            let u = [seg_dx / seg_len, seg_dy / seg_len];
            out.push(SheetPrimitive::Line {
                a: p0,
                b: p1,
                layer: DrawingLayer::Grid,
            });
            if options.dual_bubbles {
                let start_bubble = [
                    p0[0] - u[0] * BUBBLE_RADIUS_MM,
                    p0[1] - u[1] * BUBBLE_RADIUS_MM,
                ];
                emit_grid_bubble(
                    &mut out,
                    start_bubble,
                    BUBBLE_RADIUS_MM,
                    TEXT_HEIGHT_MM,
                    label,
                );
            }
            let end_bubble = [
                p1[0] + u[0] * BUBBLE_RADIUS_MM,
                p1[1] + u[1] * BUBBLE_RADIUS_MM,
            ];
            emit_grid_bubble(
                &mut out,
                end_bubble,
                BUBBLE_RADIUS_MM,
                TEXT_HEIGHT_MM,
                label,
            );
        } else if let Some(bounds) = clip_box {
            // Elevation/section looking straight along a grid line projects to a vertical datum line.
            if (bounds.min[0]..=bounds.max[0]).contains(&a_mm[0]) && bounds.max[1] > bounds.min[1] {
                let p0 = [a_mm[0], bounds.min[1]];
                let p1 = [a_mm[0], bounds.max[1]];
                out.push(SheetPrimitive::Line {
                    a: p0,
                    b: p1,
                    layer: DrawingLayer::Grid,
                });
                if options.dual_bubbles {
                    emit_grid_bubble(
                        &mut out,
                        [a_mm[0], bounds.min[1] - BUBBLE_RADIUS_MM],
                        BUBBLE_RADIUS_MM,
                        TEXT_HEIGHT_MM,
                        label,
                    );
                }
                emit_grid_bubble(
                    &mut out,
                    [a_mm[0], bounds.max[1] + BUBBLE_RADIUS_MM],
                    BUBBLE_RADIUS_MM,
                    TEXT_HEIGHT_MM,
                    label,
                );
            }
        }
    }

    Ok(out)
}

fn emit_grid_bubble(
    out: &mut Vec<SheetPrimitive>,
    bubble_center: [f64; 2],
    bubble_radius: f64,
    text_height: f64,
    label: &str,
) {
    out.push(SheetPrimitive::Circle {
        center: bubble_center,
        radius: bubble_radius,
        layer: DrawingLayer::Grid,
    });
    out.push(SheetPrimitive::Text {
        pos: [bubble_center[0], bubble_center[1] - 0.35 * text_height],
        height_mm: text_height,
        content: label.to_owned(),
        layer: DrawingLayer::Grid,
        align: TextAlign::Center,
    });
}

/// Builds deterministic 3D [`DimensionChain`] definitions for orthogonal grid-axis bays
/// and wall overall/opening spans on [`DrawingLayer::Dim`].
#[must_use]
pub fn build_auto_dimension_chains(
    pig: Option<&PigGraph>,
    walls: &[WallSpec],
) -> Vec<DimensionChain> {
    let combined_walls = collect_symbolic_walls(walls, pig);
    build_auto_dimension_chains_with_walls(pig, &combined_walls)
}

fn build_auto_dimension_chains_with_walls(
    pig: Option<&PigGraph>,
    combined_walls: &[WallSpec],
) -> Vec<DimensionChain> {
    let mut chains = Vec::new();

    if let Some(graph) = pig {
        append_grid_auto_chains(graph, &mut chains);
    }

    for wall in combined_walls {
        append_wall_auto_chains(wall, &mut chains);
    }

    chains
}

/// Automatically generates and projects orthogonal grid-axis dimension chains and wall
/// overall/opening dimension chains on [`DrawingLayer::Dim`].
pub fn auto_dimension_chains(
    pig: Option<&PigGraph>,
    walls: &[WallSpec],
    view: &ViewProjection,
    scale: DrawingScale,
    sheet_origin_mm: [f64; 2],
) -> Result<Vec<SheetPrimitive>, DrawError> {
    if !sheet_origin_mm[0].is_finite() || !sheet_origin_mm[1].is_finite() {
        return Err(DrawError::InvalidSheet(
            "auto_dimension_chains sheet_origin_mm must be finite".to_owned(),
        ));
    }

    let combined_walls = collect_symbolic_walls(walls, pig);
    let mut chains = build_auto_dimension_chains_with_walls(pig, &combined_walls);
    if matches!(view.kind(), ViewKind::Section | ViewKind::Elevation) {
        for wall in &combined_walls {
            if wall.height_m.is_finite() && wall.height_m > 1e-6 {
                chains.push(DimensionChain {
                    id: format!("wall-{}-height", wall.id),
                    ticks: vec![
                        DimensionTick {
                            label: None,
                            world_point: [wall.start[0], wall.start[1], wall.base_elevation_m],
                            anchor: None,
                        },
                        DimensionTick {
                            label: None,
                            world_point: [
                                wall.start[0],
                                wall.start[1],
                                wall.base_elevation_m + wall.height_m,
                            ],
                            anchor: None,
                        },
                    ],
                    offset_mm: 8.0,
                    layer: DrawingLayer::Dim,
                });
            }
        }
    }

    let mut out = Vec::new();
    for chain in &chains {
        match project_dimension_chain(chain, view, scale, sheet_origin_mm) {
            Ok(prims) => out.extend(prims),
            // Skip chains whose ticks collapse along the view direction (for example in section/elevation).
            Err(DrawError::InvalidDimension(_)) => {}
            Err(err) => return Err(err),
        }
    }
    Ok(out)
}

fn append_grid_auto_chains(graph: &PigGraph, out: &mut Vec<DimensionChain>) {
    struct GridEntry {
        u: [f64; 2],
        n_pos: [f64; 2],
        station: f64,
        u_min: f64,
    }

    let mut families: BTreeMap<(i64, i64), Vec<GridEntry>> = BTreeMap::new();
    for node in graph.nodes().values() {
        let NodePayload::GridAxis { start, end, .. } = &node.payload else {
            continue;
        };
        let dx = end[0] - start[0];
        let dy = end[1] - start[1];
        let len = dx.hypot(dy);
        if !len.is_finite() || len <= 1e-6 {
            continue;
        }
        let mut ux = dx / len;
        let mut uy = dy / len;
        if ux < -1e-6 || (ux.abs() <= 1e-6 && uy < 0.0) {
            ux = -ux;
            uy = -uy;
        }
        let mut nx = -uy;
        let mut ny = ux;
        if nx < -1e-6 || (nx.abs() <= 1e-6 && ny < 0.0) {
            nx = -nx;
            ny = -ny;
        }
        let station = start[0] * nx + start[1] * ny;
        let ua = start[0] * ux + start[1] * uy;
        let ub = end[0] * ux + end[1] * uy;
        let key = ((nx * 1e6).round() as i64, (ny * 1e6).round() as i64);
        families.entry(key).or_default().push(GridEntry {
            u: [ux, uy],
            n_pos: [nx, ny],
            station,
            u_min: ua.min(ub),
        });
    }

    for (fam_idx, entries) in families.values().enumerate() {
        if entries.len() < 2 {
            continue;
        }
        let Some(first_entry) = entries.first() else {
            continue;
        };
        let u = first_entry.u;
        let n_pos = first_entry.n_pos;
        let u_min = entries
            .iter()
            .map(|e| e.u_min)
            .fold(f64::INFINITY, f64::min);

        let mut stations: Vec<f64> = entries.iter().map(|e| e.station).collect();
        stations.sort_by(f64::total_cmp);
        stations.dedup_by(|a, b| (*a - *b).abs() <= 1e-5);
        if stations.len() < 2 {
            continue;
        }

        // Normal of chain along +n_pos is [-n_pos[1], n_pos[0]]. Offset toward -u outside grid lines.
        let chain_n = [-n_pos[1], n_pos[0]];
        let sign = if chain_n[0] * u[0] + chain_n[1] * u[1] >= 0.0 {
            -1.0
        } else {
            1.0
        };

        let make_tick = |s: f64| DimensionTick {
            label: None,
            world_point: [
                s * n_pos[0] + u_min * u[0],
                s * n_pos[1] + u_min * u[1],
                0.0,
            ],
            anchor: None,
        };

        let ticks: Vec<DimensionTick> = stations.iter().copied().map(make_tick).collect();
        out.push(DimensionChain {
            id: format!("grid-{fam_idx}-bays"),
            ticks,
            offset_mm: sign * 12.0,
            layer: DrawingLayer::Dim,
        });

        if stations.len() >= 3
            && let (Some(&s_first), Some(&s_last)) = (stations.first(), stations.last())
        {
            out.push(DimensionChain {
                id: format!("grid-{fam_idx}-overall"),
                ticks: vec![make_tick(s_first), make_tick(s_last)],
                offset_mm: sign * 20.0,
                layer: DrawingLayer::Dim,
            });
        }
    }
}

fn append_wall_auto_chains(wall: &WallSpec, out: &mut Vec<DimensionChain>) {
    let dx = wall.end[0] - wall.start[0];
    let dy = wall.end[1] - wall.start[1];
    let len = dx.hypot(dy);
    if !len.is_finite() || len <= 1e-6 {
        return;
    }
    let total_t = wall.assembly.total_thickness_m();
    if !total_t.is_finite() || total_t <= 0.0 {
        return;
    }

    let u = [dx / len, dy / len];
    let n = [-u[1], u[0]];
    let half_t = 0.5 * total_t;

    let pt_at = |s: f64| -> [f64; 3] {
        [
            wall.start[0] + s * u[0] - half_t * n[0],
            wall.start[1] + s * u[1] - half_t * n[1],
            wall.base_elevation_m,
        ]
    };

    let overall_chain = |offset_mm: f64| DimensionChain {
        id: format!("wall-{}-overall", wall.id),
        ticks: vec![
            DimensionTick {
                label: None,
                world_point: pt_at(0.0),
                anchor: None,
            },
            DimensionTick {
                label: None,
                world_point: pt_at(len),
                anchor: None,
            },
        ],
        offset_mm,
        layer: DrawingLayer::Dim,
    };

    if wall.openings.is_empty() {
        out.push(overall_chain(-8.0));
        return;
    }

    let mut stations = vec![0.0_f64, len];
    for op in &wall.openings {
        let s0 = op.offset_along_m.clamp(0.0, len);
        let s1 = (op.offset_along_m + op.width_m).clamp(0.0, len);
        stations.push(s0);
        stations.push(s1);
    }
    stations.sort_by(f64::total_cmp);
    stations.dedup_by(|a, b| (*a - *b).abs() <= 1e-5);

    if stations.len() >= 2 {
        out.push(DimensionChain {
            id: format!("wall-{}-openings", wall.id),
            ticks: stations
                .into_iter()
                .map(|s| DimensionTick {
                    label: None,
                    world_point: pt_at(s),
                    anchor: None,
                })
                .collect(),
            offset_mm: -8.0,
            layer: DrawingLayer::Dim,
        });
    }

    out.push(overall_chain(-14.0));
}

fn format_metric_span(span_m: f64) -> String {
    if span_m >= 1.0 - 1e-9 {
        format!("{span_m:.3} m")
    } else {
        let mm = span_m * 1000.0;
        if (mm - mm.round()).abs() < 0.05 {
            format!("{} mm", mm.round() as i64)
        } else {
            format!("{mm:.1} mm")
        }
    }
}

fn inset_clip_bounds(sheet_bounds: Aabb2, bubble_radius: f64) -> Option<Aabb2> {
    if sheet_bounds.is_empty() {
        return None;
    }
    let pad = 2.0 * bubble_radius;
    let w = sheet_bounds.max[0] - sheet_bounds.min[0];
    let h = sheet_bounds.max[1] - sheet_bounds.min[1];
    if w > 3.0 * pad && h > 3.0 * pad {
        Some(Aabb2 {
            min: [sheet_bounds.min[0] + pad, sheet_bounds.min[1] + pad],
            max: [sheet_bounds.max[0] - pad, sheet_bounds.max[1] - pad],
        })
    } else {
        Some(sheet_bounds)
    }
}

/// Liang-Barsky 2D line segment clipping against an axis-aligned bounding box.
fn clip_segment_to_aabb(a: [f64; 2], b: [f64; 2], box2: Aabb2) -> Option<([f64; 2], [f64; 2])> {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;

    let checks = [
        (-dx, a[0] - box2.min[0]),
        (dx, box2.max[0] - a[0]),
        (-dy, a[1] - box2.min[1]),
        (dy, box2.max[1] - a[1]),
    ];

    for (p, q) in checks {
        if p.abs() <= 1e-12 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                t0 = t0.max(r);
            } else {
                t1 = t1.min(r);
            }
            if t0 > t1 {
                return None;
            }
        }
    }

    Some((
        [a[0] + t0 * dx, a[1] + t0 * dy],
        [a[0] + t1 * dx, a[1] + t1 * dy],
    ))
}

#[cfg(test)]
mod tests {
    use aecr_arch::{LayerFunction, OpeningKind, OpeningSpec, WallAssembly, WallLayer, WallSpec};
    use aecr_cost::WorkSection;
    use aecr_pig::{
        ContentHash, DatumAnchor, ElementGuid, NodeId, NodeKind, NodePayload, PigGraph, PigNode,
    };
    use cadr::hlr::{Aabb2, ViewProjection};

    use super::{
        DimensionChain, DimensionTick, GridOptions, auto_dimension_chains, project_dimension_chain,
        project_grid_axes, project_grid_axes_with_options,
    };
    use crate::error::DrawError;
    use crate::layers::DrawingLayer;
    use crate::paper::{DrawingScale, SheetPrimitive};

    #[test]
    fn dimension_chain_emits_lines_ticks_and_metric_mm_labels() -> Result<(), DrawError> {
        let chain = DimensionChain {
            id: "D1".to_owned(),
            ticks: vec![
                DimensionTick {
                    label: None,
                    world_point: [0.0, 0.0, 0.0],
                    anchor: None,
                },
                DimensionTick {
                    label: None,
                    world_point: [0.85, 0.0, 0.0],
                    anchor: None,
                },
                DimensionTick {
                    label: None,
                    world_point: [4.35, 0.0, 0.0],
                    anchor: None,
                },
            ],
            offset_mm: -8.0,
            layer: DrawingLayer::Dim,
        };

        let view = ViewProjection::plan([0.0, 0.0, 0.0], 20.0)?;
        let prims =
            project_dimension_chain(&chain, &view, DrawingScale::scale_1_100(), [40.0, 60.0])?;

        let texts: Vec<&str> = prims
            .iter()
            .filter_map(|p| match p {
                SheetPrimitive::Text { content, .. } => Some(content.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["850 mm", "3.500 m"]);

        let lines_count = prims
            .iter()
            .filter(|p| {
                matches!(
                    p,
                    SheetPrimitive::Line {
                        layer: DrawingLayer::Dim,
                        ..
                    }
                )
            })
            .count();
        // 3 extension lines + 1 main dimension line + 3 45-deg slash ticks = 7 lines
        assert_eq!(lines_count, 7);
        Ok(())
    }

    #[test]
    fn grid_axes_project_lines_bubbles_and_labels_from_pig() -> Result<(), DrawError> {
        let mut pig = PigGraph::new();
        pig.insert_node(PigNode {
            id: NodeId(1),
            guid: ElementGuid::from_seed(b"grid-a"),
            name: "Grid A".to_owned(),
            kind: NodeKind::Datum,
            inputs: vec![],
            anchors: vec![],
            payload: NodePayload::GridAxis {
                start: [-1.0, 0.0],
                end: [7.0, 0.0],
                label: "A".to_owned(),
            },
            content_hash: ContentHash::ZERO,
        })?;
        pig.insert_node(PigNode {
            id: NodeId(2),
            guid: ElementGuid::from_seed(b"grid-1"),
            name: "Grid 1".to_owned(),
            kind: NodeKind::Datum,
            inputs: vec![],
            anchors: vec![],
            payload: NodePayload::GridAxis {
                start: [0.0, -1.0],
                end: [0.0, 5.0],
                label: "1".to_owned(),
            },
            content_hash: ContentHash::ZERO,
        })?;

        let view = ViewProjection::plan([3.0, 2.0, 0.0], 20.0)?;
        let bounds = Aabb2 {
            min: [20.0, 10.0],
            max: [410.0, 287.0],
        };
        let prims = project_grid_axes(
            &pig,
            &view,
            DrawingScale::scale_1_100(),
            [100.0, 100.0],
            bounds,
        )?;

        let circle_count = prims
            .iter()
            .filter(|p| {
                matches!(
                    p,
                    SheetPrimitive::Circle {
                        layer: DrawingLayer::Grid,
                        ..
                    }
                )
            })
            .count();
        let labels: Vec<&str> = prims
            .iter()
            .filter_map(|p| match p {
                SheetPrimitive::Text {
                    content,
                    layer: DrawingLayer::Grid,
                    ..
                } => Some(content.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(circle_count, 2);
        assert_eq!(labels, vec!["A", "1"]);
        Ok(())
    }

    #[test]
    fn rejects_single_tick_dimension_chain() -> Result<(), DrawError> {
        let chain = DimensionChain {
            id: "BAD".to_owned(),
            ticks: vec![DimensionTick {
                label: None,
                world_point: [0.0, 0.0, 0.0],
                anchor: None,
            }],
            offset_mm: 5.0,
            layer: DrawingLayer::Dim,
        };
        let view = ViewProjection::plan([0.0, 0.0, 0.0], 10.0)?;
        let err = project_dimension_chain(&chain, &view, DrawingScale::scale_1_100(), [0.0, 0.0]);
        assert!(matches!(err, Err(DrawError::InvalidDimension(_))));
        Ok(())
    }

    #[test]
    fn dual_bubbles_and_auto_dimension_chains_cover_grids_and_walls() -> Result<(), DrawError> {
        let mut pig = PigGraph::new();
        for (id, name, start, end, label) in [
            (1, "Grid A", [-1.0, 0.0], [9.0, 0.0], "A"),
            (2, "Grid B", [-1.0, 5.0], [9.0, 5.0], "B"),
            (3, "Grid 1", [0.0, -1.0], [0.0, 6.0], "1"),
            (4, "Grid 2", [4.0, -1.0], [4.0, 6.0], "2"),
            (5, "Grid 3", [8.0, -1.0], [8.0, 6.0], "3"),
        ] {
            pig.insert_node(PigNode {
                id: NodeId(id),
                guid: ElementGuid::from_seed(name.as_bytes()),
                name: name.to_owned(),
                kind: NodeKind::Datum,
                inputs: vec![],
                anchors: vec![],
                payload: NodePayload::GridAxis {
                    start,
                    end,
                    label: label.to_owned(),
                },
                content_hash: ContentHash::ZERO,
            })?;
        }

        let view = ViewProjection::plan([4.0, 2.5, 0.0], 20.0)?;
        let bounds = Aabb2 {
            min: [20.0, 10.0],
            max: [410.0, 287.0],
        };
        let dual_prims = project_grid_axes_with_options(
            &pig,
            &view,
            DrawingScale::scale_1_100(),
            [150.0, 120.0],
            bounds,
            GridOptions { dual_bubbles: true },
        )?;
        let bubble_count = dual_prims
            .iter()
            .filter(|p| {
                matches!(
                    p,
                    SheetPrimitive::Circle {
                        layer: DrawingLayer::Grid,
                        ..
                    }
                )
            })
            .count();
        // 5 grid axes * 2 bubbles each = 10 circles.
        assert_eq!(bubble_count, 10);

        let wall = WallSpec {
            id: "W-AUTO".to_owned(),
            guid: ElementGuid::from_seed(b"w-auto"),
            start: [0.0, 0.0],
            end: [8.0, 0.0],
            base_anchor: DatumAnchor::LevelDatum {
                level_id: NodeId(10),
                elevation_offset_m: 0.0,
            },
            top_anchor: None,
            start_grid: None,
            end_grid: None,
            base_elevation_m: 0.0,
            height_m: 3.0,
            assembly: WallAssembly {
                name: "200mm Wall".to_owned(),
                layers: vec![WallLayer::new(
                    "Core",
                    LayerFunction::Core,
                    0.20,
                    "Concrete",
                )],
            },
            openings: vec![OpeningSpec {
                id: "WIN-AUTO".to_owned(),
                guid: ElementGuid::from_seed(b"win-auto"),
                host_wall_id: "W-AUTO".to_owned(),
                kind: OpeningKind::Window {
                    glazing_ratio: 0.8,
                    openable_vent_ratio: 0.5,
                },
                offset_along_m: 2.0,
                width_m: 1.5,
                sill_m: 0.9,
                head_m: 2.1,
                frame_depth_m: 0.12,
                rate_code: "ISO-WIN".to_owned(),
                phase: None,
            }],
            work_section: WorkSection::BrickworkAndBlockwork,
            rate_code: "ISO-CONC".to_owned(),
            phase: None,
        };

        let dim_prims = auto_dimension_chains(
            Some(&pig),
            &[wall],
            &view,
            DrawingScale::scale_1_100(),
            [150.0, 120.0],
        )?;
        assert!(!dim_prims.is_empty());
        assert!(dim_prims.iter().all(|p| p.layer() == DrawingLayer::Dim));

        let texts: Vec<&str> = dim_prims
            .iter()
            .filter_map(|p| match p {
                SheetPrimitive::Text { content, .. } => Some(content.as_str()),
                _ => None,
            })
            .collect();
        for expected in [
            "4.000 m", "5.000 m", "8.000 m", "2.000 m", "1.500 m", "4.500 m",
        ] {
            assert!(
                texts.contains(&expected),
                "missing expected auto-dim label {expected} in {texts:?}"
            );
        }
        Ok(())
    }
}
