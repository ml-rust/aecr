//! Pure-Rust headless CPU 2D floor-plan SVG/PNG renderer and 3D isometric still preview
//! renderer for AI visual audits (`aec.render_plan_view` and `aec.render_still`).

use std::fmt::Write as _;

use aecr_pig::{NodeKind, NodePayload, PigGraph};
use serde::{Deserialize, Serialize};

use crate::error::AecrAxpError;

/// Configuration options for headless 2D floor-plan rendering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanRenderOptions {
    /// Output width in pixels (`128..=4096`).
    pub width: u32,
    /// Output height in pixels (`128..=4096`).
    pub height: u32,
    /// Optional horizontal cut-plane elevation in meters.
    pub cut_elevation_m: Option<f64>,
    /// Optional level name header displayed in the title banner.
    pub level_label: Option<String>,
    /// Render structural grid axes and bubbles.
    pub show_grid: bool,
    /// Render element UTF-8 text labels.
    pub show_labels: bool,
    /// Use dark studio theme instead of light architectural print theme.
    pub dark_mode: bool,
}

impl Default for PlanRenderOptions {
    fn default() -> Self {
        Self {
            width: 960,
            height: 640,
            cut_elevation_m: None,
            level_label: None,
            show_grid: true,
            show_labels: true,
            dark_mode: false,
        }
    }
}

/// Configuration options for headless 3D isometric/wireframe still rendering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StillRenderOptions {
    /// Output width in pixels (`128..=4096`).
    pub width: u32,
    /// Output height in pixels (`128..=4096`).
    pub height: u32,
    /// Camera azimuth angle in degrees (`45.0` = South-East isometric).
    pub azimuth_deg: f64,
    /// Camera elevation angle in degrees (`35.264` = true isometric).
    pub elevation_deg: f64,
    /// Render wireframe edges over shaded faces.
    pub wireframe: bool,
    /// Use dark studio theme instead of light background.
    pub dark_mode: bool,
}

impl Default for StillRenderOptions {
    fn default() -> Self {
        Self {
            width: 960,
            height: 640,
            azimuth_deg: 45.0,
            elevation_deg: 35.264,
            wireframe: true,
            dark_mode: false,
        }
    }
}

/// Escapes special XML characters while preserving all valid UTF-8 characters (including
/// engineering symbols `′`, `″`, `±`, `Ø` and CJK glyphs).
#[must_use]
pub fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

fn validate_dims(width: u32, height: u32) -> Result<(u32, u32), AecrAxpError> {
    if !(128..=4096).contains(&width) || !(128..=4096).contains(&height) {
        return Err(AecrAxpError::InvalidInput(format!(
            "render dimensions {width}x{height} out of supported range 128..=4096"
        )));
    }
    Ok((width, height))
}

struct PlanBox<'a> {
    name: &'a str,
    kind: NodeKind,
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
}

struct PlanGrid<'a> {
    label: &'a str,
    start: [f64; 2],
    end: [f64; 2],
}

fn is_slab_name(name: &str) -> bool {
    name.as_bytes()
        .windows(4)
        .any(|w| w.eq_ignore_ascii_case(b"slab"))
}

struct Viewport2d {
    min_x: f64,
    min_y: f64,
    scale: f64,
    offset_x: f64,
    offset_y: f64,
    height: f64,
}

impl Viewport2d {
    fn new(w: u32, h: u32, pad: f64, min_xy: [f64; 2], max_xy: [f64; 2]) -> Self {
        let fw = f64::from(w);
        let fh = f64::from(h);
        let span_x = (max_xy[0] - min_xy[0]).max(1.0);
        let span_y = (max_xy[1] - min_xy[1]).max(1.0);
        let scale = ((fw - 2.0 * pad) / span_x).min((fh - 2.0 * pad) / span_y);
        Self {
            min_x: min_xy[0],
            min_y: min_xy[1],
            scale,
            offset_x: 0.5 * (fw - span_x * scale),
            offset_y: 0.5 * (fh - span_y * scale),
            height: fh,
        }
    }

    fn to_px(&self, x: f64, y: f64) -> (f64, f64) {
        let sx = self.offset_x + (x - self.min_x) * self.scale;
        let sy = self.height - (self.offset_y + (y - self.min_y) * self.scale);
        (sx, sy)
    }

