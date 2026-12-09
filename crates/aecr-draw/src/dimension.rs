//! Associative 2D dimension chains and `PigGraph` structural grid axis projection.

use std::collections::BTreeMap;
use std::f64::consts::FRAC_1_SQRT_2;

use aecr_arch::{LayerFunction, WallSpec};
use aecr_pig::{
    ActorId, Command, CommandBus, CommandRecord, DatumAnchor, ElementGuid, NodeId, NodeKind,
    NodePayload, PigError, PigGraph,
};
use cadr::hlr::{Aabb2, ViewKind, ViewProjection};
use serde::{Deserialize, Serialize};

use crate::error::DrawError;
use crate::layers::DrawingLayer;
use crate::paper::{DrawingScale, SheetPrimitive, TextAlign, world_2d_to_sheet_mm};
use crate::symbolic::collect_symbolic_walls;

/// Reference face or plane across a multi-layer compound [`WallSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum WallLayerSide {
    /// Outermost exterior finish face (`-0.5 * total_thickness`).
    ExteriorFace,
    /// Outermost interior finish face (`+0.5 * total_thickness`).
    InteriorFace,
    /// Exterior face of the structural/masonry core boundary.
    CoreExteriorFace,
    /// Interior face of the structural/masonry core boundary.
    CoreInteriorFace,
    /// Geometric wall centerline (`0.0`).
    Centerline,
}

impl WallLayerSide {
    /// Returns the canonical human-readable name for this wall reference side.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ExteriorFace => "ExteriorFace",
            Self::InteriorFace => "InteriorFace",
            Self::CoreExteriorFace => "CoreExteriorFace",
            Self::CoreInteriorFace => "CoreInteriorFace",
            Self::Centerline => "Centerline",
        }
    }

    /// Returns all five wall reference sides in standard witness cycling order.
    #[must_use]
    pub const fn cycle_order() -> [Self; 5] {
        [
            Self::ExteriorFace,
            Self::CoreExteriorFace,
            Self::Centerline,
            Self::CoreInteriorFace,
            Self::InteriorFace,
        ]
    }
}

/// Associative geometric reference target snapped by a [`DimensionTick`] or [`WitnessHandle`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DimensionSnapTarget {
    /// Semantic datum anchor (grid axis, grid intersection, level, centerline, opening, or face).
    Datum(DatumAnchor),
    /// Face of a structural column node (`BoxSolid`, `CylinderSolid`, or `CustomJson`) along `face_normal`.
    StructuralColumnFace {
        /// Target column node identifier in [`PigGraph`].
        node_id: NodeId,
        /// Outward unit face normal `[nx, ny, nz]` selecting the snapped face.
        face_normal: [f64; 3],
    },
    /// Specific finish/core face or centerline on a multi-layer compound [`WallSpec`].
    CompoundWallLayer {
        /// Identifier of the target [`WallSpec::id`].
        wall_id: String,
        /// Reference layer side across the wall assembly.
        side: WallLayerSide,
        /// Distance along the wall centerline from `wall.start` in meters.
        station_m: f64,
        /// World elevation `Z` in meters.
        elevation_m: f64,
    },
    /// Named reference plane hosted on a parametric family or datum node.
    FamilyReferencePlane {
        /// Host family or datum plane node identifier in [`PigGraph`].
        node_id: NodeId,
        /// Reference plane name (for example, `"Center (Left/Right)"` or `"Sill"`).
        plane_name: String,
    },
    /// Point on an element inside a linked federated model.
    LinkedModelElement {
        /// Federated link identifier (for example, `"LINK-STR"`).
        link_id: String,
        /// Persistent IFC GlobalId of the element inside the linked model.
        element_guid: ElementGuid,
        /// Point in the linked model's local coordinate frame `[x, y, z]` in meters.
        local_point: [f64; 3],
    },
}

