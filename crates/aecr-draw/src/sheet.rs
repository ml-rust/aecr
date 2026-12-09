//! Associative 2D drawing sheet compilation over `cadr::hlr` and `aecr-pig`.

use std::collections::BTreeMap;

use aecr_arch::WallSpec;
use aecr_pig::{PigGraph, RevisionId};
use cadr::brep::{BrepModel, SolidId};
use cadr::hlr::{
    Aabb2, EdgeOrigin, HlrConfig, ProjectedDrawing, SectionVolume, SegmentVisibility,
    ViewProjection, compute_hlr,
};
use serde::{Deserialize, Serialize};

use crate::dimension::{
    DimensionChain, project_dimension_chain, project_grid_axes, resolve_dimension_chain,
};
use crate::error::DrawError;
use crate::export_dxf::{DxfVersion, to_dxf};
use crate::export_pdf::to_pdf;
use crate::export_pdf_a::{PdfA2bOptions, to_pdf_a2b};
use crate::export_svg::to_svg;
use crate::hatch::{HatchPattern, hatch_cut_loops};
use crate::layers::{DrawingLayer, classify_segment_layer};
use crate::paper::{
    DrawingScale, PaperOrientation, PaperSize, SheetPrimitive, TextAlign, TitleBlockSpec,
    generate_scale_bar, generate_title_block, world_2d_to_sheet_mm,
};
use crate::scope_box::{
    CropAnnotationMode, ScopeBox, ViewportClipRegion, clip_primitives_to_polygon, sanitize_clip_id,
    scope_box_boundary_primitives,
};
use crate::symbolic::{collect_symbolic_walls, emit_symbolic_walls};

/// Supported 2D drawing sheet vector export formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SheetFormat {
    /// Deterministic Scalable Vector Graphics (SVG) output.
    Svg,
    /// Pure-Rust vector PDF 1.4 binary document.
    Pdf14,
    /// Pure-Rust ISO 19005-2 PDF/A-2b archival vector document.
    PdfA2b,
    /// Pure-ASCII AutoCAD DXF Release 12 (`AC1009`).
    DxfR12,
    /// Pure-ASCII AutoCAD DXF Release 2000 (`AC1015`).
    DxfR2000,
    /// Pure-ASCII AutoCAD DXF Release 2010 (`AC1024`).
    DxfR2010,
    /// Pure-ASCII AutoCAD DXF Release 2018 (`AC1032`).
    DxfR2018,
}

/// Configured projection viewport embedded onto a [`DrawingSheet`].
#[derive(Debug, Clone, PartialEq)]
pub struct SheetViewport {
    /// Stable viewport identifier used to bind dimension chains.
    pub id: String,
    /// Optional human-readable viewport subtitle placed beneath the drawing view.
    pub title: String,
    /// Camera projection (`Plan`, `Section`, `Elevation`, `Axonometric`, or `Perspective`).
    pub view: ViewProjection,
    /// Optional section plane or finite slab clipping volume.
    pub section: Option<SectionVolume>,
    /// Analytic HLR tessellation, silhouette, and collinear merging parameters.
    pub hlr_config: HlrConfig,
    /// Viewport metric drawing scale (`1:D`).
    pub scale: DrawingScale,
    /// Sheet origin `[x_mm, y_mm]` corresponding to projected `(0.0, 0.0)` meters.
    pub sheet_origin_mm: [f64; 2],
    /// Default hatch pattern applied to cut loops unless overridden in `hatch_by_solid`.
    pub default_hatch: HatchPattern,
    /// Per-solid hatch pattern overrides keyed by `SolidId::index()`.
    pub hatch_by_solid: BTreeMap<u32, HatchPattern>,
    /// Per-solid drawing layer overrides keyed by `SolidId::index()`.
    pub layer_by_solid: BTreeMap<u32, DrawingLayer>,
    /// Optional parametric walls rendered symbolically (composite layers + door/window symbols).
    pub walls: Vec<WallSpec>,
    /// Optional 3D [`ScopeBox`] cropping both 3D inputs and 2D projected primitives.
    pub scope_box: Option<ScopeBox>,
    /// Controls whether viewport annotations are clipped to `scope_box` or kept outside the crop.
    pub crop_annotation_mode: CropAnnotationMode,
}

impl SheetViewport {
    /// Attaches parametric [`WallSpec`] entries for symbolic 2D plan/section rendering.
    #[must_use]
    pub fn with_walls(mut self, walls: Vec<WallSpec>) -> Self {
        self.walls = walls;
        self
    }

    /// Attaches a 3D [`ScopeBox`] crop volume to this viewport.
    #[must_use]
    pub fn with_scope_box(mut self, scope_box: ScopeBox) -> Self {
        self.scope_box = Some(scope_box);
        self
    }

    /// Sets the [`CropAnnotationMode`] controlling annotation clipping for this viewport.
    #[must_use]
    pub fn with_crop_annotation_mode(mut self, mode: CropAnnotationMode) -> Self {
        self.crop_annotation_mode = mode;
        self
    }
}

/// Dimension chain associated with a named [`SheetViewport`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SheetDimension {
    /// Target [`SheetViewport::id`] whose view projection and scale map the dimension ticks.
    pub viewport_id: String,
    /// Dimension chain geometry and styling definition.
    pub chain: DimensionChain,
}