    fn to_px_i32(&self, x: f64, y: f64) -> (i32, i32) {
        let (sx, sy) = self.to_px(x, y);
        (sx.round() as i32, sy.round() as i32)
    }
}

fn extract_plan_primitives<'a>(
    graph: &'a PigGraph,
    cut_elevation_m: Option<f64>,
) -> (Vec<PlanBox<'a>>, Vec<PlanGrid<'a>>, [f64; 2], [f64; 2]) {
    let mut boxes = Vec::new();
    let mut grids = Vec::new();
    let mut min_xy = [f64::INFINITY, f64::INFINITY];
    let mut max_xy = [f64::NEG_INFINITY, f64::NEG_INFINITY];

    for node in graph.nodes().values() {
        match &node.payload {
            NodePayload::BoxSolid { origin, size } => {
                let z0 = origin[2].min(origin[2] + size[2]);
                let z1 = origin[2].max(origin[2] + size[2]);
                if let Some(cut_z) = cut_elevation_m
                    && (cut_z < z0 - 0.5 || cut_z > z1 + 0.5)
                {
                    continue;
                }
                let x0 = origin[0].min(origin[0] + size[0]);
                let x1 = origin[0].max(origin[0] + size[0]);
                let y0 = origin[1].min(origin[1] + size[1]);
                let y1 = origin[1].max(origin[1] + size[1]);
                min_xy[0] = min_xy[0].min(x0);
                min_xy[1] = min_xy[1].min(y0);
                max_xy[0] = max_xy[0].max(x1);
                max_xy[1] = max_xy[1].max(y1);
                boxes.push(PlanBox {
                    name: node.name.as_str(),
                    kind: node.kind,
                    min_x: x0,
                    min_y: y0,
                    max_x: x1,
                    max_y: y1,
                });
            }
            NodePayload::CylinderSolid { origin, radius, .. } => {
                let r = radius.abs();
                let x0 = origin[0] - r;
                let x1 = origin[0] + r;
                let y0 = origin[1] - r;
                let y1 = origin[1] + r;
                min_xy[0] = min_xy[0].min(x0);
                min_xy[1] = min_xy[1].min(y0);
                max_xy[0] = max_xy[0].max(x1);
                max_xy[1] = max_xy[1].max(y1);
                boxes.push(PlanBox {
                    name: node.name.as_str(),
                    kind: node.kind,
                    min_x: x0,
                    min_y: y0,
                    max_x: x1,
                    max_y: y1,
                });
            }
            NodePayload::GridAxis { start, end, label } => {
                min_xy[0] = min_xy[0].min(start[0].min(end[0]));
                min_xy[1] = min_xy[1].min(start[1].min(end[1]));
                max_xy[0] = max_xy[0].max(start[0].max(end[0]));
                max_xy[1] = max_xy[1].max(start[1].max(end[1]));
                grids.push(PlanGrid {
                    label: label.as_str(),
                    start: *start,
                    end: *end,
                });
            }
            _ => {}
        }
    }

    if !min_xy[0].is_finite() {
        min_xy = [0.0, 0.0];
        max_xy = [20.0, 14.0];
    }
    (boxes, grids, min_xy, max_xy)
}