/// Single measurement station along an architectural [`DimensionChain`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DimensionTick {
    /// Optional explicit label overriding the auto-formatted span measurement.
    pub label: Option<String>,
    /// 3D world-space tick point in meters.
    pub world_point: [f64; 3],
    /// Optional semantic datum anchor linking this tick to a `PigGraph` entity.
    pub anchor: Option<DatumAnchor>,
    /// Optional associative snap target resolved dynamically during sheet rebuild.
    #[serde(default)]
    pub snap_target: Option<DimensionSnapTarget>,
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
                            snap_target: None,
                        },
                        DimensionTick {
                            label: None,
                            world_point: [
                                wall.start[0],
                                wall.start[1],
                                wall.base_elevation_m + wall.height_m,
                            ],
                            anchor: None,
                            snap_target: None,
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
            snap_target: None,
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
                snap_target: None,
            },
            DimensionTick {
                label: None,
                world_point: pt_at(len),
                anchor: None,
                snap_target: None,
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
                    snap_target: None,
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

/// Computes the signed lateral offset from a wall centerline for `side` in meters.
#[must_use]
fn wall_layer_side_offset_m(wall: &WallSpec, side: WallLayerSide) -> f64 {
    let total_t = wall.assembly.total_thickness_m();
    let half_t = 0.5 * total_t;
    match side {
        WallLayerSide::ExteriorFace => -half_t,
        WallLayerSide::InteriorFace => half_t,
        WallLayerSide::Centerline => 0.0,
        WallLayerSide::CoreExteriorFace => {
            let mut offset = -half_t;
            for layer in &wall.assembly.layers {
                if layer.function == LayerFunction::Core {
                    return offset;
                }
                offset += layer.thickness_m;
            }
            -half_t
        }
        WallLayerSide::CoreInteriorFace => {
            let mut offset = -half_t;
            let mut last_core_end = None;
            for layer in &wall.assembly.layers {
                offset += layer.thickness_m;
                if layer.function == LayerFunction::Core {
                    last_core_end = Some(offset);
                }
            }
            last_core_end.unwrap_or(half_t)
        }
    }
}

/// Evaluates a 3D world point on `wall` at longitudinal `station_m`, `side`, and `elevation_m`.
fn wall_point_at(
    wall: &WallSpec,
    side: WallLayerSide,
    station_m: f64,
    elevation_m: f64,
) -> Option<[f64; 3]> {
    let dx = wall.end[0] - wall.start[0];
    let dy = wall.end[1] - wall.start[1];
    let len = dx.hypot(dy);
    if !len.is_finite() || len <= 1e-9 {
        return None;
    }
    let ux = dx / len;
    let uy = dy / len;
    let nx = -uy;
    let ny = ux;
    let lat = wall_layer_side_offset_m(wall, side);
    Some([
        wall.start[0] + station_m * ux + lat * nx,
        wall.start[1] + station_m * uy + lat * ny,
        elevation_m,
    ])
}

/// Resolves a [`DimensionSnapTarget`] to a live 3D world point `[x, y, z]` in meters.
#[must_use]
pub fn resolve_snap_target(
    target: &DimensionSnapTarget,
    pig: Option<&PigGraph>,
    walls: &[WallSpec],
) -> Option<[f64; 3]> {
    match target {
        DimensionSnapTarget::Datum(anchor) => resolve_datum_anchor(anchor, pig, walls),
        DimensionSnapTarget::StructuralColumnFace {
            node_id,
            face_normal,
        } => {
            let graph = pig?;
            let node = graph.get(*node_id)?;
            let n_len = (face_normal[0] * face_normal[0]
                + face_normal[1] * face_normal[1]
                + face_normal[2] * face_normal[2])
                .sqrt();
            if !n_len.is_finite() || n_len <= 1e-9 {
                return None;
            }
            let n = [
                face_normal[0] / n_len,
                face_normal[1] / n_len,
                face_normal[2] / n_len,
            ];
            match &node.payload {
                NodePayload::BoxSolid { origin, size } => {
                    let center = [
                        origin[0] + 0.5 * size[0],
                        origin[1] + 0.5 * size[1],
                        origin[2] + 0.5 * size[2],
                    ];
                    let off = |dir: f64, dim: f64| -> f64 {
                        if dir.abs() > 1e-6 {
                            0.5 * dim * dir.signum()
                        } else {
                            0.0
                        }
                    };
                    Some([
                        center[0] + off(n[0], size[0]),
                        center[1] + off(n[1], size[1]),
                        center[2] + off(n[2], size[2]),
                    ])
                }
                NodePayload::CylinderSolid {
                    origin,
                    axis,
                    radius,
                    height,
                } => {
                    let a_len = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
                    let ax = if a_len > 1e-9 {
                        [axis[0] / a_len, axis[1] / a_len, axis[2] / a_len]
                    } else {
                        [0.0, 0.0, 1.0]
                    };
                    let center = [
                        origin[0] + 0.5 * height * ax[0],
                        origin[1] + 0.5 * height * ax[1],
                        origin[2] + 0.5 * height * ax[2],
                    ];
                    let dot_ax = n[0] * ax[0] + n[1] * ax[1] + n[2] * ax[2];
                    let rad_dir = [
                        n[0] - dot_ax * ax[0],
                        n[1] - dot_ax * ax[1],
                        n[2] - dot_ax * ax[2],
                    ];
                    let rad_len = (rad_dir[0] * rad_dir[0]
                        + rad_dir[1] * rad_dir[1]
                        + rad_dir[2] * rad_dir[2])
                        .sqrt();
                    if rad_len > 1e-6 {
                        Some([
                            center[0] + radius * (rad_dir[0] / rad_len),
                            center[1] + radius * (rad_dir[1] / rad_len),
                            center[2] + radius * (rad_dir[2] / rad_len),
                        ])
                    } else {
                        let s = if dot_ax >= 0.0 {
                            0.5 * height
                        } else {
                            -0.5 * height
                        };
                        Some([
                            center[0] + s * ax[0],
                            center[1] + s * ax[1],
                            center[2] + s * ax[2],
                        ])
                    }
                }
                NodePayload::CustomJson(val) => {
                    let obj = val.as_object()?;
                    let center =
                        json_vec3(obj.get("center")).or_else(|| json_vec3(obj.get("origin")))?;
                    let w = obj
                        .get("width_m")
                        .and_then(serde_json::Value::as_f64)
                        .unwrap_or(0.0);
                    let d = obj
                        .get("depth_m")
                        .and_then(serde_json::Value::as_f64)
                        .unwrap_or(0.0);
                    let h = obj
                        .get("height_m")
                        .and_then(serde_json::Value::as_f64)
                        .unwrap_or(0.0);
                    Some([
                        center[0] + 0.5 * w * n[0],
                        center[1] + 0.5 * d * n[1],
                        center[2] + 0.5 * h * n[2],
                    ])
                }
                _ => None,
            }
        }
        DimensionSnapTarget::CompoundWallLayer {
            wall_id,
            side,
            station_m,
            elevation_m,
        } => {
            if let Some(wall) = walls.iter().find(|w| w.id == *wall_id) {
                return wall_point_at(wall, *side, *station_m, *elevation_m);
            }
            if let Some(graph) = pig {
                let extracted = crate::symbolic::extract_walls_from_pig(graph);
                if let Some(wall) = extracted.iter().find(|w| w.id == *wall_id) {
                    return wall_point_at(wall, *side, *station_m, *elevation_m);
                }
            }
            None
        }
        DimensionSnapTarget::FamilyReferencePlane {
            node_id,
            plane_name,
        } => {
            let graph = pig?;
            let node = graph.get(*node_id)?;
            match &node.payload {
                NodePayload::DatumPlane { origin, .. } => Some(*origin),
                NodePayload::CustomJson(val) => {
                    let obj = val.as_object()?;
                    if let Some(planes) = obj
                        .get("reference_planes")
                        .and_then(serde_json::Value::as_object)
                        && let Some(entry) = planes.get(plane_name)
                    {
                        if let Some(pt) = json_vec3(Some(entry)) {
                            return Some(pt);
                        }
                        if let Some(pt) = entry.as_object().and_then(|m| json_vec3(m.get("origin")))
                        {
                            return Some(pt);
                        }
                    }
                    json_vec3(obj.get("origin"))
                }
                _ => None,
            }
        }
        DimensionSnapTarget::LinkedModelElement {
            link_id,
            element_guid,
            local_point,
        } => {
            if let Some(graph) = pig {
                // Check for a link transform node matching link_id.
                for node in graph.nodes().values() {
                    if let NodePayload::CustomJson(serde_json::Value::Object(map)) = &node.payload
                        && map.get("link_id").and_then(serde_json::Value::as_str)
                            == Some(link_id.as_str())
                        && let Some(offset) = json_vec3(map.get("offset"))
                    {
                        return Some([
                            local_point[0] + offset[0],
                            local_point[1] + offset[1],
                            local_point[2] + offset[2],
                        ]);
                    }
                    if node.guid == *element_guid
                        && let NodePayload::Placement { matrix, .. } = &node.payload
                    {
                        return Some([
                            matrix[0][0] * local_point[0]
                                + matrix[1][0] * local_point[1]
                                + matrix[2][0] * local_point[2]
                                + matrix[3][0],
                            matrix[0][1] * local_point[0]
                                + matrix[1][1] * local_point[1]
                                + matrix[2][1] * local_point[2]
                                + matrix[3][1],
                            matrix[0][2] * local_point[0]
                                + matrix[1][2] * local_point[1]
                                + matrix[2][2] * local_point[2]
                                + matrix[3][2],
                        ]);
                    }
                }
            }
            Some(*local_point)
        }
    }
}

fn resolve_datum_anchor(
    anchor: &DatumAnchor,
    pig: Option<&PigGraph>,
    walls: &[WallSpec],
) -> Option<[f64; 3]> {
    match anchor {
        DatumAnchor::LevelDatum {
            level_id,
            elevation_offset_m,
        } => {
            let graph = pig?;
            let node = graph.get(*level_id)?;
            if let NodePayload::Level { elevation_m, .. } = &node.payload {
                Some([0.0, 0.0, elevation_m + elevation_offset_m])
            } else {
                None
            }
        }
        DatumAnchor::GridLine { grid_id, offset_m } => {
            let graph = pig?;
            let node = graph.get(*grid_id)?;
            if let NodePayload::GridAxis { start, end, .. } = &node.payload {
                let dx = end[0] - start[0];
                let dy = end[1] - start[1];
                let len = dx.hypot(dy);
                if len <= 1e-9 {
                    return None;
                }
                let nx = -dy / len;
                let ny = dx / len;
                let mid = [0.5 * (start[0] + end[0]), 0.5 * (start[1] + end[1])];
                Some([mid[0] + offset_m * nx, mid[1] + offset_m * ny, 0.0])
            } else {
                None
            }
        }
        DatumAnchor::GridIntersection {
            grid_u,
            grid_v,
            level,
        } => {
            let graph = pig?;
            let NodePayload::GridAxis {
                start: a0, end: a1, ..
            } = &graph.get(*grid_u)?.payload
            else {
                return None;
            };
            let NodePayload::GridAxis {
                start: b0, end: b1, ..
            } = &graph.get(*grid_v)?.payload
            else {
                return None;
            };
            let [ix, iy] = intersect_lines_2d(*a0, *a1, *b0, *b1)?;
            let z = graph
                .get(*level)
                .and_then(|n| match n.payload {
                    NodePayload::Level { elevation_m, .. } => Some(elevation_m),
                    _ => None,
                })
                .unwrap_or(0.0);
            Some([ix, iy, z])
        }
        DatumAnchor::CenterlineParam {
            host_id,
            t,
            lateral_offset_m,
        } => {
            let graph = pig?;
            let node = graph.get(*host_id)?;
            match &node.payload {
                NodePayload::GridAxis { start, end, .. } => {
                    let dx = end[0] - start[0];
                    let dy = end[1] - start[1];
                    let len = dx.hypot(dy);
                    if len <= 1e-9 {
                        return None;
                    }
                    let nx = -dy / len;
                    let ny = dx / len;
                    Some([
                        start[0] + t * dx + lateral_offset_m * nx,
                        start[1] + t * dy + lateral_offset_m * ny,
                        0.0,
                    ])
                }
                NodePayload::BoxSolid { origin, size } => Some([
                    origin[0] + t * size[0],
                    origin[1] + 0.5 * size[1] + lateral_offset_m,
                    origin[2],
                ]),
                NodePayload::CustomJson(val) => {
                    if let Ok(wall) = serde_json::from_value::<WallSpec>(val.clone()) {
                        let len = wall.length_m();
                        let dx = wall.end[0] - wall.start[0];
                        let dy = wall.end[1] - wall.start[1];
                        if len <= 1e-9 {
                            return None;
                        }
                        let nx = -dy / len;
                        let ny = dx / len;
                        return Some([
                            wall.start[0] + t * dx + lateral_offset_m * nx,
                            wall.start[1] + t * dy + lateral_offset_m * ny,
                            wall.base_elevation_m,
                        ]);
                    }
                    None
                }
                _ => None,
            }
        }
        DatumAnchor::OpeningAnchor { opening_guid } => {
            for wall in walls {
                if let Some(op) = wall.openings.iter().find(|o| o.guid == *opening_guid) {
                    let s_mid = op.offset_along_m + 0.5 * op.width_m;
                    return wall_point_at(
                        wall,
                        WallLayerSide::Centerline,
                        s_mid,
                        wall.base_elevation_m + op.sill_m,
                    );
                }
            }
            None
        }
        DatumAnchor::FaceAnchor {
            fallback_signature, ..
        } => Some(fallback_signature.centroid),
    }
}

fn intersect_lines_2d(a0: [f64; 2], a1: [f64; 2], b0: [f64; 2], b1: [f64; 2]) -> Option<[f64; 2]> {
    let dax = a1[0] - a0[0];
    let day = a1[1] - a0[1];
    let dbx = b1[0] - b0[0];
    let dby = b1[1] - b0[1];
    let det = dax * dby - day * dbx;
    if det.abs() <= 1e-12 {
        return None;
    }
    let rx = b0[0] - a0[0];
    let ry = b0[1] - a0[1];
    let t = (rx * dby - ry * dbx) / det;
    Some([a0[0] + t * dax, a0[1] + t * day])
}

fn json_vec3(value: Option<&serde_json::Value>) -> Option<[f64; 3]> {
    let arr = value?.as_array()?;
    if arr.len() != 3 {
        return None;
    }
    let x = arr[0].as_f64()?;
    let y = arr[1].as_f64()?;
    let z = arr[2].as_f64()?;
    if x.is_finite() && y.is_finite() && z.is_finite() {
        Some([x, y, z])
    } else {
        None
    }
}

/// Resolves all associative `snap_target` and `anchor` bindings in `chain` against live `pig`
/// and `walls`, returning an updated [`DimensionChain`] ready for projection.
#[must_use]
pub fn resolve_dimension_chain(
    chain: &DimensionChain,
    pig: Option<&PigGraph>,
    walls: &[WallSpec],
) -> DimensionChain {
    let mut resolved = chain.clone();
    for tick in &mut resolved.ticks {
        if let Some(ref target) = tick.snap_target {
            if let Some(pt) = resolve_snap_target(target, pig, walls) {
                if matches!(
                    target,
                    DimensionSnapTarget::Datum(DatumAnchor::LevelDatum { .. })
                ) {
                    tick.world_point[2] = pt[2];
                } else {
                    tick.world_point = pt;
                }
            }
        } else if let Some(ref anchor) = tick.anchor {
            let target = DimensionSnapTarget::Datum(anchor.clone());
            if let Some(pt) = resolve_snap_target(&target, pig, walls) {
                if matches!(anchor, DatumAnchor::LevelDatum { .. }) {
                    tick.world_point[2] = pt[2];
                } else {
                    tick.world_point = pt;
                }
            }
        }
    }
    resolved
}

/// Builds section and elevation [`DimensionChain`]s covering story/level heights, wall and opening
/// sill+head vertical chains, opening jamb horizontal chains, and vertical grid-axis bays.
#[must_use]
pub fn build_section_elevation_chains(
    pig: Option<&PigGraph>,
    walls: &[WallSpec],
    view: &ViewProjection,
) -> Vec<DimensionChain> {
    let combined_walls = collect_symbolic_walls(walls, pig);
    let mut chains = Vec::new();

    // Anchor XY for story-level vertical chain using building minimum XY when walls exist.
    let anchor_xy = combined_walls.first().map_or([0.0, 0.0], |w| w.start);

    // 1. Story / level vertical dimension chain from PigGraph Level nodes.
    if let Some(graph) = pig {
        let mut levels: Vec<(f64, NodeId, String)> = graph
            .nodes()
            .values()
            .filter_map(|n| match &n.payload {
                NodePayload::Level { elevation_m, name } if elevation_m.is_finite() => {
                    Some((*elevation_m, n.id, name.clone()))
                }
                _ => None,
            })
            .collect();
        levels.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        levels.dedup_by(|a, b| (a.0 - b.0).abs() <= 1e-5);
        if levels.len() >= 2 {
            let ticks: Vec<DimensionTick> = levels
                .iter()
                .map(|(z, id, _)| DimensionTick {
                    label: None,
                    world_point: [anchor_xy[0], anchor_xy[1], *z],
                    anchor: Some(DatumAnchor::LevelDatum {
                        level_id: *id,
                        elevation_offset_m: 0.0,
                    }),
                    snap_target: Some(DimensionSnapTarget::Datum(DatumAnchor::LevelDatum {
                        level_id: *id,
                        elevation_offset_m: 0.0,
                    })),
                })
                .collect();
            chains.push(DimensionChain {
                id: "section-levels-vertical".to_owned(),
                ticks,
                offset_mm: 16.0,
                layer: DrawingLayer::Dim,
            });
        }
    }

    // 2. Wall / opening sill+head vertical chains and opening jamb horizontal chains.
    for wall in &combined_walls {
        let len = wall.length_m();
        if !len.is_finite() || len <= 1e-6 || !wall.height_m.is_finite() || wall.height_m <= 1e-6 {
            continue;
        }
        let mut z_stations = vec![wall.base_elevation_m, wall.base_elevation_m + wall.height_m];
        for op in &wall.openings {
            z_stations.push(wall.base_elevation_m + op.sill_m);
            z_stations.push(wall.base_elevation_m + op.head_m);
        }
        z_stations.sort_by(f64::total_cmp);
        z_stations.dedup_by(|a, b| (*a - *b).abs() <= 1e-5);
        if z_stations.len() >= 2 {
            let ticks: Vec<DimensionTick> = z_stations
                .into_iter()
                .map(|z| DimensionTick {
                    label: None,
                    world_point: [wall.start[0], wall.start[1], z],
                    anchor: None,
                    snap_target: Some(DimensionSnapTarget::CompoundWallLayer {
                        wall_id: wall.id.clone(),
                        side: WallLayerSide::Centerline,
                        station_m: 0.0,
                        elevation_m: z,
                    }),
                })
                .collect();
            chains.push(DimensionChain {
                id: format!("section-wall-{}-sill-head", wall.id),
                ticks,
                offset_mm: 8.0,
                layer: DrawingLayer::Dim,
            });
        }

        if !wall.openings.is_empty() {
            let dx = wall.end[0] - wall.start[0];
            let dy = wall.end[1] - wall.start[1];
            let ux = dx / len;
            let uy = dy / len;
            let z_top = wall.base_elevation_m + wall.height_m;
            let mut s_stations = vec![0.0, len];
            for op in &wall.openings {
                s_stations.push(op.offset_along_m.clamp(0.0, len));
                s_stations.push((op.offset_along_m + op.width_m).clamp(0.0, len));
            }
            s_stations.sort_by(f64::total_cmp);
            s_stations.dedup_by(|a, b| (*a - *b).abs() <= 1e-5);
            if s_stations.len() >= 2 {
                let ticks: Vec<DimensionTick> = s_stations
                    .into_iter()
                    .map(|s| DimensionTick {
                        label: None,
                        world_point: [wall.start[0] + s * ux, wall.start[1] + s * uy, z_top],
                        anchor: None,
                        snap_target: Some(DimensionSnapTarget::CompoundWallLayer {
                            wall_id: wall.id.clone(),
                            side: WallLayerSide::Centerline,
                            station_m: s,
                            elevation_m: z_top,
                        }),
                    })
                    .collect();
                chains.push(DimensionChain {
                    id: format!("section-wall-{}-jambs", wall.id),
                    ticks,
                    offset_mm: 10.0,
                    layer: DrawingLayer::Dim,
                });
            }
        }
    }

    // 3. Vertical grid-axis bay chain projected across the section/elevation horizontal axis.
    if let Some(graph) = pig {
        let mut grid_stations: Vec<(f64, [f64; 3], NodeId)> = Vec::new();
        for node in graph.nodes().values() {
            let NodePayload::GridAxis { start, end, .. } = &node.payload else {
                continue;
            };
            let mid = [0.5 * (start[0] + end[0]), 0.5 * (start[1] + end[1]), 0.0];
            if let (Ok((pa, _)), Ok((pb, _)), Ok((pm, _))) = (
                view.project_point([start[0], start[1], 0.0]),
                view.project_point([end[0], end[1], 0.0]),
                view.project_point(mid),
            ) {
                // Grids running roughly into the view plane collapse horizontally and form vertical bay lines.
                if (pb[0] - pa[0]).abs() <= 0.25 {
                    grid_stations.push((pm[0], mid, node.id));
                }
            }
        }
        grid_stations.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
        grid_stations.dedup_by(|a, b| (a.0 - b.0).abs() <= 1e-4);
        if grid_stations.len() >= 2 {
            let ticks: Vec<DimensionTick> = grid_stations
                .into_iter()
                .map(|(_, pt, gid)| DimensionTick {
                    label: None,
                    world_point: pt,
                    anchor: Some(DatumAnchor::GridLine {
                        grid_id: gid,
                        offset_m: 0.0,
                    }),
                    snap_target: Some(DimensionSnapTarget::Datum(DatumAnchor::GridLine {
                        grid_id: gid,
                        offset_m: 0.0,
                    })),
                })
                .collect();
            chains.push(DimensionChain {
                id: "section-grid-bays".to_owned(),
                ticks,
                offset_mm: 14.0,
                layer: DrawingLayer::Dim,
            });
        }
    }

    chains
}

/// Interactive witness handle on a [`TemporaryDimension`] supporting wall-layer face cycling.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WitnessHandle {
    /// Human-readable reference label (for example, `"ExteriorFace"` or `"Grid 1"`).
    pub label: String,
    /// Current 3D world-space witness point in meters.
    pub world_point: [f64; 3],
    /// Associative snap target bound to this witness handle.
    pub snap_target: DimensionSnapTarget,
    /// Candidate wall layer sides available for cycling when snapped to a compound wall.
    pub cycle_sides: Vec<WallLayerSide>,
    /// Index into `cycle_sides` of the currently active side.
    pub active_side_index: usize,
}

