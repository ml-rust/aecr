//! Live 2D sheet engine, symbolic slicing, analytic HLR, and SVG/PDF/PDF-A/DXF export.

pub mod dimension;
pub mod dossier;
pub mod error;
pub mod export_dxf;
pub mod export_pdf;
pub mod export_pdf_a;
pub mod export_svg;
pub mod hatch;
pub mod layers;
pub mod paper;
pub mod sheet;
pub mod symbolic;

pub use dimension::{
    DimensionChain, DimensionTick, GridOptions, auto_dimension_chains, build_auto_dimension_chains,
    project_dimension_chain, project_grid_axes, project_grid_axes_with_options,
};
pub use error::DrawError;
pub use export_dxf::{DxfVersion, to_dxf};
pub use export_pdf::to_pdf;
pub use export_pdf_a::{
    PdfA2bArtifact, PdfA2bOptions, compute_pdf_byterange_sha256, embed_signature_contents,
    to_pdf_a2b,
};
pub use export_svg::to_svg;
pub use hatch::{HatchPattern, hatch_cut_loops};
pub use layers::{DrawingLayer, LayerStyle, LineType, classify_segment_layer};
pub use paper::{
    DrawingScale, PaperOrientation, PaperSize, SheetPrimitive, TextAlign, TitleBlockSpec,
    generate_scale_bar, generate_title_block,
};
pub use sheet::{DrawingSheet, EvaluatedSheet, SheetDimension, SheetFormat, SheetViewport};
pub use symbolic::{emit_symbolic_walls, extract_walls_from_pig};