/// Renders a headless 2D architectural floor-plan SVG document from `graph`.
pub fn render_plan_svg(graph: &PigGraph, opts: &PlanRenderOptions) -> Result<String, AecrAxpError> {
    let (w, h) = validate_dims(opts.width, opts.height)?;
    let (boxes, grids, min_xy, max_xy) = extract_plan_primitives(graph, opts.cut_elevation_m);

    let vp = Viewport2d::new(w, h, 48.0, min_xy, max_xy);

    let (bg, fg, grid_col, wall_fill, wall_stroke, open_fill, slab_fill) = if opts.dark_mode {
        (
            "#14181F", "#E6ECF5", "#3A4556", "#3E4C61", "#A9C1E8", "#E09F3E", "#1E2530",
        )
    } else {
        (
            "#FFFFFF", "#1B222C", "#BCC6D4", "#D8E0EA", "#1B222C", "#F4B942", "#F4F6F9",
        )
    };

    let mut svg = String::with_capacity(8192);
    let _ = writeln!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">"#
    );
    let _ = writeln!(svg, r#"  <rect width="{w}" height="{h}" fill="{bg}"/>"#);

    if let Some(level) = &opts.level_label {
        let escaped = xml_escape(level);
        let _ = writeln!(
            svg,
            r#"  <text x="16" y="24" font-family="sans-serif" font-size="14" font-weight="600" fill="{fg}">{escaped}</text>"#
        );
    }

    if opts.show_grid {
        for g in &grids {
            let (x1, y1) = vp.to_px(g.start[0], g.start[1]);
            let (x2, y2) = vp.to_px(g.end[0], g.end[1]);
            let label = xml_escape(g.label);
            let _ = writeln!(
                svg,
                r#"  <line x1="{x1:.2}" y1="{y1:.2}" x2="{x2:.2}" y2="{y2:.2}" stroke="{grid_col}" stroke-width="1" stroke-dasharray="6,4"/>"#
            );
            let _ = writeln!(
                svg,
                r#"  <circle cx="{x1:.2}" cy="{y1:.2}" r="10" fill="{bg}" stroke="{grid_col}" stroke-width="1.2"/>"#
            );
            let _ = writeln!(
                svg,
                r#"  <text x="{x1:.2}" y="{:.2}" text-anchor="middle" font-family="sans-serif" font-size="10" fill="{fg}">{label}</text>"#,
                y1 + 3.5
            );
        }
    }

    // Draw slabs first so walls and openings layer cleanly on top.
    for b in boxes.iter().filter(|b| is_slab_name(b.name)) {
        let (x0, y0) = vp.to_px(b.min_x, b.max_y);
        let (x1, y1) = vp.to_px(b.max_x, b.min_y);
        let rw = (x1 - x0).max(1.0);
        let rh = (y1 - y0).max(1.0);
        let _ = writeln!(
            svg,
            r#"  <rect x="{x0:.2}" y="{y0:.2}" width="{rw:.2}" height="{rh:.2}" fill="{slab_fill}" stroke="{grid_col}" stroke-width="1"/>"#
        );
    }

    for b in boxes.iter().filter(|b| !is_slab_name(b.name)) {
        let (x0, y0) = vp.to_px(b.min_x, b.max_y);
        let (x1, y1) = vp.to_px(b.max_x, b.min_y);
        let rw = (x1 - x0).max(2.0);
        let rh = (y1 - y0).max(2.0);
        let fill = if matches!(b.kind, NodeKind::Opening) {
            open_fill
        } else {
            wall_fill
        };
        let _ = writeln!(
            svg,
            r#"  <rect x="{x0:.2}" y="{y0:.2}" width="{rw:.2}" height="{rh:.2}" fill="{fill}" stroke="{wall_stroke}" stroke-width="1.5"/>"#
        );
        if opts.show_labels {
            let cx = x0 + 0.5 * rw;
            let cy = y0 + 0.5 * rh + 3.5;
            let label = xml_escape(b.name);
            let _ = writeln!(
                svg,
                r#"  <text x="{cx:.2}" y="{cy:.2}" text-anchor="middle" font-family="sans-serif" font-size="10" fill="{fg}">{label}</text>"#
            );
        }
    }

    svg.push_str("</svg>\n");
    Ok(svg)
}