/// Live editable temporary dimension displayed when an element is selected for direct manipulation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TemporaryDimension {
    /// Stable temporary dimension identifier.
    pub id: String,
    /// Selected [`PigGraph`] element node identifier driven by edits to this dimension.
    pub target_node_id: NodeId,
    /// Fixed reference witness handle.
    pub from_witness: WitnessHandle,
    /// Element-side movable witness handle.
    pub to_witness: WitnessHandle,
    /// Current distance in meters between `from_witness` and `to_witness`.
    pub value_m: f64,
    /// Unit movement axis in 3D world meters from `from_witness` toward `to_witness`.
    pub axis: [f64; 3],
}

/// Builds editable [`TemporaryDimension`]s from a selected `node_id` to nearby grid axes or walls.
pub fn build_temporary_dimensions_for_node(
    pig: &PigGraph,
    walls: &[WallSpec],
    node_id: NodeId,
) -> Result<Vec<TemporaryDimension>, DrawError> {
    let node = pig.get(node_id).ok_or(PigError::NodeNotFound(node_id))?;
    let node_pt = node_reference_point(node, walls).ok_or_else(|| {
        DrawError::InvalidDimension(format!(
            "node {node_id} does not expose a 3D reference point for temporary dimensions"
        ))
    })?;

    let mut out = Vec::new();
    let combined_walls = collect_symbolic_walls(walls, Some(pig));

    // 1. Temporary dimensions to nearest X-parallel and Y-parallel grid axes.
    let mut best_x: Option<(f64, NodeId, String, [f64; 3])> = None;
    let mut best_y: Option<(f64, NodeId, String, [f64; 3])> = None;
    for gnode in pig.nodes().values() {
        let NodePayload::GridAxis { start, end, label } = &gnode.payload else {
            continue;
        };
        let dx = end[0] - start[0];
        let dy = end[1] - start[1];
        let len = dx.hypot(dy);
        if len <= 1e-6 {
            continue;
        }
        if dx.abs() <= 1e-4 {
            // Vertical grid line at x = start[0]: measures horizontal X distance.
            let dist = (node_pt[0] - start[0]).abs();
            let cand = (
                dist,
                gnode.id,
                label.clone(),
                [start[0], node_pt[1], node_pt[2]],
            );
            if best_x.as_ref().is_none_or(|b| dist < b.0) {
                best_x = Some(cand);
            }
        } else if dy.abs() <= 1e-4 {
            // Horizontal grid line at y = start[1]: measures vertical Y distance.
            let dist = (node_pt[1] - start[1]).abs();
            let cand = (
                dist,
                gnode.id,
                label.clone(),
                [node_pt[0], start[1], node_pt[2]],
            );
            if best_y.as_ref().is_none_or(|b| dist < b.0) {
                best_y = Some(cand);
            }
        }
    }

    for (tag, best, default_axis) in [
        ("grid-x", best_x, [1.0, 0.0, 0.0]),
        ("grid-y", best_y, [0.0, 1.0, 0.0]),
    ] {
        if let Some((dist, gid, label, from_pt)) = best {
            let axis = unit_dir_or(from_pt, node_pt, default_axis);
            out.push(TemporaryDimension {
                id: format!("temp-{}-{tag}", node_id.get()),
                target_node_id: node_id,
                from_witness: WitnessHandle {
                    label: format!("Grid {label}"),
                    world_point: from_pt,
                    snap_target: DimensionSnapTarget::Datum(DatumAnchor::GridLine {
                        grid_id: gid,
                        offset_m: 0.0,
                    }),
                    cycle_sides: Vec::new(),
                    active_side_index: 0,
                },
                to_witness: WitnessHandle {
                    label: node.name.clone(),
                    world_point: node_pt,
                    snap_target: DimensionSnapTarget::StructuralColumnFace {
                        node_id,
                        face_normal: [0.0, 0.0, 1.0],
                    },
                    cycle_sides: Vec::new(),
                    active_side_index: 0,
                },
                value_m: dist,
                axis,
            });
        }
    }

    // 2. Temporary dimension to nearest compound wall with cyclable WallLayerSide witness handle.
    let mut best_wall: Option<(f64, &WallSpec, f64)> = None;
    for wall in &combined_walls {
        if wall.guid == node.guid {
            continue;
        }
        let dx = wall.end[0] - wall.start[0];
        let dy = wall.end[1] - wall.start[1];
        let len = dx.hypot(dy);
        if len <= 1e-6 {
            continue;
        }
        let ux = dx / len;
        let uy = dy / len;
        let s =
            ((node_pt[0] - wall.start[0]) * ux + (node_pt[1] - wall.start[1]) * uy).clamp(0.0, len);
        let px = wall.start[0] + s * ux;
        let py = wall.start[1] + s * uy;
        let dist = (node_pt[0] - px).hypot(node_pt[1] - py);
        if dist > 1e-6 && best_wall.as_ref().is_none_or(|b| dist < b.0) {
            best_wall = Some((dist, wall, s));
        }
    }

    if let Some((_, wall, s)) = best_wall
        && let Some(from_pt) = wall_point_at(wall, WallLayerSide::Centerline, s, node_pt[2])
    {
        let dist = dist3(from_pt, node_pt);
        let axis = unit_dir_or(from_pt, node_pt, [1.0, 0.0, 0.0]);
        let cycle = WallLayerSide::cycle_order().to_vec();
        let active_idx = cycle
            .iter()
            .position(|&side| side == WallLayerSide::Centerline)
            .unwrap_or(0);
        out.push(TemporaryDimension {
            id: format!("temp-{}-wall-{}", node_id.get(), wall.id),
            target_node_id: node_id,
            from_witness: WitnessHandle {
                label: WallLayerSide::Centerline.label().to_owned(),
                world_point: from_pt,
                snap_target: DimensionSnapTarget::CompoundWallLayer {
                    wall_id: wall.id.clone(),
                    side: WallLayerSide::Centerline,
                    station_m: s,
                    elevation_m: node_pt[2],
                },
                cycle_sides: cycle,
                active_side_index: active_idx,
            },
            to_witness: WitnessHandle {
                label: node.name.clone(),
                world_point: node_pt,
                snap_target: DimensionSnapTarget::StructuralColumnFace {
                    node_id,
                    face_normal: [0.0, 0.0, 1.0],
                },
                cycle_sides: Vec::new(),
                active_side_index: 0,
            },
            value_m: dist,
            axis,
        });
    }

    Ok(out)
}

