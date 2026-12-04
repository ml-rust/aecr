//! ISO 13567 / AIA architectural CAD layer definitions and HLR segment classification.

use std::collections::BTreeMap;

use cadr::hlr::{EdgeOrigin, ProjectedSegment, SegmentVisibility};
use serde::{Deserialize, Serialize};

/// CAD stroke dash pattern for plotted architectural layers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum LineType {
    /// Solid continuous pen stroke.
    Continuous,
    /// Short even dash pattern for hidden or overhead edges.
    Dashed,
    /// Long-short alternating centerline stroke for grid axes.
    Center,
    /// Dash-dot stroke for section axes and property boundaries.
    DashDot,
}

impl LineType {
    /// Returns the canonical ASCII DXF linetype table name.
    #[must_use]
    pub const fn dxf_name(self) -> &'static str {
        match self {
            Self::Continuous => "CONTINUOUS",
            Self::Dashed => "DASHED",
            Self::Center => "CENTER",
            Self::DashDot => "DASHDOT",
        }
    }

    /// Returns an SVG `stroke-dasharray` attribute value in millimeters, or `None` for continuous.
    #[must_use]
    pub const fn svg_dasharray(self) -> Option<&'static str> {
        match self {
            Self::Continuous => None,
            Self::Dashed => Some("4.0,2.0"),
            Self::Center => Some("8.0,2.0,2.0,2.0"),
            Self::DashDot => Some("6.0,2.0,1.0,2.0"),
        }
    }

    /// Returns a PDF 1.4 dash array and phase in points (`[..] 0`).
    #[must_use]
    pub const fn pdf_dash_operator(self) -> &'static str {
        match self {
            Self::Continuous => "[] 0 d",
            Self::Dashed => "[6.0 3.0] 0 d",
            Self::Center => "[12.0 3.0 3.0 3.0] 0 d",
            Self::DashDot => "[9.0 3.0 1.5 3.0] 0 d",
        }
    }
}

/// Plotting attributes associated with a [`DrawingLayer`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayerStyle {
    /// Canonical ISO 13567 / AIA layer identifier.
    pub name: &'static str,
    /// AutoCAD Color Index (`1..=255`).
    pub aci_color: u16,
    /// Plotted pen width in sheet millimeters.
    pub lineweight_mm: f64,
    /// Stroke dash pattern.
    pub linetype: LineType,
    /// Display and PDF/SVG stroke color as sRGB bytes.
    pub rgb: [u8; 3],
}

impl LayerStyle {
    /// Returns the DXF R2000 group code `370` lineweight in hundredths of a millimeter.
    #[must_use]
    pub fn dxf_lineweight_hundredths(self) -> i32 {
        (self.lineweight_mm * 100.0).round() as i32
    }
}

/// Standard ISO 13567 / AIA architectural CAD drawing layers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum DrawingLayer {
    /// Sectioned structural walls and columns (`A-WALL-CUT`).
    WallCut,
    /// Visible wall and building elevation lines beyond the cut plane (`A-WALL-ELEV`).
    WallElev,
    /// Hidden or occluded structural edges behind foreground geometry (`A-WALL-HIDN`).
    WallHidn,
    /// Doors, windows, frames, and fenestration schedules (`A-DOOR-WIND`).
    DoorWind,
    /// Staircase treads, risers, nosings, and handrails (`A-STAIR`).
    Stair,
    /// Roof ridges, eaves, slopes, and overhangs (`A-ROOF`).
    Roof,
    /// Architectural section cut hatching and solid material fills (`A-HATCH`).
    Hatch,
    /// Structural grid axes and datum grid bubbles (`A-GRID`).
    Grid,
    /// Dimension lines, ticks, extension lines, and span text (`A-DIM`).
    Dim,
    /// General annotations, room tags, and title block text (`A-ANNO-TEXT`).
    AnnoText,
    /// Drawing sheet title block frame and metadata cells (`A-TITLEBLK`).
    TitleBlk,
    /// ISO sheet outer and filing margin border (`A-BORDER`).
    Border,
}

