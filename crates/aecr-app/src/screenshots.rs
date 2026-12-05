//! Pure-Rust headless screenshot capture for `AECR Studio` via `DioxusDocument`,
//! `blitz-paint`, `anyrender_vello_cpu`, and `png`.

use std::path::{Path, PathBuf};

use anyrender::ImageRenderer as _;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::Document as _;
use blitz_traits::shell::{ColorScheme, Viewport};
use dioxus_native::prelude::VirtualDom;
use dioxus_native::{DioxusDocument, DocumentConfig};

use crate::components::{StudioRoot, StudioRootProps};
use crate::error::AppError;
use crate::state::{StudioView, ThemeMode};

/// Default logical width in pixels for studio documentation screenshots.
pub const DEFAULT_SHOT_WIDTH: u32 = 1440;

/// Default logical height in pixels for studio documentation screenshots.
pub const DEFAULT_SHOT_HEIGHT: u32 = 900;

/// Declarative specification for a single headless `AECR Studio` screenshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenshotSpec {
    /// File stem (without `.png`) under `<out_dir>/<theme>/<slug>.png`.
    pub slug: &'static str,
    /// Studio workspace view to mount in [`StudioRoot`].
    pub view: StudioView,
    /// Visual theme (`Dark` or `Light`).
    pub theme: ThemeMode,
    /// Output image width in physical pixels.
    pub width: u32,
    /// Output image height in physical pixels.
    pub height: u32,
    /// Whether the `Cmd+K` command palette modal overlay is open during capture.
    pub open_command_palette: bool,
}

/// Returns the default matrix of 8 `AECR Studio` presets across both `Dark` and `Light`
/// themes at `1440 x 900` (16 PNGs total).
#[must_use]
pub fn default_studio_shots() -> Vec<ScreenshotSpec> {
    const VIEWS: &[(&str, StudioView, bool)] = &[
        ("studio-3d-model", StudioView::Model3D, false),
        ("studio-2d-sheet", StudioView::PlanSheet2D, false),
        ("studio-5d-boq", StudioView::CostBoq5D, false),
        ("studio-code-audit", StudioView::CodeAudit, false),
        ("studio-ai-diff", StudioView::AiDiff, false),
        ("studio-sync-cde", StudioView::SyncCde, false),
        ("studio-clash-coord", StudioView::ClashCoord, false),
        ("studio-command-palette", StudioView::Model3D, true),
    ];

    let mut shots = Vec::with_capacity(VIEWS.len() * 2);
    for theme in [ThemeMode::Dark, ThemeMode::Light] {
        for &(slug, view, open_command_palette) in VIEWS {
            shots.push(ScreenshotSpec {
                slug,
                view,
                theme,
                width: DEFAULT_SHOT_WIDTH,
                height: DEFAULT_SHOT_HEIGHT,
                open_command_palette,
            });
        }
    }
    shots
}

/// Renders a single [`ScreenshotSpec`] headlessly into straight-alpha RGBA8 pixels
/// (`width * height * 4` bytes).
///
/// # Errors
///
/// Returns [`AppError::InvalidInput`] if `width` or `height` is zero or exceeds `u16::MAX`.
pub fn render_shot_rgba8(spec: &ScreenshotSpec) -> Result<Vec<u8>, AppError> {
    if spec.width == 0 || spec.height == 0 {
        return Err(AppError::InvalidInput(format!(
            "screenshot dimensions must be non-zero, got {}x{}",
            spec.width, spec.height
        )));
    }
    if spec.width > u32::from(u16::MAX) || spec.height > u32::from(u16::MAX) {
        return Err(AppError::InvalidInput(format!(
            "screenshot dimensions exceed u16::MAX, got {}x{}",
            spec.width, spec.height
        )));
    }

    let vdom = VirtualDom::new_with_props(
        StudioRoot,
        StudioRootProps {
            initial_view: spec.view,
            initial_theme: spec.theme,
            open_command_palette: spec.open_command_palette,
        },
    );

    let color_scheme = match spec.theme {
        ThemeMode::Dark => ColorScheme::Dark,
        ThemeMode::Light => ColorScheme::Light,
    };

    let config = DocumentConfig {
        viewport: Some(Viewport::new(spec.width, spec.height, 1.0, color_scheme)),
        ..Default::default()
    };

    let mut doc = DioxusDocument::new(vdom, config);
    doc.initial_build();
    doc.resolve_and_settle(0.0, None);

    let mut renderer = VelloCpuImageRenderer::new(spec.width, spec.height);
    let mut rgba = Vec::new();
    renderer.render_to_vec(
        |painter| {
            let mut inner = doc.inner.borrow_mut();
            blitz_paint::paint_scene(painter, &mut inner, 1.0, spec.width, spec.height, 0, 0);
        },
        &mut rgba,
    );

    unpremultiply_rgba8(&mut rgba);
    Ok(rgba)
}