/// Cycles a [`WitnessHandle`] on `temp` through its `cycle_sides` (for example,
/// `Centerline` -> `CoreInteriorFace` -> `InteriorFace` -> `ExteriorFace`) and recomputes `value_m`.
pub fn cycle_witness_handle(
    temp: &mut TemporaryDimension,
    cycle_from: bool,
    pig: Option<&PigGraph>,
    walls: &[WallSpec],
) -> Result<(), DrawError> {
    let witness = if cycle_from {
        &mut temp.from_witness
    } else {
        &mut temp.to_witness
    };
    if witness.cycle_sides.is_empty() {
        return Err(DrawError::InvalidDimension(format!(
            "witness handle '{}' on temporary dimension '{}' has no cyclable wall sides",
            witness.label, temp.id
        )));
    }
    witness.active_side_index = (witness.active_side_index + 1) % witness.cycle_sides.len();
    let new_side = witness.cycle_sides[witness.active_side_index];
    witness.label = new_side.label().to_owned();
    if let DimensionSnapTarget::CompoundWallLayer { side, .. } = &mut witness.snap_target {
        *side = new_side;
    }
    if let Some(pt) = resolve_snap_target(&witness.snap_target, pig, walls) {
        witness.world_point = pt;
    }
    temp.value_m = dist3(temp.from_witness.world_point, temp.to_witness.world_point);
    temp.axis = unit_dir_or(
        temp.from_witness.world_point,
        temp.to_witness.world_point,
        temp.axis,
    );
    Ok(())
}