/// Evaluated 2D drawing sheet containing resolved vector primitives in sheet millimeters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvaluatedSheet {
    /// ISO paper size used for border and MediaBox sizing.
    pub paper: PaperSize,
    /// Paper orientation (`Landscape` or `Portrait`).
    pub orientation: PaperOrientation,
    /// Sheet width in millimeters.
    pub width_mm: f64,
    /// Sheet height in millimeters.
    pub height_mm: f64,
    /// ISO 7200 title block metadata.
    pub title_block: TitleBlockSpec,
    /// Evaluated 2D vector primitives in sheet millimeters (`+X` right, `+Y` up).
    pub primitives: Vec<SheetPrimitive>,
    /// Source `PigGraph` revision at evaluation time (or [`RevisionId::ZERO`] when absent).
    pub revision: RevisionId,
    /// Active viewport 2D clipping regions used for SVG `<defs><clipPath>` wrapping.
    #[serde(default)]
    pub clip_regions: Vec<ViewportClipRegion>,
}

/// Live associative 2D drawing sheet builder over `cadr::brep` solids and `aecr_pig::PigGraph`.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawingSheet {
    /// Target ISO paper size.
    pub paper: PaperSize,
    /// Sheet orientation.
    pub orientation: PaperOrientation,
    /// Primary sheet scale displayed in title block and graphic scale bar.
    pub scale: DrawingScale,
    /// ISO 7200 title block metadata.
    pub title_block: TitleBlockSpec,
    /// Ordered viewports rendered onto this sheet.
    pub viewports: Vec<SheetViewport>,
    /// Associative dimension chains bound to viewports by `viewport_id`.
    pub dimensions: Vec<SheetDimension>,
    /// Optional explicit origin for the graphic scale bar (`None` omits scale bar).
    pub scale_bar_origin_mm: Option<[f64; 2]>,
    last_revision: Option<RevisionId>,
}

impl DrawingSheet {
    /// Constructs a new [`DrawingSheet`] with a default non-overlapping scale bar origin.
    #[must_use]
    pub fn new(
        paper: PaperSize,
        orientation: PaperOrientation,
        scale: DrawingScale,
        title_block: TitleBlockSpec,
    ) -> Self {
        let (w, _) = paper.dimensions_mm(orientation);
        let inner_w = w - 30.0;
        let tb_w = inner_w.min(180.0);
        let scale_bar_y = if inner_w - tb_w < 110.0 { 78.0 } else { 22.0 };
        Self {
            paper,
            orientation,
            scale,
            title_block,
            viewports: Vec::new(),
            dimensions: Vec::new(),
            scale_bar_origin_mm: Some([28.0, scale_bar_y]),
            last_revision: None,
        }
    }

    /// Appends a [`SheetViewport`] to this drawing sheet.
    pub fn add_viewport(&mut self, viewport: SheetViewport) {
        self.viewports.push(viewport);
    }

    /// Appends a [`DimensionChain`] bound to `viewport_id`.
    pub fn add_dimension(&mut self, viewport_id: impl Into<String>, chain: DimensionChain) {
        self.dimensions.push(SheetDimension {
            viewport_id: viewport_id.into(),
            chain,
        });
    }

    /// Returns the `PigGraph` revision recorded on the most recent successful [`rebuild`](Self::rebuild).
    #[must_use]
    pub const fn last_revision(&self) -> Option<RevisionId> {
        self.last_revision
    }