/// Fixed deterministic draw order from background fills up to outer border.
const ALL_DRAWING_LAYERS: [DrawingLayer; 12] = [
    DrawingLayer::Hatch,
    DrawingLayer::Grid,
    DrawingLayer::WallHidn,
    DrawingLayer::WallElev,
    DrawingLayer::DoorWind,
    DrawingLayer::Stair,
    DrawingLayer::Roof,
    DrawingLayer::WallCut,
    DrawingLayer::Dim,
    DrawingLayer::AnnoText,
    DrawingLayer::TitleBlk,
    DrawingLayer::Border,
];

impl DrawingLayer {
    /// Returns all twelve [`DrawingLayer`] variants in deterministic painter render order.
    #[must_use]
    pub const fn all() -> &'static [DrawingLayer; 12] {
        &ALL_DRAWING_LAYERS
    }

    /// Returns the canonical ISO 13567 / AIA layer name string.
    #[must_use]
    pub const fn name(self) -> &'static str {
        self.style().name
    }

    /// Returns the full CAD plotting [`LayerStyle`] for this layer.
    #[must_use]
    pub const fn style(self) -> LayerStyle {
        match self {
            Self::WallCut => LayerStyle {
                name: "A-WALL-CUT",
                aci_color: 7,
                lineweight_mm: 0.50,
                linetype: LineType::Continuous,
                rgb: [0, 0, 0],
            },
            Self::WallElev => LayerStyle {
                name: "A-WALL-ELEV",
                aci_color: 3,
                lineweight_mm: 0.25,
                linetype: LineType::Continuous,
                rgb: [32, 32, 32],
            },
            Self::WallHidn => LayerStyle {
                name: "A-WALL-HIDN",
                aci_color: 8,
                lineweight_mm: 0.18,
                linetype: LineType::Dashed,
                rgb: [120, 120, 120],
            },
            Self::DoorWind => LayerStyle {
                name: "A-DOOR-WIND",
                aci_color: 4,
                lineweight_mm: 0.25,
                linetype: LineType::Continuous,
                rgb: [0, 102, 153],
            },
            Self::Stair => LayerStyle {
                name: "A-STAIR",
                aci_color: 6,
                lineweight_mm: 0.25,
                linetype: LineType::Continuous,
                rgb: [48, 48, 48],
            },
            Self::Roof => LayerStyle {
                name: "A-ROOF",
                aci_color: 2,
                lineweight_mm: 0.35,
                linetype: LineType::Continuous,
                rgb: [64, 42, 20],
            },
            Self::Hatch => LayerStyle {
                name: "A-HATCH",
                aci_color: 9,
                lineweight_mm: 0.13,
                linetype: LineType::Continuous,
                rgb: [140, 140, 140],
            },
            Self::Grid => LayerStyle {
                name: "A-GRID",
                aci_color: 1,
                lineweight_mm: 0.18,
                linetype: LineType::Center,
                rgb: [180, 32, 32],
            },
            Self::Dim => LayerStyle {
                name: "A-DIM",
                aci_color: 5,
                lineweight_mm: 0.18,
                linetype: LineType::Continuous,
                rgb: [0, 72, 144],
            },
            Self::AnnoText => LayerStyle {
                name: "A-ANNO-TEXT",
                aci_color: 7,
                lineweight_mm: 0.25,
                linetype: LineType::Continuous,
                rgb: [0, 0, 0],
            },
            Self::TitleBlk => LayerStyle {
                name: "A-TITLEBLK",
                aci_color: 7,
                lineweight_mm: 0.35,
                linetype: LineType::Continuous,
                rgb: [0, 0, 0],
            },
            Self::Border => LayerStyle {
                name: "A-BORDER",
                aci_color: 7,
                lineweight_mm: 0.50,
                linetype: LineType::Continuous,
                rgb: [0, 0, 0],
            },
        }
    }
}