/// Applies a user-edited distance `new_value_m` on `temp` by translating `temp.target_node_id`
/// atomically through [`CommandBus`].
pub fn apply_temporary_dimension_value(
    bus: &mut CommandBus,
    temp: &mut TemporaryDimension,
    new_value_m: f64,
    actor: ActorId,
    ts: u64,
) -> Result<CommandRecord, DrawError> {
    if !new_value_m.is_finite() || new_value_m < 0.0 {
        return Err(DrawError::InvalidDimension(format!(
            "temporary dimension '{}' value must be finite and >= 0, got {new_value_m}",
            temp.id
        )));
    }
    let node = bus
        .graph()
        .get(temp.target_node_id)
        .ok_or(PigError::NodeNotFound(temp.target_node_id))?;

    let delta = new_value_m - temp.value_m;
    let shift = [
        temp.axis[0] * delta,
        temp.axis[1] * delta,
        temp.axis[2] * delta,
    ];

    let new_payload = match &node.payload {
        NodePayload::BoxSolid { origin, size } => NodePayload::BoxSolid {
            origin: [
                origin[0] + shift[0],
                origin[1] + shift[1],
                origin[2] + shift[2],
            ],
            size: *size,
        },
        NodePayload::CylinderSolid {
            origin,
            axis,
            radius,
            height,
        } => NodePayload::CylinderSolid {
            origin: [
                origin[0] + shift[0],
                origin[1] + shift[1],
                origin[2] + shift[2],
            ],
            axis: *axis,
            radius: *radius,
            height: *height,
        },
        NodePayload::CustomJson(val) => {
            let mut cloned = val.clone();
            let Some(obj) = cloned.as_object_mut() else {
                return Err(DrawError::InvalidDimension(format!(
                    "node {} CustomJson payload is not a JSON object",
                    temp.target_node_id
                )));
            };
            if let (Some(start), Some(end)) = (
                obj.get("start").and_then(serde_json::Value::as_array),
                obj.get("end").and_then(serde_json::Value::as_array),
            ) && start.len() == 2
                && end.len() == 2
                && let (Some(sx), Some(sy), Some(ex), Some(ey)) = (
                    start[0].as_f64(),
                    start[1].as_f64(),
                    end[0].as_f64(),
                    end[1].as_f64(),
                )
            {
                obj.insert(
                    "start".to_owned(),
                    serde_json::json!([sx + shift[0], sy + shift[1]]),
                );
                obj.insert(
                    "end".to_owned(),
                    serde_json::json!([ex + shift[0], ey + shift[1]]),
                );
            } else if let Some(origin) = json_vec3(obj.get("origin")) {
                obj.insert(
                    "origin".to_owned(),
                    serde_json::json!([
                        origin[0] + shift[0],
                        origin[1] + shift[1],
                        origin[2] + shift[2]
                    ]),
                );
            } else {
                return Err(DrawError::InvalidDimension(format!(
                    "node {} CustomJson payload lacks movable 'start'/'end' or 'origin' fields",
                    temp.target_node_id
                )));
            }
            NodePayload::CustomJson(cloned)
        }
        _ => {
            return Err(DrawError::InvalidDimension(format!(
                "node {} payload does not support temporary dimension translation",
                temp.target_node_id
            )));
        }
    };

    let record = bus.apply(
        actor,
        ts,
        Command::SetPayload {
            id: temp.target_node_id,
            payload: new_payload,
        },
    )?;

    temp.to_witness.world_point = [
        temp.to_witness.world_point[0] + shift[0],
        temp.to_witness.world_point[1] + shift[1],
        temp.to_witness.world_point[2] + shift[2],
    ];
    temp.value_m = new_value_m;
    Ok(record)
}

/// Promotes an editable [`TemporaryDimension`] into a permanent associative [`DimensionChain`].
#[must_use]
pub fn promote_to_permanent(
    temp: &TemporaryDimension,
    offset_mm: f64,
    layer: DrawingLayer,
) -> DimensionChain {
    DimensionChain {
        id: format!("perm-{}", temp.id),
        ticks: vec![
            DimensionTick {
                label: None,
                world_point: temp.from_witness.world_point,
                anchor: match &temp.from_witness.snap_target {
                    DimensionSnapTarget::Datum(a) => Some(a.clone()),
                    _ => None,
                },
                snap_target: Some(temp.from_witness.snap_target.clone()),
            },
            DimensionTick {
                label: None,
                world_point: temp.to_witness.world_point,
                anchor: match &temp.to_witness.snap_target {
                    DimensionSnapTarget::Datum(a) => Some(a.clone()),
                    _ => None,
                },
                snap_target: Some(temp.to_witness.snap_target.clone()),
            },
        ],
        offset_mm,
        layer,
    }
}

fn node_reference_point(node: &aecr_pig::PigNode, walls: &[WallSpec]) -> Option<[f64; 3]> {
    match &node.payload {
        NodePayload::BoxSolid { origin, size } => Some([
            origin[0] + 0.5 * size[0],
            origin[1] + 0.5 * size[1],
            origin[2],
        ]),
        NodePayload::CylinderSolid { origin, .. } => Some(*origin),
        NodePayload::CustomJson(val) => {
            if let Ok(wall) = serde_json::from_value::<WallSpec>(val.clone()) {
                return Some([
                    0.5 * (wall.start[0] + wall.end[0]),
                    0.5 * (wall.start[1] + wall.end[1]),
                    wall.base_elevation_m,
                ]);
            }
            val.as_object().and_then(|obj| {
                json_vec3(obj.get("origin")).or_else(|| json_vec3(obj.get("center")))
            })
        }
        _ => walls.iter().find(|w| w.guid == node.guid).map(|w| {
            [
                0.5 * (w.start[0] + w.end[0]),
                0.5 * (w.start[1] + w.end[1]),
                w.base_elevation_m,
            ]
        }),
    }
}

fn dist3(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2) + (b[2] - a[2]).powi(2)).sqrt()
}

fn unit_dir_or(a: [f64; 3], b: [f64; 3], fallback: [f64; 3]) -> [f64; 3] {
    let d = dist3(a, b);
    if d > 1e-9 {
        [(b[0] - a[0]) / d, (b[1] - a[1]) / d, (b[2] - a[2]) / d]
    } else {
        fallback
    }
}

/// Controls how openings are station-marked along exterior and interior auto-dimension chains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
pub enum OpeningDimMode {
    /// Dimension to both left and right opening jambs (showing exact opening widths).
    #[default]
    Widths,
    /// Dimension to each opening's centerline station.
    Centerlines,
}

/// Controls which wall reference plane auto-dimensioning snaps witness lines to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
pub enum WallDimReference {
    /// Snap witness lines to wall centerlines.
    Centerlines,
    /// Snap witness lines to outer finish faces.
    #[default]
    WallFaces,
    /// Snap witness lines to structural core faces.
    CoreFaces,
}

