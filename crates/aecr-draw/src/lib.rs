//! Live 2D sheet engine, symbolic slicing, analytic HLR, and SVG/PDF/DXF export.

pub mod dimension;
pub mod error;
pub mod export_dxf;
pub mod export_pdf;
pub mod export_svg;
pub mod hatch;
pub mod layers;
pub mod paper;
pub mod sheet;

pub use dimension::{DimensionChain, DimensionTick, project_dimension_chain, project_grid_axes};
pub use error::DrawError;
pub use export_dxf::{DxfVersion, to_dxf};
pub use export_pdf::to_pdf;
pub use export_svg::to_svg;
pub use hatch::{HatchPattern, hatch_cut_loops};
pub use layers::{DrawingLayer, LayerStyle, LineType, classify_segment_layer};
pub use paper::{
    DrawingScale, PaperOrientation, PaperSize, SheetPrimitive, TextAlign, TitleBlockSpec,
    generate_scale_bar, generate_title_block,
};
pub use sheet::{DrawingSheet, EvaluatedSheet, SheetDimension, SheetFormat, SheetViewport};