    /// Rebuilds the associative 2D sheet from live `brep` solids and optional `pig` graph datums.
    pub fn rebuild(
        &mut self,
        brep: &BrepModel,
        solids: &[SolidId],
        pig: Option<&PigGraph>,
    ) -> Result<EvaluatedSheet, DrawError> {
        if self.viewports.is_empty() {
            return Err(DrawError::EmptyDrawing);
        }

        let (width_mm, height_mm) = self.paper.dimensions_mm(self.orientation);
        if !width_mm.is_finite() || !height_mm.is_finite() || width_mm <= 30.0 || height_mm <= 20.0
        {
            return Err(DrawError::InvalidSheet(format!(
                "invalid paper dimensions {width_mm}x{height_mm} mm"
            )));
        }

        // Validate every dimension binding references a known viewport ID.
        for dim in &self.dimensions {
            if !self.viewports.iter().any(|vp| vp.id == dim.viewport_id) {
                return Err(DrawError::InvalidDimension(format!(
                    "dimension '{}' references unknown viewport '{}'",
                    dim.chain.id, dim.viewport_id
                )));
            }
        }

        let drawable_bounds = Aabb2 {
            min: [22.0, 12.0],
            max: [width_mm - 12.0, height_mm - 12.0],
        };

        let mut primitives = Vec::new();
        let mut clip_regions = Vec::new();
        let mut total_hlr_items = 0_usize;

        for vp in &self.viewports {
            if !vp.sheet_origin_mm[0].is_finite() || !vp.sheet_origin_mm[1].is_finite() {
                return Err(DrawError::InvalidSheet(format!(
                    "viewport '{}' has non-finite sheet_origin_mm",
                    vp.id
                )));
            }

            let crop_poly = if let Some(ref sb) = vp.scope_box {
                Some(sb.projected_crop_polygon_mm(&vp.view, vp.scale, vp.sheet_origin_mm)?)
            } else {
                None
            };

            // 3D crop clamping of B-Rep solids and symbolic walls before HLR/symbolic slicing.
            let active_solids: Vec<SolidId> = if let Some(ref sb) = vp.scope_box {
                solids
                    .iter()
                    .copied()
                    .filter(|&sid| match solid_world_aabb(brep, sid) {
                        Some((bmin, bmax)) => sb.intersects_aabb_3d(bmin, bmax),
                        None => true,
                    })
                    .collect()
            } else {
                solids.to_vec()
            };

            let drawing = if active_solids.is_empty() {
                ProjectedDrawing {
                    cut_loops: Vec::new(),
                    segments: Vec::new(),
                    bounds: Aabb2::EMPTY,
                }
            } else {
                compute_hlr(
                    brep,
                    &active_solids,
                    &vp.view,
                    vp.section.as_ref(),
                    &vp.hlr_config,
                )?
            };
            let all_symbolic_walls = collect_symbolic_walls(&vp.walls, pig);
            let symbolic_walls: Vec<WallSpec> = if let Some(ref sb) = vp.scope_box {
                all_symbolic_walls
                    .iter()
                    .filter(|w| {
                        let (bmin, bmax) = wall_world_aabb(w);
                        sb.intersects_aabb_3d(bmin, bmax)
                    })
                    .cloned()
                    .collect()
            } else {
                all_symbolic_walls.clone()
            };
            let sym_prims = emit_symbolic_walls(
                &symbolic_walls,
                &vp.view,
                vp.section.as_ref(),
                vp.scale,
                vp.sheet_origin_mm,
            )?;
            total_hlr_items += drawing.segments.len() + drawing.cut_loops.len() + sym_prims.len();

            let clip_start = primitives.len();

            // 1. Collect model primitives (cut-loop hatches, HLR segments, symbolic walls).
            let mut model_prims = Vec::new();
            if !drawing.cut_loops.is_empty() {
                let mut grouped_loops: BTreeMap<u32, Vec<cadr::hlr::CutLoop>> = BTreeMap::new();
                for cut_loop in drawing.cut_loops {
                    grouped_loops
                        .entry(cut_loop.solid.index())
                        .or_default()
                        .push(cut_loop);
                }
                for (solid_idx, solid_loops) in grouped_loops {
                    let pattern = vp
                        .hatch_by_solid
                        .get(&solid_idx)
                        .copied()
                        .unwrap_or(vp.default_hatch);
                    let hatch_prims = hatch_cut_loops(
                        &solid_loops,
                        &vp.view,
                        vp.scale,
                        vp.sheet_origin_mm,
                        pattern,
                    )?;
                    model_prims.extend(hatch_prims);
                }
            }

            for seg in &drawing.segments {
                let a_mm = world_2d_to_sheet_mm(seg.a, vp.scale, vp.sheet_origin_mm);
                let b_mm = world_2d_to_sheet_mm(seg.b, vp.scale, vp.sheet_origin_mm);
                let layer = resolve_segment_layer(brep, seg, &vp.layer_by_solid);
                model_prims.push(SheetPrimitive::Line {
                    a: a_mm,
                    b: b_mm,
                    layer,
                });
            }
            model_prims.extend(sym_prims);

            if let Some(ref poly) = crop_poly {
                model_prims =
                    clip_primitives_to_polygon(model_prims, poly, CropAnnotationMode::ClipAll);
            }

            let mut vp_min_y = f64::INFINITY;
            let mut vp_min_x = f64::INFINITY;
            let mut vp_max_x = f64::NEG_INFINITY;
            for prim in &model_prims {
                match prim {
                    SheetPrimitive::Line { a, b, .. } => {
                        vp_min_x = vp_min_x.min(a[0]).min(b[0]);
                        vp_max_x = vp_max_x.max(a[0]).max(b[0]);
                        vp_min_y = vp_min_y.min(a[1]).min(b[1]);
                    }
                    SheetPrimitive::Arc { center, radius, .. } => {
                        vp_min_x = vp_min_x.min(center[0] - radius);
                        vp_max_x = vp_max_x.max(center[0] + radius);
                        vp_min_y = vp_min_y.min(center[1] - radius);
                    }
                    SheetPrimitive::Polygon { rings, .. } => {
                        for ring in rings {
                            for pt in ring {
                                vp_min_x = vp_min_x.min(pt[0]);
                                vp_max_x = vp_max_x.max(pt[0]);
                                vp_min_y = vp_min_y.min(pt[1]);
                            }
                        }
                    }
                    _ => {}
                }
            }

            // 2. Collect viewport annotations (grid axes, resolved associative dimensions, caption).
            let mut anno_prims = Vec::new();
            if let Some(graph) = pig {
                let grid_prims = project_grid_axes(
                    graph,
                    &vp.view,
                    vp.scale,
                    vp.sheet_origin_mm,
                    drawable_bounds,
                )?;
                anno_prims.extend(grid_prims);
            }

            for dim in &self.dimensions {
                if dim.viewport_id == vp.id {
                    let resolved = resolve_dimension_chain(&dim.chain, pig, &all_symbolic_walls);
                    let dim_prims =
                        project_dimension_chain(&resolved, &vp.view, vp.scale, vp.sheet_origin_mm)?;
                    anno_prims.extend(dim_prims);
                }
            }

            if !vp.title.trim().is_empty() && vp_min_x.is_finite() && vp_max_x.is_finite() {
                let title_y = (vp_min_y - 12.0).max(14.0);
                let title_x = 0.5 * (vp_min_x + vp_max_x);
                anno_prims.push(SheetPrimitive::Text {
                    pos: [title_x, title_y],
                    height_mm: 3.0,
                    content: format!("{} ({})", vp.title, vp.scale.label()),
                    layer: DrawingLayer::AnnoText,
                    align: TextAlign::Center,
                });
            }

            // 3. Emit model primitives and annotations, recording SVG clip regions when cropped.
            if let (Some(sb), Some(poly)) = (vp.scope_box.as_ref(), crop_poly) {
                primitives.extend(model_prims);
                let clip_end = match vp.crop_annotation_mode {
                    CropAnnotationMode::KeepAnnotationsOutsideCrop => {
                        let end = primitives.len();
                        primitives.extend(anno_prims);
                        end
                    }
                    CropAnnotationMode::ClipAll => {
                        let clipped_annos = clip_primitives_to_polygon(
                            anno_prims,
                            &poly,
                            CropAnnotationMode::ClipAll,
                        );
                        primitives.extend(clipped_annos);
                        primitives.len()
                    }
                };
                if clip_end > clip_start {
                    clip_regions.push(ViewportClipRegion {
                        clip_id: sanitize_clip_id(&vp.id),
                        polygon_mm: poly.clone(),
                        primitive_range: clip_start..clip_end,
                    });
                }
                if sb.draw_boundary {
                    primitives.extend(scope_box_boundary_primitives(&poly));
                }
            } else {
                primitives.extend(anno_prims);
                primitives.extend(model_prims);
            }
        }

        if total_hlr_items == 0 {
            return Err(DrawError::EmptyDrawing);
        }

        // 6. Add ISO 5457 border, ISO 7200 title block, and optional metric scale bar.
        primitives.extend(generate_title_block(
            self.paper,
            self.orientation,
            self.scale,
            &self.title_block,
        ));
        if let Some(bar_origin) = self.scale_bar_origin_mm {
            if !bar_origin[0].is_finite() || !bar_origin[1].is_finite() {
                return Err(DrawError::InvalidSheet(
                    "scale_bar_origin_mm must be finite".to_owned(),
                ));
            }
            primitives.extend(generate_scale_bar(bar_origin, self.scale));
        }

        let revision = pig.map_or(RevisionId::ZERO, PigGraph::revision);
        let evaluated = EvaluatedSheet {
            paper: self.paper,
            orientation: self.orientation,
            width_mm,
            height_mm,
            title_block: self.title_block.clone(),
            primitives,
            revision,
            clip_regions,
        };
        validate_evaluated_sheet(&evaluated)?;
        self.last_revision = Some(revision);
        Ok(evaluated)
    }