/// Configuration for intelligent building exterior 3-tier and room clear-span auto-dimensioning.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AutoDimConfig {
    /// Wall reference plane used for witness lines.
    pub wall_reference: WallDimReference,
    /// Opening dimensioning mode (`Widths` or `Centerlines`).
    pub opening_mode: OpeningDimMode,
    /// Minimum perpendicular sheet spacing in millimeters between adjacent parallel tiers.
    pub tier_spacing_mm: f64,
    /// Base sheet offset in millimeters for the innermost exterior tier.
    pub base_offset_mm: f64,
    /// Emit interior room clear-span dimension chains between opposing walls or spaces.
    pub include_room_clear_spans: bool,
    /// Emit 3-tier exterior dimension chains (openings, intersecting walls/bays, overall).
    pub include_exterior_tiers: bool,
}

impl Default for AutoDimConfig {
    fn default() -> Self {
        Self {
            wall_reference: WallDimReference::WallFaces,
            opening_mode: OpeningDimMode::Widths,
            tier_spacing_mm: 8.0,
            base_offset_mm: 8.0,
            include_room_clear_spans: true,
            include_exterior_tiers: true,
        }
    }
}

/// Generates intelligent exterior 3-tier dimension chains (openings, intersecting walls/grid bays,
/// overall), room interior clear-span chains, and resolves overlapping parallel dimension chains.
#[must_use]
pub fn auto_dimension_building_chains(
    pig: Option<&PigGraph>,
    walls: &[WallSpec],
    config: &AutoDimConfig,
) -> Vec<DimensionChain> {
    let combined_walls = collect_symbolic_walls(walls, pig);
    let mut chains = Vec::new();
    if combined_walls.is_empty() {
        return chains;
    }

    let tier_step = if config.tier_spacing_mm.is_finite() && config.tier_spacing_mm > 0.5 {
        config.tier_spacing_mm
    } else {
        8.0
    };
    let base_off = if config.base_offset_mm.is_finite() && config.base_offset_mm > 0.5 {
        config.base_offset_mm
    } else {
        8.0
    };

    let side = match config.wall_reference {
        WallDimReference::Centerlines => WallLayerSide::Centerline,
        WallDimReference::WallFaces => WallLayerSide::ExteriorFace,
        WallDimReference::CoreFaces => WallLayerSide::CoreExteriorFace,
    };

    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut base_z = 0.0_f64;

    for w in &combined_walls {
        min_x = min_x.min(w.start[0]).min(w.end[0]);
        max_x = max_x.max(w.start[0]).max(w.end[0]);
        min_y = min_y.min(w.start[1]).min(w.end[1]);
        max_y = max_y.max(w.start[1]).max(w.end[1]);
        base_z = w.base_elevation_m;
    }

    // 1. Exterior 3-tier chains along South (-Y) and West (-X) building faces.
    if config.include_exterior_tiers && max_x - min_x > 1e-4 && max_y - min_y > 1e-4 {
        // Horizontal (X) exterior tiers along south perimeter (y = min_y).
        let mut x_openings = vec![min_x, max_x];
        let mut x_bays = vec![min_x, max_x];
        for w in &combined_walls {
            let dx = w.end[0] - w.start[0];
            let dy = w.end[1] - w.start[1];
            let len = dx.hypot(dy);
            if len <= 1e-6 {
                continue;
            }
            if dy.abs() <= 1e-4 && (w.start[1] - min_y).abs() <= 0.35 {
                let ux = dx / len;
                for op in &w.openings {
                    match config.opening_mode {
                        OpeningDimMode::Widths => {
                            x_openings.push(w.start[0] + op.offset_along_m * ux);
                            x_openings.push(w.start[0] + (op.offset_along_m + op.width_m) * ux);
                        }
                        OpeningDimMode::Centerlines => {
                            x_openings
                                .push(w.start[0] + (op.offset_along_m + 0.5 * op.width_m) * ux);
                        }
                    }
                }
            } else if dx.abs() <= 1e-4 {
                let x_ref = w.start[0] + wall_layer_side_offset_m(w, side);
                x_bays.push(x_ref.clamp(min_x, max_x));
            }
        }
        x_openings.sort_by(f64::total_cmp);
        x_openings.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
        x_bays.sort_by(f64::total_cmp);
        x_bays.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);

        if x_openings.len() > 2 {
            chains.push(make_horizontal_chain(
                "ext-south-tier1-openings",
                &x_openings,
                min_y,
                base_z,
                -base_off,
            ));
        }
        if x_bays.len() >= 2 {
            chains.push(make_horizontal_chain(
                "ext-south-tier2-walls",
                &x_bays,
                min_y,
                base_z,
                -(base_off + tier_step),
            ));
        }
        chains.push(make_horizontal_chain(
            "ext-south-tier3-overall",
            &[min_x, max_x],
            min_y,
            base_z,
            -(base_off + 2.0 * tier_step),
        ));

        // Vertical (Y) exterior tiers along west perimeter (x = min_x).
        let mut y_openings = vec![min_y, max_y];
        let mut y_bays = vec![min_y, max_y];
        for w in &combined_walls {
            let dx = w.end[0] - w.start[0];
            let dy = w.end[1] - w.start[1];
            let len = dx.hypot(dy);
            if len <= 1e-6 {
                continue;
            }
            if dx.abs() <= 1e-4 && (w.start[0] - min_x).abs() <= 0.35 {
                let uy = dy / len;
                for op in &w.openings {
                    match config.opening_mode {
                        OpeningDimMode::Widths => {
                            y_openings.push(w.start[1] + op.offset_along_m * uy);
                            y_openings.push(w.start[1] + (op.offset_along_m + op.width_m) * uy);
                        }
                        OpeningDimMode::Centerlines => {
                            y_openings
                                .push(w.start[1] + (op.offset_along_m + 0.5 * op.width_m) * uy);
                        }
                    }
                }
            } else if dy.abs() <= 1e-4 {
                let y_ref = w.start[1] + wall_layer_side_offset_m(w, side);
                y_bays.push(y_ref.clamp(min_y, max_y));
            }
        }
        y_openings.sort_by(f64::total_cmp);
        y_openings.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
        y_bays.sort_by(f64::total_cmp);
        y_bays.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);

        if y_openings.len() > 2 {
            chains.push(make_vertical_plan_chain(
                "ext-west-tier1-openings",
                min_x,
                &y_openings,
                base_z,
                base_off,
            ));
        }
        if y_bays.len() >= 2 {
            chains.push(make_vertical_plan_chain(
                "ext-west-tier2-walls",
                min_x,
                &y_bays,
                base_z,
                base_off + tier_step,
            ));
        }
        chains.push(make_vertical_plan_chain(
            "ext-west-tier3-overall",
            min_x,
            &[min_y, max_y],
            base_z,
            base_off + 2.0 * tier_step,
        ));
    }

    // 2. Room interior clear-span chains from opposing parallel walls and PigGraph Space nodes.
    if config.include_room_clear_spans {
        let mut x_walls: Vec<(f64, f64)> = Vec::new();
        let mut y_walls: Vec<(f64, f64)> = Vec::new();
        for w in &combined_walls {
            let half_t = 0.5 * w.assembly.total_thickness_m();
            if (w.end[0] - w.start[0]).abs() <= 1e-4 {
                x_walls.push((w.start[0], half_t));
            } else if (w.end[1] - w.start[1]).abs() <= 1e-4 {
                y_walls.push((w.start[1], half_t));
            }
        }
        x_walls.sort_by(|a, b| a.0.total_cmp(&b.0));
        x_walls.dedup_by(|a, b| (a.0 - b.0).abs() <= 1e-4);
        y_walls.sort_by(|a, b| a.0.total_cmp(&b.0));
        y_walls.dedup_by(|a, b| (a.0 - b.0).abs() <= 1e-4);

        let mid_y = 0.5 * (min_y + max_y);
        for (idx, pair) in x_walls.windows(2).enumerate() {
            if let [(x0, ht0), (x1, ht1)] = pair {
                let clear_a = x0 + ht0;
                let clear_b = x1 - ht1;
                if clear_b - clear_a > 0.3 {
                    chains.push(make_horizontal_chain(
                        &format!("room-clear-x-{idx}"),
                        &[clear_a, clear_b],
                        mid_y,
                        base_z,
                        0.0,
                    ));
                }
            }
        }

        let mid_x = 0.5 * (min_x + max_x);
        for (idx, pair) in y_walls.windows(2).enumerate() {
            if let [(y0, ht0), (y1, ht1)] = pair {
                let clear_a = y0 + ht0;
                let clear_b = y1 - ht1;
                if clear_b - clear_a > 0.3 {
                    chains.push(make_vertical_plan_chain(
                        &format!("room-clear-y-{idx}"),
                        mid_x,
                        &[clear_a, clear_b],
                        base_z,
                        0.0,
                    ));
                }
            }
        }

        if let Some(graph) = pig {
            for node in graph.nodes().values() {
                if node.kind != NodeKind::Space {
                    continue;
                }
                if let NodePayload::CustomJson(serde_json::Value::Object(map)) = &node.payload
                    && let (Some(w), Some(d)) = (
                        map.get("clear_width_m").and_then(serde_json::Value::as_f64),
                        map.get("clear_depth_m").and_then(serde_json::Value::as_f64),
                    )
                    && let Some(origin) = json_vec3(map.get("origin"))
                {
                    if w > 0.2 {
                        chains.push(make_horizontal_chain(
                            &format!("space-{}-clear-x", node.id.get()),
                            &[origin[0], origin[0] + w],
                            origin[1] + 0.5 * d,
                            origin[2],
                            0.0,
                        ));
                    }
                    if d > 0.2 {
                        chains.push(make_vertical_plan_chain(
                            &format!("space-{}-clear-y", node.id.get()),
                            origin[0] + 0.5 * w,
                            &[origin[1], origin[1] + d],
                            origin[2],
                            0.0,
                        ));
                    }
                }
            }
        }
    }

    resolve_chain_overlaps(&mut chains, tier_step);
    chains
}