/// Renders a headless 2D architectural floor-plan PNG image from `graph` using a pure-Rust
/// CPU rasterizer and PNG encoder.
pub fn render_plan_png(
    graph: &PigGraph,
    opts: &PlanRenderOptions,
) -> Result<Vec<u8>, AecrAxpError> {
    let (w, h) = validate_dims(opts.width, opts.height)?;
    let (boxes, grids, min_xy, max_xy) = extract_plan_primitives(graph, opts.cut_elevation_m);

    let bg = if opts.dark_mode {
        [20_u8, 24, 31, 255]
    } else {
        [255_u8, 255, 255, 255]
    };
    let grid_col = if opts.dark_mode {
        [58_u8, 69, 86, 255]
    } else {
        [188_u8, 198, 212, 255]
    };
    let wall_fill = if opts.dark_mode {
        [62_u8, 76, 97, 255]
    } else {
        [216_u8, 224, 234, 255]
    };
    let wall_stroke = if opts.dark_mode {
        [169_u8, 193, 232, 255]
    } else {
        [27_u8, 34, 44, 255]
    };
    let open_fill = [244_u8, 185, 66, 255];
    let slab_fill = if opts.dark_mode {
        [30_u8, 37, 48, 255]
    } else {
        [244_u8, 246, 249, 255]
    };

    let mut fb = Framebuffer::new(w, h, bg);
    let vp = Viewport2d::new(w, h, 48.0, min_xy, max_xy);

    if opts.show_grid {
        for g in &grids {
            let (x1, y1) = vp.to_px_i32(g.start[0], g.start[1]);
            let (x2, y2) = vp.to_px_i32(g.end[0], g.end[1]);
            fb.draw_line(x1, y1, x2, y2, grid_col);
        }
    }

    for b in boxes.iter().filter(|b| is_slab_name(b.name)) {
        let (x0, y0) = vp.to_px_i32(b.min_x, b.max_y);
        let (x1, y1) = vp.to_px_i32(b.max_x, b.min_y);
        fb.fill_rect(x0, y0, x1, y1, slab_fill);
        fb.stroke_rect(x0, y0, x1, y1, grid_col);
    }

    for b in boxes.iter().filter(|b| !is_slab_name(b.name)) {
        let (x0, y0) = vp.to_px_i32(b.min_x, b.max_y);
        let (x1, y1) = vp.to_px_i32(b.max_x, b.min_y);
        let fill = if matches!(b.kind, NodeKind::Opening) {
            open_fill
        } else {
            wall_fill
        };
        fb.fill_rect(x0, y0, x1, y1, fill);
        fb.stroke_rect(x0, y0, x1, y1, wall_stroke);
    }

    fb.encode_png()
}

struct ProjectedFace {
    depth: f64,
    pts: [(f64, f64); 4],
    shade: f64,
    is_opening: bool,
}

fn project_iso_point(p: [f64; 3], az_rad: f64, el_rad: f64) -> [f64; 3] {
    let (sa, ca) = az_rad.sin_cos();
    let (se, ce) = el_rad.sin_cos();
    let rx = p[0] * ca - p[1] * sa;
    let ry = p[0] * sa + p[1] * ca;
    let rz = p[2];
    let sx = rx;
    let sy = ry * se + rz * ce;
    let depth = ry * ce - rz * se;
    [sx, sy, depth]
}

fn build_still_faces(
    graph: &PigGraph,
    az_deg: f64,
    el_deg: f64,
) -> (Vec<ProjectedFace>, [f64; 2], [f64; 2]) {
    let az = az_deg.to_radians();
    let el = el_deg.to_radians();
    let mut faces = Vec::new();
    let mut min_xy = [f64::INFINITY, f64::INFINITY];
    let mut max_xy = [f64::NEG_INFINITY, f64::NEG_INFINITY];

    let face_defs: [([usize; 4], f64); 6] = [
        ([4, 5, 6, 7], 1.00), // +Z top
        ([0, 1, 5, 4], 0.82), // -Y front
        ([1, 2, 6, 5], 0.72), // +X right
        ([2, 3, 7, 6], 0.65), // +Y back
        ([3, 0, 4, 7], 0.76), // -X left
        ([0, 3, 2, 1], 0.55), // -Z bottom
    ];

    for node in graph.nodes().values() {
        let NodePayload::BoxSolid { origin, size } = node.payload else {
            continue;
        };
        let x0 = origin[0].min(origin[0] + size[0]);
        let x1 = origin[0].max(origin[0] + size[0]);
        let y0 = origin[1].min(origin[1] + size[1]);
        let y1 = origin[1].max(origin[1] + size[1]);
        let z0 = origin[2].min(origin[2] + size[2]);
        let z1 = origin[2].max(origin[2] + size[2]);

        let corners = [
            [x0, y0, z0],
            [x1, y0, z0],
            [x1, y1, z0],
            [x0, y1, z0],
            [x0, y0, z1],
            [x1, y0, z1],
            [x1, y1, z1],
            [x0, y1, z1],
        ];
        let proj = corners.map(|c| project_iso_point(c, az, el));
        for p in &proj {
            min_xy[0] = min_xy[0].min(p[0]);
            min_xy[1] = min_xy[1].min(p[1]);
            max_xy[0] = max_xy[0].max(p[0]);
            max_xy[1] = max_xy[1].max(p[1]);
        }

        let is_opening = matches!(node.kind, NodeKind::Opening);
        for (idx, shade) in face_defs {
            let depth =
                0.25 * (proj[idx[0]][2] + proj[idx[1]][2] + proj[idx[2]][2] + proj[idx[3]][2]);
            let pts = [
                (proj[idx[0]][0], proj[idx[0]][1]),
                (proj[idx[1]][0], proj[idx[1]][1]),
                (proj[idx[2]][0], proj[idx[2]][1]),
                (proj[idx[3]][0], proj[idx[3]][1]),
            ];
            faces.push(ProjectedFace {
                depth,
                pts,
                shade,
                is_opening,
            });
        }
    }

    faces.sort_by(|a, b| a.depth.total_cmp(&b.depth));
    if !min_xy[0].is_finite() {
        min_xy = [-10.0, -10.0];
        max_xy = [10.0, 10.0];
    }
    (faces, min_xy, max_xy)
}