    /// Exports an [`EvaluatedSheet`] into deterministic vector bytes in the requested [`SheetFormat`].
    pub fn export(
        &self,
        evaluated: &EvaluatedSheet,
        format: SheetFormat,
    ) -> Result<Vec<u8>, DrawError> {
        match format {
            SheetFormat::Svg => to_svg(evaluated).map(String::into_bytes),
            SheetFormat::Pdf14 => to_pdf(evaluated),
            SheetFormat::PdfA2b => {
                to_pdf_a2b(evaluated, &PdfA2bOptions::default()).map(|a| a.bytes)
            }
            SheetFormat::DxfR12 => to_dxf(evaluated, DxfVersion::R12).map(String::into_bytes),
            SheetFormat::DxfR2000 => to_dxf(evaluated, DxfVersion::R2000).map(String::into_bytes),
            SheetFormat::DxfR2010 => to_dxf(evaluated, DxfVersion::R2010).map(String::into_bytes),
            SheetFormat::DxfR2018 => to_dxf(evaluated, DxfVersion::R2018).map(String::into_bytes),
        }
    }
}

fn resolve_segment_layer(
    brep: &BrepModel,
    seg: &cadr::hlr::ProjectedSegment,
    solid_layers: &BTreeMap<u32, DrawingLayer>,
) -> DrawingLayer {
    let base = classify_segment_layer(seg, solid_layers);
    if seg.visibility != SegmentVisibility::Visible || solid_layers.is_empty() {
        return base;
    }

    let solid_id = match seg.origin {
        EdgeOrigin::SectionCut(sid) => Some(sid),
        EdgeOrigin::Silhouette(fid) => solid_for_face(brep, fid),
        EdgeOrigin::BrepEdge(eid) => solid_for_edge(brep, eid),
    };
    if let Some(sid) = solid_id
        && let Some(&override_layer) = solid_layers.get(&sid.index())
    {
        return match override_layer {
            DrawingLayer::WallCut | DrawingLayer::WallHidn => DrawingLayer::WallElev,
            other => other,
        };
    }
    base
}

fn solid_for_face(brep: &BrepModel, face_id: cadr::brep::FaceId) -> Option<SolidId> {
    let face = brep.faces.get(face_id)?;
    let shell = brep.shells.get(face.shell)?;
    Some(shell.solid)
}