/// Resolves overlapping parallel [`DimensionChain`]s by nudging colliding offsets outward
/// to enforce at least `min_spacing_mm` perpendicular separation.
pub fn resolve_chain_overlaps(chains: &mut [DimensionChain], min_spacing_mm: f64) {
    if chains.len() < 2 || !min_spacing_mm.is_finite() || min_spacing_mm <= 0.0 {
        return;
    }

    // Track (unit_dir_2d, baseline_normal_coord_m, span_min_m, span_max_m, effective_offset_mm).
    let mut placed: Vec<([f64; 2], f64, f64, f64, f64)> = Vec::with_capacity(chains.len());

    for chain in chains.iter_mut() {
        let (Some(first), Some(last)) = (chain.ticks.first(), chain.ticks.last()) else {
            continue;
        };
        let dx = last.world_point[0] - first.world_point[0];
        let dy = last.world_point[1] - first.world_point[1];
        let len = dx.hypot(dy);
        if len <= 1e-6 {
            continue;
        }
        let mut ux = dx / len;
        let mut uy = dy / len;
        let mut flip = 1.0_f64;
        if ux < -1e-6 || (ux.abs() <= 1e-6 && uy < 0.0) {
            ux = -ux;
            uy = -uy;
            flip = -1.0;
        }
        let nx = -uy;
        let ny = ux;
        let base_n = first.world_point[0] * nx + first.world_point[1] * ny;
        let s0 = first.world_point[0] * ux + first.world_point[1] * uy;
        let s1 = last.world_point[0] * ux + last.world_point[1] * uy;
        let (s_lo, s_hi) = if s0 <= s1 { (s0, s1) } else { (s1, s0) };

        let mut offset = chain.offset_mm;
        for _ in 0..16 {
            let mut collided = false;
            for &(pu, p_base_n, ps_lo, ps_hi, p_off) in &placed {
                let parallel = (ux * pu[0] + uy * pu[1]).abs() > 0.999;
                let same_baseline = (base_n - p_base_n).abs() <= 1e-3;
                let spans_overlap = s_lo <= ps_hi + 1e-3 && s_hi >= ps_lo - 1e-3;
                if parallel
                    && same_baseline
                    && spans_overlap
                    && (offset * flip - p_off).abs() < min_spacing_mm - 1e-6
                {
                    let push_sign = if offset < 0.0 { -1.0 } else { 1.0 };
                    offset += push_sign * min_spacing_mm;
                    collided = true;
                    break;
                }
            }
            if !collided {
                break;
            }
        }
        chain.offset_mm = offset;
        placed.push(([ux, uy], base_n, s_lo, s_hi, offset * flip));
    }
}

fn make_horizontal_chain(id: &str, xs: &[f64], y: f64, z: f64, offset_mm: f64) -> DimensionChain {
    DimensionChain {
        id: id.to_owned(),
        ticks: xs
            .iter()
            .map(|&x| DimensionTick {
                label: None,
                world_point: [x, y, z],
                anchor: None,
                snap_target: None,
            })
            .collect(),
        offset_mm,
        layer: DrawingLayer::Dim,
    }
}