/// Assigns a [`DrawingLayer`] to a projected HLR segment using visibility and optional solid-index overrides.
#[must_use]
pub fn classify_segment_layer(
    seg: &ProjectedSegment,
    solid_layers: &BTreeMap<u32, DrawingLayer>,
) -> DrawingLayer {
    match seg.visibility {
        SegmentVisibility::Hidden => DrawingLayer::WallHidn,
        SegmentVisibility::Cut => match seg.origin {
            EdgeOrigin::SectionCut(solid_id) => solid_layers
                .get(&solid_id.index())
                .copied()
                .unwrap_or(DrawingLayer::WallCut),
            EdgeOrigin::BrepEdge(_) | EdgeOrigin::Silhouette(_) => DrawingLayer::WallCut,
        },
        SegmentVisibility::Visible => DrawingLayer::WallElev,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use cadr::brep::BrepModel;
    use cadr::hlr::{EdgeOrigin, HlrConfig, SegmentVisibility, ViewProjection, compute_hlr};

    use super::{DrawingLayer, LineType, classify_segment_layer};
    use crate::error::DrawError;

    #[test]
    fn all_drawing_layers_have_unique_names_and_valid_styles() {
        let mut names = BTreeSet::new();
        for &layer in DrawingLayer::all() {
            let style = layer.style();
            assert!(names.insert(style.name));
            assert!(style.name.starts_with("A-"));
            assert!(style.lineweight_mm > 0.0);
            assert!((1..=255).contains(&style.aci_color));
            assert!(style.dxf_lineweight_hundredths() >= 13);
        }
        assert_eq!(names.len(), 12);
        assert_eq!(DrawingLayer::WallCut.name(), "A-WALL-CUT");
        assert_eq!(DrawingLayer::WallElev.name(), "A-WALL-ELEV");
        assert_eq!(DrawingLayer::WallHidn.name(), "A-WALL-HIDN");
        assert_eq!(DrawingLayer::TitleBlk.name(), "A-TITLEBLK");
        assert_eq!(DrawingLayer::WallHidn.style().linetype, LineType::Dashed);
        assert_eq!(DrawingLayer::Grid.style().linetype, LineType::Center);
    }

    #[test]
    fn classifies_visible_hidden_and_cut_segments_with_overrides() -> Result<(), DrawError> {
        let mut model = BrepModel::new();
        let solid = model
            .make_box([0.0, 0.0, 0.0], [2.0, 2.0, 2.0])
            .map_err(cadr::hlr::HlrError::from)?;
        let view = ViewProjection::isometric([1.0, 1.0, 1.0], 20.0)?;
        let section =
            cadr::hlr::SectionVolume::half_space(cadr::hlr::SectionPlane::horizontal(1.0)?);
        let drawing = compute_hlr(
            &model,
            &[solid],
            &view,
            Some(&section),
            &HlrConfig::default(),
        )?;

        let empty_map = BTreeMap::new();
        let mut seen_layers = BTreeSet::new();
        for seg in &drawing.segments {
            seen_layers.insert(classify_segment_layer(seg, &empty_map));
        }
        assert!(seen_layers.contains(&DrawingLayer::WallCut));
        assert!(seen_layers.contains(&DrawingLayer::WallElev));
        assert!(seen_layers.contains(&DrawingLayer::WallHidn));

        let mut override_map = BTreeMap::new();
        override_map.insert(solid.index(), DrawingLayer::DoorWind);
        let cut_seg = drawing
            .segments
            .iter()
            .find(|s| {
                s.visibility == SegmentVisibility::Cut
                    && matches!(s.origin, EdgeOrigin::SectionCut(_))
            })
            .ok_or_else(|| DrawError::InvalidSheet("missing cut segment".to_owned()))?;
        assert_eq!(
            classify_segment_layer(cut_seg, &override_map),
            DrawingLayer::DoorWind
        );
        Ok(())
    }
}