fn solid_for_edge(brep: &BrepModel, edge_id: cadr::brep::EdgeId) -> Option<SolidId> {
    let coedges = brep.edge_coedges(edge_id).ok()?;
    let ce_id = *coedges.first()?;
    let ce = brep.coedges.get(ce_id)?;
    let loop_obj = brep.loops.get(ce.face_loop)?;
    solid_for_face(brep, loop_obj.face)
}

fn solid_world_aabb(brep: &BrepModel, solid_id: SolidId) -> Option<([f64; 3], [f64; 3])> {
    let solid = brep.solids.get(solid_id)?;
    let shell = brep.shells.get(solid.outer_shell)?;
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    let mut count = 0_usize;
    for &fid in &shell.faces {
        let Some(face) = brep.faces.get(fid) else {
            continue;
        };
        let Ok(coedges) = brep.loop_coedges(face.outer_loop) else {
            continue;
        };
        for ce_id in coedges {
            let Some(ce) = brep.coedges.get(ce_id) else {
                continue;
            };
            let Some(edge) = brep.edges.get(ce.edge) else {
                continue;
            };
            for vid in [edge.start, edge.end] {
                if let Some(v) = brep.vertices.get(vid) {
                    for axis in 0..3 {
                        lo[axis] = lo[axis].min(v.point[axis]);
                        hi[axis] = hi[axis].max(v.point[axis]);
                    }
                    count += 1;
                }
            }
        }
    }
    (count > 0).then_some((lo, hi))
}

fn wall_world_aabb(wall: &WallSpec) -> ([f64; 3], [f64; 3]) {
    let pad = 0.5 * wall.assembly.total_thickness_m().max(0.0);
    let min_x = wall.start[0].min(wall.end[0]) - pad;
    let max_x = wall.start[0].max(wall.end[0]) + pad;
    let min_y = wall.start[1].min(wall.end[1]) - pad;
    let max_y = wall.start[1].max(wall.end[1]) + pad;
    let min_z = wall.base_elevation_m;
    let max_z = wall.base_elevation_m + wall.height_m.max(0.0);
    ([min_x, min_y, min_z], [max_x, max_y, max_z])
}

pub(crate) fn validate_evaluated_sheet(sheet: &EvaluatedSheet) -> Result<(), DrawError> {
    if !sheet.width_mm.is_finite()
        || !sheet.height_mm.is_finite()
        || sheet.width_mm <= 0.0
        || sheet.height_mm <= 0.0
    {
        return Err(DrawError::InvalidSheet(format!(
            "sheet dimensions must be finite and positive, got {}x{} mm",
            sheet.width_mm, sheet.height_mm
        )));
    }
    if sheet.primitives.is_empty() {
        return Err(DrawError::EmptyDrawing);
    }
    for prim in &sheet.primitives {
        match prim {
            SheetPrimitive::Line { a, b, .. } => {
                if !is_finite2(*a) || !is_finite2(*b) {
                    return Err(DrawError::Export(
                        "line primitive contains non-finite coordinates".to_owned(),
                    ));
                }
            }
            SheetPrimitive::Polygon { rings, .. } => {
                for ring in rings {
                    for &pt in ring {
                        if !is_finite2(pt) {
                            return Err(DrawError::Export(
                                "polygon primitive contains non-finite vertex".to_owned(),
                            ));
                        }
                    }
                }
            }
            SheetPrimitive::Circle { center, radius, .. } => {
                if !is_finite2(*center) || !radius.is_finite() || *radius <= 0.0 {
                    return Err(DrawError::Export(format!(
                        "circle primitive has invalid center or radius {radius}"
                    )));
                }
            }
            SheetPrimitive::Arc {
                center,
                radius,
                start_angle_rad,
                end_angle_rad,
                ..
            } => {
                if !is_finite2(*center)
                    || !radius.is_finite()
                    || *radius <= 0.0
                    || !start_angle_rad.is_finite()
                    || !end_angle_rad.is_finite()
                {
                    return Err(DrawError::Export(format!(
                        "arc primitive has invalid center, radius {radius}, or angles"
                    )));
                }
            }
            SheetPrimitive::Text { pos, height_mm, .. } => {
                if !is_finite2(*pos) || !height_mm.is_finite() || *height_mm <= 0.0 {
                    return Err(DrawError::Export(format!(
                        "text primitive has invalid position or height {height_mm}"
                    )));
                }
            }
            SheetPrimitive::RevisionCloud {
                polygon,
                arc_radius_mm,
                ..
            } => {
                let _ = crate::paper::revision_cloud_scallops(polygon, *arc_radius_mm)?;
            }
        }
    }
    Ok(())
}

#[inline]
pub(crate) fn is_finite2(p: [f64; 2]) -> bool {
    p[0].is_finite() && p[1].is_finite()
}

#[derive(Clone, Copy)]
pub(crate) struct Fmt4(pub(crate) f64);

impl std::fmt::Display for Fmt4 {
    #[inline]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let clean = if self.0.abs() < 5e-5 { 0.0 } else { self.0 };
        write!(f, "{clean:.4}")
    }
}