fn face_rgb(is_opening: bool, dark_mode: bool, shade: f64) -> [u8; 3] {
    let base = if is_opening {
        [235.0, 170.0, 65.0]
    } else if dark_mode {
        [110.0, 135.0, 170.0]
    } else {
        [198.0, 210.0, 226.0]
    };
    [
        (base[0] * shade).round() as u8,
        (base[1] * shade).round() as u8,
        (base[2] * shade).round() as u8,
    ]
}

/// Renders a headless 3D isometric shaded/wireframe SVG still from `graph`.
pub fn render_still_svg(
    graph: &PigGraph,
    opts: &StillRenderOptions,
) -> Result<String, AecrAxpError> {
    let (w, h) = validate_dims(opts.width, opts.height)?;
    let (faces, min_xy, max_xy) = build_still_faces(graph, opts.azimuth_deg, opts.elevation_deg);
    let vp = Viewport2d::new(w, h, 40.0, min_xy, max_xy);

    let bg = if opts.dark_mode { "#12161E" } else { "#F7F9FC" };
    let stroke = if opts.dark_mode { "#9DB4D6" } else { "#243040" };

    let mut svg = String::with_capacity(12_288);
    let _ = writeln!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">"#
    );
    let _ = writeln!(svg, r#"  <rect width="{w}" height="{h}" fill="{bg}"/>"#);

    for face in &faces {
        let p0 = vp.to_px(face.pts[0].0, face.pts[0].1);
        let p1 = vp.to_px(face.pts[1].0, face.pts[1].1);
        let p2 = vp.to_px(face.pts[2].0, face.pts[2].1);
        let p3 = vp.to_px(face.pts[3].0, face.pts[3].1);
        let [r, g, b] = face_rgb(face.is_opening, opts.dark_mode, face.shade);
        let stroke_attr = if opts.wireframe { stroke } else { "none" };
        let _ = writeln!(
            svg,
            r#"  <polygon points="{:.2},{:.2} {:.2},{:.2} {:.2},{:.2} {:.2},{:.2}" fill="rgb({r},{g},{b})" stroke="{stroke_attr}" stroke-width="0.9"/>"#,
            p0.0, p0.1, p1.0, p1.1, p2.0, p2.1, p3.0, p3.1
        );
    }

    svg.push_str("</svg>\n");
    Ok(svg)
}

/// Renders a headless 3D isometric wireframe PNG still from `graph`.
pub fn render_still_png(
    graph: &PigGraph,
    opts: &StillRenderOptions,
) -> Result<Vec<u8>, AecrAxpError> {
    let (w, h) = validate_dims(opts.width, opts.height)?;
    let (faces, min_xy, max_xy) = build_still_faces(graph, opts.azimuth_deg, opts.elevation_deg);

    let bg = if opts.dark_mode {
        [18_u8, 22, 30, 255]
    } else {
        [247_u8, 249, 252, 255]
    };
    let edge_col = if opts.dark_mode {
        [157_u8, 180, 214, 255]
    } else {
        [36_u8, 48, 64, 255]
    };

    let mut fb = Framebuffer::new(w, h, bg);
    let vp = Viewport2d::new(w, h, 40.0, min_xy, max_xy);

    for face in &faces {
        let pts = [
            vp.to_px_i32(face.pts[0].0, face.pts[0].1),
            vp.to_px_i32(face.pts[1].0, face.pts[1].1),
            vp.to_px_i32(face.pts[2].0, face.pts[2].1),
            vp.to_px_i32(face.pts[3].0, face.pts[3].1),
        ];
        let [r, g, b] = face_rgb(face.is_opening, opts.dark_mode, face.shade);
        fb.fill_quad(pts, [r, g, b, 255]);
        if opts.wireframe {
            for i in 0..4 {
                let a = pts[i];
                let b = pts[(i + 1) % 4];
                fb.draw_line(a.0, a.1, b.0, b.1, edge_col);
            }
        }
    }

    fb.encode_png()
}

