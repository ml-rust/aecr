//! Associative 2D dimension chains and `PigGraph` structural grid axis projection.

use std::f64::consts::FRAC_1_SQRT_2;

use aecr_pig::{DatumAnchor, NodePayload, PigGraph};
use cadr::hlr::{Aabb2, ViewProjection};
use serde::{Deserialize, Serialize};

use crate::error::DrawError;
use crate::layers::DrawingLayer;
use crate::paper::{DrawingScale, SheetPrimitive, TextAlign, world_2d_to_sheet_mm};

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

/// Extracts [`NodePayload::GridAxis`] datums from `pig`, projects grid lines clipped to
/// `sheet_bounds`, and emits circular grid bubbles with centered labels on [`DrawingLayer::Grid`].
pub fn project_grid_axes(
    pig: &PigGraph,
    view: &ViewProjection,
    scale: DrawingScale,
    sheet_origin_mm: [f64; 2],
    sheet_bounds: Aabb2,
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
            let bubble_center = [
                p1[0] + u[0] * BUBBLE_RADIUS_MM,
                p1[1] + u[1] * BUBBLE_RADIUS_MM,
            ];

            emit_grid_axis_primitives(
                &mut out,
                p0,
                p1,
                bubble_center,
                BUBBLE_RADIUS_MM,
                TEXT_HEIGHT_MM,
                label,
            );
        } else if let Some(bounds) = clip_box {
            // Elevation/section looking straight along a grid line projects to a vertical datum line.
            if (bounds.min[0]..=bounds.max[0]).contains(&a_mm[0]) && bounds.max[1] > bounds.min[1] {
                let p0 = [a_mm[0], bounds.min[1]];
                let p1 = [a_mm[0], bounds.max[1]];
                let bubble_center = [a_mm[0], bounds.max[1] + BUBBLE_RADIUS_MM];
                emit_grid_axis_primitives(
                    &mut out,
                    p0,
                    p1,
                    bubble_center,
                    BUBBLE_RADIUS_MM,
                    TEXT_HEIGHT_MM,
                    label,
                );
            }
        }
    }

    Ok(out)
}

fn emit_grid_axis_primitives(
    out: &mut Vec<SheetPrimitive>,
    p0: [f64; 2],
    p1: [f64; 2],
    bubble_center: [f64; 2],
    bubble_radius: f64,
    text_height: f64,
    label: &str,
) {
    out.push(SheetPrimitive::Line {
        a: p0,
        b: p1,
        layer: DrawingLayer::Grid,
    });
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
    use aecr_pig::{ContentHash, ElementGuid, NodeId, NodeKind, NodePayload, PigGraph, PigNode};
    use cadr::hlr::{Aabb2, ViewProjection};

    use super::{DimensionChain, DimensionTick, project_dimension_chain, project_grid_axes};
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
}