pub(crate) fn primitives_by_layer(
    primitives: &[SheetPrimitive],
) -> Vec<(DrawingLayer, Vec<&SheetPrimitive>)> {
    let mut grouped: BTreeMap<DrawingLayer, Vec<&SheetPrimitive>> = BTreeMap::new();
    for prim in primitives {
        grouped.entry(prim.layer()).or_default().push(prim);
    }
    let mut ordered = Vec::with_capacity(grouped.len());
    for &layer in DrawingLayer::all() {
        if let Some(items) = grouped.remove(&layer) {
            ordered.push((layer, items));
        }
    }
    ordered
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use aecr_pig::{ContentHash, ElementGuid, NodeId, NodeKind, NodePayload, PigGraph, PigNode};
    use cadr::brep::{BooleanOp, BrepModel, boolean_solids};
    use cadr::hlr::{HlrConfig, SectionPlane, SectionVolume, ViewProjection};

    use super::{DrawingSheet, SheetFormat, SheetViewport};
    use crate::dimension::{DimensionChain, DimensionTick};
    use crate::error::DrawError;
    use crate::hatch::HatchPattern;
    use crate::layers::DrawingLayer;
    use crate::paper::{DrawingScale, PaperOrientation, PaperSize, SheetPrimitive, TitleBlockSpec};

    #[test]
    fn end_to_end_sheet_rebuild_assigns_drawing_layers_skips_hole_and_exports_all_formats()
    -> Result<(), DrawError> {
        // 1. Construct a wall enclosure solid with an interior courtyard/window shaft via boolean difference,
        //    plus a wider lower plinth (visible elevation lines) and an occluded footing beam (hidden lines).
        let mut wall_model = BrepModel::new();
        let outer_wall = wall_model
            .make_box([0.0, 0.0, 0.0], [6.0, 4.0, 3.0])
            .map_err(cadr::hlr::HlrError::from)?;
        let mut void_model = BrepModel::new();
        let inner_void = void_model
            .make_box([1.5, 1.0, -0.5], [3.0, 2.0, 4.0])
            .map_err(cadr::hlr::HlrError::from)?;

        let (mut brep, _) = boolean_solids(
            &wall_model,
            outer_wall,
            &void_model,
            inner_void,
            BooleanOp::Difference,
        )
        .map_err(cadr::hlr::HlrError::from)?;
        let wall_solid = brep
            .solids
            .iter()
            .next()
            .ok_or_else(|| DrawError::InvalidSheet("missing boolean wall solid".to_owned()))?
            .0;

        // Wider plinth below z = 0 (edges outside [0,6]x[0,4] remain visible in plan).
        let plinth_solid = brep
            .make_box([-0.5, -0.5, -0.5], [7.0, 5.0, 0.4])
            .map_err(cadr::hlr::HlrError::from)?;
        // Buried beam strictly underneath the cut wall solid (z in [0.1, 0.4] inside [0.5, 5.5] x [0.2, 0.8]).
        let buried_beam = brep
            .make_box([0.5, 0.2, 0.1], [5.0, 0.6, 0.3])
            .map_err(cadr::hlr::HlrError::from)?;

        // 2. Build a PIG graph with structural grid axes A and 1.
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

        // 3. Configure an ISO A3 Landscape sheet at 1:100 with a horizontal section cut at z = 1.5 m.
        let mut sheet = DrawingSheet::new(
            PaperSize::IsoA3,
            PaperOrientation::Landscape,
            DrawingScale::scale_1_100(),
            TitleBlockSpec {
                project_title: "COMMUNITY CENTER".to_owned(),
                drawing_title: "GROUND FLOOR PLAN".to_owned(),
                drawing_no: "A-101".to_owned(),
                revision: "P1".to_owned(),
                authority: "MUNICIPAL AUTHORITY".to_owned(),
                designer_name: "E. CHEN, PE".to_owned(),
                designer_reg_no: "PE-5678".to_owned(),
                date_iso: "2026-12-04".to_owned(),
                client_name: "CIVIC WORKS TRUST".to_owned(),
                sheet_index: "1 OF 2".to_owned(),
            },
        );

        let origin_mm = [140.0, 120.0];
        let mut hatch_by_solid = BTreeMap::new();
        hatch_by_solid.insert(
            wall_solid.index(),
            HatchPattern::Diagonal45 { spacing_mm: 3.0 },
        );

        sheet.add_viewport(SheetViewport {
            id: "plan-main".to_owned(),
            title: "FLOOR PLAN CUT AT +1.50M".to_owned(),
            view: ViewProjection::plan([0.0, 0.0, 0.0], 25.0)?,
            section: Some(SectionVolume::half_space(SectionPlane::horizontal(1.5)?)),
            hlr_config: HlrConfig::default(),
            scale: DrawingScale::scale_1_100(),
            sheet_origin_mm: origin_mm,
            default_hatch: HatchPattern::Diagonal45 { spacing_mm: 3.0 },
            hatch_by_solid,
            layer_by_solid: BTreeMap::new(),
            walls: Vec::new(),
            scope_box: None,
            crop_annotation_mode: crate::scope_box::CropAnnotationMode::default(),
        });

        sheet.add_dimension(
            "plan-main",
            DimensionChain {
                id: "overall-x".to_owned(),
                ticks: vec![
                    DimensionTick {
                        label: None,
                        world_point: [0.0, 0.0, 0.0],
                        anchor: None,
                        snap_target: None,
                    },
                    DimensionTick {
                        label: None,
                        world_point: [6.0, 0.0, 0.0],
                        anchor: None,
                        snap_target: None,
                    },
                ],
                offset_mm: -12.0,
                layer: DrawingLayer::Dim,
            },
        );

        let evaluated =
            sheet.rebuild(&brep, &[wall_solid, plinth_solid, buried_beam], Some(&pig))?;
        assert_eq!(evaluated.revision, pig.revision());
        assert_eq!(sheet.last_revision(), Some(pig.revision()));

        // Verify all key ISO 13567 / AIA drawing layers are populated.
        let present_layers: BTreeSet<&'static str> = evaluated
            .primitives
            .iter()
            .map(|p| p.layer().name())
            .collect();
        for required in [
            "A-WALL-CUT",
            "A-WALL-ELEV",
            "A-WALL-HIDN",
            "A-HATCH",
            "A-DIM",
            "A-GRID",
            "A-TITLEBLK",
            "A-BORDER",
            "A-ANNO-TEXT",
        ] {
            assert!(
                present_layers.contains(required),
                "missing expected layer {required} in {present_layers:?}"
            );
        }

        // Verify hatch lines skip the interior hole [1.5..4.5] x [1.0..3.0] m -> [155..185] x [130..150] mm.
        let hatch_lines: Vec<_> = evaluated
            .primitives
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
        for (a, b) in hatch_lines {
            for k in 1..10 {
                let t = k as f64 / 10.0;
                let px = a[0] + (b[0] - a[0]) * t;
                let py = a[1] + (b[1] - a[1]) * t;
                let in_hole = px > 155.0 + 1e-4
                    && px < 185.0 - 1e-4
                    && py > 130.0 + 1e-4
                    && py < 150.0 - 1e-4;
                assert!(!in_hole, "hatch segment leaked into hole at ({px}, {py})");
            }
        }

        // Verify grid bubbles from PigGraph.
        let grid_bubbles = evaluated
            .primitives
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
        assert_eq!(grid_bubbles, 2);

        // Verify all 4 export formats succeed and produce deterministic outputs.
        let svg_a = sheet.export(&evaluated, SheetFormat::Svg)?;
        let svg_b = sheet.export(&evaluated, SheetFormat::Svg)?;
        assert_eq!(svg_a, svg_b);
        assert!(std::str::from_utf8(&svg_a).is_ok_and(|s| s.contains("<svg")));

        let pdf_a = sheet.export(&evaluated, SheetFormat::Pdf14)?;
        let pdf_b = sheet.export(&evaluated, SheetFormat::Pdf14)?;
        assert_eq!(pdf_a, pdf_b);
        assert!(pdf_a.starts_with(b"%PDF-1.4\n"));

        let dxf12 = sheet.export(&evaluated, SheetFormat::DxfR12)?;
        assert!(std::str::from_utf8(&dxf12).is_ok_and(|s| s.contains("AC1009")));

        let dxf2000 = sheet.export(&evaluated, SheetFormat::DxfR2000)?;
        assert!(std::str::from_utf8(&dxf2000).is_ok_and(|s| s.contains("AC1015")));

        let pdfa = sheet.export(&evaluated, SheetFormat::PdfA2b)?;
        assert!(pdfa.starts_with(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n"));
        Ok(())
    }

    #[test]
    fn viewport_walls_rebuild_symbolically_and_reject_invalid_arc() -> Result<(), DrawError> {
        use aecr_arch::{
            DoorSwing, LayerFunction, OpeningKind, OpeningSpec, WallAssembly, WallLayer, WallSpec,
        };
        use aecr_cost::WorkSection;
        use aecr_pig::DatumAnchor;

        let wall = WallSpec {
            id: "W-SYM".to_owned(),
            guid: ElementGuid::from_seed(b"w-sym-sheet"),
            start: [0.0, 0.0],
            end: [4.0, 0.0],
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
                name: "Composite".to_owned(),
                layers: vec![
                    WallLayer::new("Brick", LayerFunction::FinishExterior, 0.10, "Brick"),
                    WallLayer::new("Insul", LayerFunction::Insulation, 0.05, "MineralWool"),
                ],
            },
            openings: vec![OpeningSpec {
                id: "D-SYM".to_owned(),
                guid: ElementGuid::from_seed(b"d-sym-sheet"),
                host_wall_id: "W-SYM".to_owned(),
                kind: OpeningKind::Door {
                    swing: DoorSwing::LeftIn,
                    is_main_entrance: false,
                    leaf_clear_width_mm: 900.0,
                },
                offset_along_m: 1.0,
                width_m: 0.9,
                sill_m: 0.0,
                head_m: 2.1,
                frame_depth_m: 0.15,
                rate_code: "ISO-DR".to_owned(),
                phase: None,
            }],
            work_section: WorkSection::BrickworkAndBlockwork,
            rate_code: "ISO-BRK".to_owned(),
            phase: None,
        };

        let mut sheet = DrawingSheet::new(
            PaperSize::IsoA3,
            PaperOrientation::Landscape,
            DrawingScale::scale_1_100(),
            TitleBlockSpec::default(),
        );
        sheet.add_viewport(
            SheetViewport {
                id: "vp-sym".to_owned(),
                title: "SYMBOLIC WALL".to_owned(),
                view: ViewProjection::plan([0.0, 0.0, 0.0], 20.0)?,
                section: Some(SectionVolume::half_space(SectionPlane::horizontal(1.2)?)),
                hlr_config: HlrConfig::default(),
                scale: DrawingScale::scale_1_100(),
                sheet_origin_mm: [100.0, 100.0],
                default_hatch: HatchPattern::SolidFill,
                hatch_by_solid: BTreeMap::new(),
                layer_by_solid: BTreeMap::new(),
                walls: Vec::new(),
                scope_box: None,
                crop_annotation_mode: crate::scope_box::CropAnnotationMode::default(),
            }
            .with_walls(vec![wall]),
        );

        let brep = BrepModel::new();
        let mut evaluated = sheet.rebuild(&brep, &[], None)?;
        assert!(evaluated.primitives.iter().any(|p| {
            matches!(
                p,
                SheetPrimitive::Arc {
                    layer: DrawingLayer::DoorWind,
                    ..
                }
            )
        }));

        // Invalid non-positive arc radius must fail validation.
        evaluated.primitives.push(SheetPrimitive::Arc {
            center: [50.0, 50.0],
            radius: 0.0,
            start_angle_rad: 0.0,
            end_angle_rad: 1.0,
            layer: DrawingLayer::DoorWind,
        });
        assert!(matches!(
            super::validate_evaluated_sheet(&evaluated),
            Err(DrawError::Export(_))
        ));
        Ok(())
    }

    #[test]
    fn empty_sheet_or_solids_returns_empty_drawing_error() {
        let mut sheet = DrawingSheet::new(
            PaperSize::IsoA4,
            PaperOrientation::Portrait,
            DrawingScale::scale_1_100(),
            TitleBlockSpec::default(),
        );
        let model = BrepModel::new();
        let err = sheet.rebuild(&model, &[], None);
        assert!(matches!(err, Err(DrawError::EmptyDrawing)));
    }

    #[test]
    fn scope_box_crops_3d_solids_2d_primitives_and_emits_svg_clip_path() -> Result<(), DrawError> {
        use crate::scope_box::{CropAnnotationMode, ScopeBox};

        let mut brep = BrepModel::new();
        let inside = brep
            .make_box([0.0, 0.0, 0.0], [6.0, 4.0, 3.0])
            .map_err(cadr::hlr::HlrError::from)?;
        let outside = brep
            .make_box([50.0, 50.0, 0.0], [4.0, 4.0, 3.0])
            .map_err(cadr::hlr::HlrError::from)?;

        let mut sheet = DrawingSheet::new(
            PaperSize::IsoA3,
            PaperOrientation::Landscape,
            DrawingScale::scale_1_100(),
            TitleBlockSpec::default(),
        );
        sheet.add_viewport(
            SheetViewport {
                id: "vp-cropped".to_owned(),
                title: "CROPPED PLAN".to_owned(),
                view: ViewProjection::plan([0.0, 0.0, 0.0], 20.0)?,
                section: Some(SectionVolume::half_space(SectionPlane::horizontal(1.5)?)),
                hlr_config: HlrConfig::default(),
                scale: DrawingScale::scale_1_100(),
                sheet_origin_mm: [100.0, 100.0],
                default_hatch: HatchPattern::Diagonal45 { spacing_mm: 3.0 },
                hatch_by_solid: BTreeMap::new(),
                layer_by_solid: BTreeMap::new(),
                walls: Vec::new(),
                scope_box: None,
                crop_annotation_mode: CropAnnotationMode::KeepAnnotationsOutsideCrop,
            }
            .with_scope_box(ScopeBox {
                id: "SB-1".to_owned(),
                name: "West Half".to_owned(),
                min_m: [0.0, 0.0, 0.0],
                max_m: [3.0, 4.0, 3.0],
                rotation_rad: 0.0,
                draw_boundary: true,
            }),
        );

        let evaluated = sheet.rebuild(&brep, &[inside, outside], None)?;
        assert_eq!(evaluated.clip_regions.len(), 1);
        assert_eq!(evaluated.clip_regions[0].clip_id, "clip-vp-cropped");
        // Verify all model wall-cut lines are geometrically clipped to x <= 130 mm (origin 100 + 3m * 10mm/m).
        for prim in &evaluated.primitives[evaluated.clip_regions[0].primitive_range.clone()] {
            if let SheetPrimitive::Line {
                a,
                b,
                layer: DrawingLayer::WallCut,
            } = prim
            {
                assert!(a[0] <= 130.0 + 1e-4 && b[0] <= 130.0 + 1e-4);
            }
        }

        let svg_bytes = sheet.export(&evaluated, SheetFormat::Svg)?;
        let svg = std::str::from_utf8(&svg_bytes).map_err(|e| DrawError::Export(e.to_string()))?;
        assert!(svg.contains("<defs>"));
        assert!(svg.contains("<clipPath id=\"clip-vp-cropped\">"));
        assert!(svg.contains("clip-path=\"url(#clip-vp-cropped)\""));
        Ok(())
    }
}