struct Framebuffer {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl Framebuffer {
    fn new(width: u32, height: u32, bg: [u8; 4]) -> Self {
        let total = (width as usize).saturating_mul(height as usize);
        let mut pixels = Vec::with_capacity(total.saturating_mul(4));
        for _ in 0..total {
            pixels.extend_from_slice(&bg);
        }
        Self {
            width,
            height,
            pixels,
        }
    }

    fn set_px(&mut self, x: i32, y: i32, rgba: [u8; 4]) {
        if x < 0 || y < 0 {
            return;
        }
        let ux = x as u32;
        let uy = y as u32;
        if ux >= self.width || uy >= self.height {
            return;
        }
        let idx = ((uy as usize) * (self.width as usize) + (ux as usize)) * 4;
        if idx + 4 <= self.pixels.len() {
            self.pixels[idx..idx + 4].copy_from_slice(&rgba);
        }
    }

    fn fill_rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, rgba: [u8; 4]) {
        let lx = x0.min(x1).max(0);
        let rx = x0.max(x1).min(self.width as i32 - 1);
        let ty = y0.min(y1).max(0);
        let by = y0.max(y1).min(self.height as i32 - 1);
        for y in ty..=by {
            for x in lx..=rx {
                self.set_px(x, y, rgba);
            }
        }
    }

    fn stroke_rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, rgba: [u8; 4]) {
        self.draw_line(x0, y0, x1, y0, rgba);
        self.draw_line(x1, y0, x1, y1, rgba);
        self.draw_line(x1, y1, x0, y1, rgba);
        self.draw_line(x0, y1, x0, y0, rgba);
    }

    fn fill_quad(&mut self, pts: [(i32, i32); 4], rgba: [u8; 4]) {
        self.fill_triangle(pts[0], pts[1], pts[2], rgba);
        self.fill_triangle(pts[0], pts[2], pts[3], rgba);
    }

    fn fill_triangle(&mut self, a: (i32, i32), b: (i32, i32), c: (i32, i32), rgba: [u8; 4]) {
        let min_x = a.0.min(b.0).min(c.0).max(0);
        let max_x = a.0.max(b.0).max(c.0).min(self.width as i32 - 1);
        let min_y = a.1.min(b.1).min(c.1).max(0);
        let max_y = a.1.max(b.1).max(c.1).min(self.height as i32 - 1);

        let edge = |p0: (i32, i32), p1: (i32, i32), px: i32, py: i32| -> i64 {
            i64::from(px - p0.0) * i64::from(p1.1 - p0.1)
                - i64::from(py - p0.1) * i64::from(p1.0 - p0.0)
        };
        let area = edge(a, b, c.0, c.1);
        if area == 0 {
            return;
        }
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let w0 = edge(b, c, x, y);
                let w1 = edge(c, a, x, y);
                let w2 = edge(a, b, x, y);
                let inside = if area > 0 {
                    w0 >= 0 && w1 >= 0 && w2 >= 0
                } else {
                    w0 <= 0 && w1 <= 0 && w2 <= 0
                };
                if inside {
                    self.set_px(x, y, rgba);
                }
            }
        }
    }

    fn draw_line(&mut self, mut x0: i32, mut y0: i32, x1: i32, y1: i32, rgba: [u8; 4]) {
        let dx = (x1 - x0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let dy = -(y1 - y0).abs();
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        loop {
            self.set_px(x0, y0, rgba);
            if x0 == x1 && y0 == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x0 += sx;
            }
            if e2 <= dx {
                err += dx;
                y0 += sy;
            }
        }
    }

    fn encode_png(&self) -> Result<Vec<u8>, AecrAxpError> {
        let mut buf = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut buf, self.width, self.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder
                .write_header()
                .map_err(|err| AecrAxpError::InvalidInput(format!("PNG header error: {err}")))?;
            writer
                .write_image_data(&self.pixels)
                .map_err(|err| AecrAxpError::InvalidInput(format!("PNG encode error: {err}")))?;
        }
        Ok(buf)
    }
}