fn make_vertical_plan_chain(
    id: &str,
    x: f64,
    ys: &[f64],
    z: f64,
    offset_mm: f64,
) -> DimensionChain {
    DimensionChain {
        id: id.to_owned(),
        ticks: ys
            .iter()
            .map(|&y| DimensionTick {
                label: None,
                world_point: [x, y, z],
                anchor: None,
                snap_target: None,
            })
            .collect(),
        offset_mm,
        layer: DrawingLayer::Dim,
    }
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
                    snap_target: None,
                },
                DimensionTick {
                    label: None,
                    world_point: [0.85, 0.0, 0.0],
                    anchor: None,
                    snap_target: None,
                },
                DimensionTick {
                    label: None,
                    world_point: [4.35, 0.0, 0.0],
                    anchor: None,
                    snap_target: None,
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
                snap_target: None,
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

    #[test]
    fn associative_snap_targets_resolve_and_update_with_model_changes() -> Result<(), DrawError> {
        use super::{
            DimensionSnapTarget, WallLayerSide, resolve_dimension_chain, resolve_snap_target,
        };

        let mut pig = PigGraph::new();
        pig.insert_node(PigNode {
            id: NodeId(1),
            guid: ElementGuid::from_seed(b"lvl-1"),
            name: "Level 1".to_owned(),
            kind: NodeKind::Datum,
            inputs: vec![],
            anchors: vec![],
            payload: NodePayload::Level {
                elevation_m: 3.6,
                name: "Level 1".to_owned(),
            },
            content_hash: ContentHash::ZERO,
        })?;
        pig.insert_node(PigNode {
            id: NodeId(2),
            guid: ElementGuid::from_seed(b"col-1"),
            name: "Column C1".to_owned(),
            kind: NodeKind::SolidFeature,
            inputs: vec![],
            anchors: vec![],
            payload: NodePayload::BoxSolid {
                origin: [4.0, 2.0, 0.0],
                size: [0.4, 0.4, 3.6],
            },
            content_hash: ContentHash::ZERO,
        })?;

        let wall = WallSpec {
            id: "W-COMP".to_owned(),
            guid: ElementGuid::from_seed(b"w-comp"),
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
            height_m: 3.6,
            assembly: WallAssembly {
                name: "3-Layer".to_owned(),
                layers: vec![
                    WallLayer::new("Ext", LayerFunction::FinishExterior, 0.02, "Render"),
                    WallLayer::new("Core", LayerFunction::Core, 0.20, "Brick"),
                    WallLayer::new("Int", LayerFunction::FinishInterior, 0.02, "Plaster"),
                ],
            },
            openings: vec![],
            work_section: WorkSection::BrickworkAndBlockwork,
            rate_code: "ISO-BRK".to_owned(),
            phase: None,
        };

        let col_face = resolve_snap_target(
            &DimensionSnapTarget::StructuralColumnFace {
                node_id: NodeId(2),
                face_normal: [1.0, 0.0, 0.0],
            },
            Some(&pig),
            std::slice::from_ref(&wall),
        )
        .ok_or_else(|| DrawError::InvalidDimension("column face failed".to_owned()))?;
        assert!((col_face[0] - 4.4).abs() < 1e-9);

        let core_ext = resolve_snap_target(
            &DimensionSnapTarget::CompoundWallLayer {
                wall_id: "W-COMP".to_owned(),
                side: WallLayerSide::CoreExteriorFace,
                station_m: 1.0,
                elevation_m: 0.0,
            },
            Some(&pig),
            std::slice::from_ref(&wall),
        )
        .ok_or_else(|| DrawError::InvalidDimension("wall layer failed".to_owned()))?;
        // Total thickness = 0.24 m -> half = 0.12 -> exterior finish = 0.02 -> core ext = -0.10 m.
        assert!((core_ext[1] - (-0.10)).abs() < 1e-9);

        let chain = DimensionChain {
            id: "assoc-lvl".to_owned(),
            ticks: vec![
                DimensionTick {
                    label: None,
                    world_point: [0.0, 0.0, 0.0],
                    anchor: None,
                    snap_target: None,
                },
                DimensionTick {
                    label: None,
                    world_point: [0.0, 0.0, 3.0],
                    anchor: None,
                    snap_target: Some(DimensionSnapTarget::Datum(DatumAnchor::LevelDatum {
                        level_id: NodeId(1),
                        elevation_offset_m: 0.0,
                    })),
                },
            ],
            offset_mm: 10.0,
            layer: DrawingLayer::Dim,
        };
        let resolved = resolve_dimension_chain(&chain, Some(&pig), &[wall]);
        assert!((resolved.ticks[1].world_point[2] - 3.6).abs() < 1e-9);
        Ok(())
    }

    #[test]
    fn temporary_dimension_cycles_witness_applies_value_and_promotes() -> Result<(), DrawError> {
        use aecr_pig::{ActorId, CommandBus};

        use super::{
            WallLayerSide, apply_temporary_dimension_value, build_temporary_dimensions_for_node,
            cycle_witness_handle, promote_to_permanent,
        };

        let mut pig = PigGraph::new();
        pig.insert_node(PigNode {
            id: NodeId(10),
            guid: ElementGuid::from_seed(b"col-move"),
            name: "Column M1".to_owned(),
            kind: NodeKind::SolidFeature,
            inputs: vec![],
            anchors: vec![],
            payload: NodePayload::BoxSolid {
                origin: [2.8, 1.8, 0.0],
                size: [0.4, 0.4, 3.0],
            },
            content_hash: ContentHash::ZERO,
        })?;

        let wall = WallSpec {
            id: "W-REF".to_owned(),
            guid: ElementGuid::from_seed(b"w-ref"),
            start: [0.0, 0.0],
            end: [0.0, 6.0],
            base_anchor: DatumAnchor::LevelDatum {
                level_id: NodeId(1),
                elevation_offset_m: 0.0,
            },
            top_anchor: None,
            start_grid: None,
            end_grid: None,
            base_elevation_m: 0.0,
            height_m: 3.0,
            assembly: WallAssembly {
                name: "200mm".to_owned(),
                layers: vec![WallLayer::new(
                    "Core",
                    LayerFunction::Core,
                    0.20,
                    "Concrete",
                )],
            },
            openings: vec![],
            work_section: WorkSection::ConcreteWork,
            rate_code: "ISO-CONC".to_owned(),
            phase: None,
        };

        let mut temps =
            build_temporary_dimensions_for_node(&pig, std::slice::from_ref(&wall), NodeId(10))?;
        let temp = temps
            .first_mut()
            .ok_or_else(|| DrawError::InvalidDimension("expected temp dim".to_owned()))?;
        assert!((temp.value_m - 3.0).abs() < 1e-9);

        cycle_witness_handle(temp, true, Some(&pig), &[wall])?;
        assert_eq!(
            temp.from_witness.label,
            WallLayerSide::CoreInteriorFace.label()
        );

        let mut bus = CommandBus::with_graph(pig);
        let _ =
            apply_temporary_dimension_value(&mut bus, temp, 4.5, ActorId::new("test-actor"), 100)?;
        assert!((temp.value_m - 4.5).abs() < 1e-9);

        let perm = promote_to_permanent(temp, 10.0, DrawingLayer::Dim);
        assert_eq!(perm.ticks.len(), 2);
        assert!(perm.ticks[0].snap_target.is_some());
        Ok(())
    }

    #[test]
    fn section_elevation_and_building_auto_dimensions_with_overlap_resolution()
    -> Result<(), DrawError> {
        use super::{
            AutoDimConfig, auto_dimension_building_chains, build_section_elevation_chains,
            resolve_chain_overlaps,
        };

        let mut pig = PigGraph::new();
        for (id, elev, name) in [(1, 0.0, "GF"), (2, 3.2, "L1"), (3, 6.4, "ROOF")] {
            pig.insert_node(PigNode {
                id: NodeId(id),
                guid: ElementGuid::from_seed(name.as_bytes()),
                name: name.to_owned(),
                kind: NodeKind::Datum,
                inputs: vec![],
                anchors: vec![],
                payload: NodePayload::Level {
                    elevation_m: elev,
                    name: name.to_owned(),
                },
                content_hash: ContentHash::ZERO,
            })?;
        }

        let make_wall = |id: &str, start: [f64; 2], end: [f64; 2]| WallSpec {
            id: id.to_owned(),
            guid: ElementGuid::from_seed(id.as_bytes()),
            start,
            end,
            base_anchor: DatumAnchor::LevelDatum {
                level_id: NodeId(1),
                elevation_offset_m: 0.0,
            },
            top_anchor: None,
            start_grid: None,
            end_grid: None,
            base_elevation_m: 0.0,
            height_m: 3.2,
            assembly: WallAssembly {
                name: "200mm".to_owned(),
                layers: vec![WallLayer::new("Core", LayerFunction::Core, 0.20, "Brick")],
            },
            openings: vec![],
            work_section: WorkSection::BrickworkAndBlockwork,
            rate_code: "ISO-BRK".to_owned(),
            phase: None,
        };

        let mut south = make_wall("W-S", [0.0, 0.0], [8.0, 0.0]);
        south.openings.push(OpeningSpec {
            id: "W-1".to_owned(),
            guid: ElementGuid::from_seed(b"win-sec-1"),
            host_wall_id: "W-S".to_owned(),
            kind: OpeningKind::Window {
                glazing_ratio: 0.8,
                openable_vent_ratio: 0.5,
            },
            offset_along_m: 2.0,
            width_m: 1.8,
            sill_m: 0.9,
            head_m: 2.1,
            frame_depth_m: 0.12,
            rate_code: "ISO-WIN".to_owned(),
            phase: None,
        });
        let walls = vec![
            south,
            make_wall("W-N", [0.0, 6.0], [8.0, 6.0]),
            make_wall("W-W", [0.0, 0.0], [0.0, 6.0]),
            make_wall("W-E", [8.0, 0.0], [8.0, 6.0]),
        ];

        let elev_view = ViewProjection::elevation([4.0, 3.0, 1.5], [0.0, -1.0, 0.0], 20.0)?;
        let sec_chains = build_section_elevation_chains(Some(&pig), &walls, &elev_view);
        assert!(sec_chains.iter().any(|c| c.id == "section-levels-vertical"));
        assert!(
            sec_chains
                .iter()
                .any(|c| c.id == "section-wall-W-S-sill-head")
        );
        assert!(sec_chains.iter().any(|c| c.id == "section-wall-W-S-jambs"));

        let bldg_chains =
            auto_dimension_building_chains(Some(&pig), &walls, &AutoDimConfig::default());
        assert!(
            bldg_chains
                .iter()
                .any(|c| c.id == "ext-south-tier1-openings")
        );
        assert!(
            bldg_chains
                .iter()
                .any(|c| c.id == "ext-south-tier3-overall")
        );
        assert!(bldg_chains.iter().any(|c| c.id.starts_with("room-clear-x")));

        let mut dup = vec![
            DimensionChain {
                id: "c1".to_owned(),
                ticks: vec![
                    DimensionTick {
                        label: None,
                        world_point: [0.0, 0.0, 0.0],
                        anchor: None,
                        snap_target: None,
                    },
                    DimensionTick {
                        label: None,
                        world_point: [5.0, 0.0, 0.0],
                        anchor: None,
                        snap_target: None,
                    },
                ],
                offset_mm: -8.0,
                layer: DrawingLayer::Dim,
            },
            DimensionChain {
                id: "c2".to_owned(),
                ticks: vec![
                    DimensionTick {
                        label: None,
                        world_point: [0.0, 0.0, 0.0],
                        anchor: None,
                        snap_target: None,
                    },
                    DimensionTick {
                        label: None,
                        world_point: [5.0, 0.0, 0.0],
                        anchor: None,
                        snap_target: None,
                    },
                ],
                offset_mm: -8.0,
                layer: DrawingLayer::Dim,
            },
        ];
        resolve_chain_overlaps(&mut dup, 8.0);
        assert!((dup[0].offset_mm - dup[1].offset_mm).abs() >= 8.0 - 1e-6);
        Ok(())
    }
}