/// Renders a single [`ScreenshotSpec`] headlessly and encodes the result as an 8-bit RGBA PNG.
///
/// # Errors
///
/// Returns [`AppError::InvalidInput`] for invalid dimensions or [`AppError::Screenshot`] if
/// PNG encoding fails.
pub fn render_shot_png(spec: &ScreenshotSpec) -> Result<Vec<u8>, AppError> {
    let rgba = render_shot_rgba8(spec)?;
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, spec.width, spec.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|err| AppError::Screenshot(format!("PNG header error: {err}")))?;
        writer
            .write_image_data(&rgba)
            .map_err(|err| AppError::Screenshot(format!("PNG data error: {err}")))?;
    }
    Ok(out)
}

/// Renders every shot from [`default_studio_shots`] and writes `<out_dir>/dark/<slug>.png`
/// and `<out_dir>/light/<slug>.png`.
///
/// # Errors
///
/// Returns [`AppError::Io`] if directory creation or file writing fails, or
/// [`AppError::Screenshot`] if rendering or PNG encoding fails.
pub fn capture_all_shots(out_dir: &Path) -> Result<Vec<PathBuf>, AppError> {
    let dark_dir = out_dir.join("dark");
    let light_dir = out_dir.join("light");
    std::fs::create_dir_all(&dark_dir)?;
    std::fs::create_dir_all(&light_dir)?;

    let shots = default_studio_shots();
    let mut written = Vec::with_capacity(shots.len());

    for shot in &shots {
        let theme_dir = match shot.theme {
            ThemeMode::Dark => &dark_dir,
            ThemeMode::Light => &light_dir,
        };
        let path = theme_dir.join(format!("{}.png", shot.slug));
        let png_bytes = render_shot_png(shot)?;
        std::fs::write(&path, png_bytes)?;
        written.push(path);
    }

    Ok(written)
}

/// Converts premultiplied RGBA8 pixels in-place to straight-alpha RGBA8.
fn unpremultiply_rgba8(rgba: &mut [u8]) {
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a > 0 && a < 255 {
            let a16 = u16::from(a);
            let half = a16 / 2;
            px[0] = ((u16::from(px[0]) * 255 + half) / a16).min(255) as u8;
            px[1] = ((u16::from(px[1]) * 255 + half) / a16).min(255) as u8;
            px[2] = ((u16::from(px[2]) * 255 + half) / a16).min(255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{ScreenshotSpec, default_studio_shots, render_shot_png, render_shot_rgba8};
    use crate::error::AppError;
    use crate::state::{StudioView, ThemeMode};

    #[test]
    fn default_studio_shots_covers_eight_views_in_both_themes() {
        let shots = default_studio_shots();
        assert_eq!(shots.len(), 16);
        let dark_count = shots.iter().filter(|s| s.theme == ThemeMode::Dark).count();
        let light_count = shots.iter().filter(|s| s.theme == ThemeMode::Light).count();
        assert_eq!(dark_count, 8);
        assert_eq!(light_count, 8);
        let palette_shots = shots
            .iter()
            .filter(|s| s.slug == "studio-command-palette" && s.open_command_palette)
            .count();
        assert_eq!(palette_shots, 2);
        let clash_shots = shots
            .iter()
            .filter(|s| s.slug == "studio-clash-coord" && s.view == StudioView::ClashCoord)
            .count();
        assert_eq!(clash_shots, 2);
    }

    #[test]
    fn renders_studio_shot_png_headlessly() -> Result<(), AppError> {
        let spec = ScreenshotSpec {
            slug: "studio-3d-model",
            view: StudioView::Model3D,
            theme: ThemeMode::Dark,
            width: 640,
            height: 400,
            open_command_palette: false,
        };

        let rgba = render_shot_rgba8(&spec)?;
        assert_eq!(rgba.len(), 640 * 400 * 4);

        let distinct_colors: HashSet<[u8; 3]> = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .step_by(17)
            .map(|px| [px[0], px[1], px[2]])
            .collect();
        assert!(
            distinct_colors.len() > 8,
            "expected non-uniform rendered pixels, got {} distinct colors",
            distinct_colors.len()
        );

        let png_bytes = render_shot_png(&spec)?;
        assert!(
            png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            "rendered bytes must start with PNG magic header"
        );
        assert!(png_bytes.len() > 1024);
        Ok(())
    }
}
