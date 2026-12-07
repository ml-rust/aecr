//! Live 2D sheet engine, symbolic slicing, analytic HLR, and SVG/PDF/PDF-A/DXF export.

#![forbid(unsafe_code)]

pub mod annotation;
pub mod civil_sheets;
pub mod dimension;
pub mod dossier;
pub mod error;
pub mod export_dxf;
pub mod export_pdf;
pub mod export_pdf_a;
pub mod export_svg;
pub mod hatch;
pub mod keynote;
pub mod layers;
pub mod paper;
pub mod publisher;
pub mod schedule;
pub mod sheet;
pub mod signing;
pub mod symbolic;
pub mod view_registry;

pub use annotation::{
    ArrowheadStyle, SmartTag, TagFrame, emit_smart_tag, emit_smart_tag_from_pig,
    format_smart_tag_label,
};
pub use civil_sheets::{
    CrossSectionInput, CrossSectionSheetSpec, PlanProfileInput, PlanProfileSheetSpec,
    ProfileSample, SectionStationData, build_cross_section_sheet, build_plan_profile_sheet,
    format_station,
};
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
pub use keynote::{
    Keynote, KeynoteDatabase, KeynoteEntry, KeynoteLegend, KeynoteTag,
    compile_sheet_keynote_legend, emit_keynote,
};
pub use layers::{DrawingLayer, LayerStyle, LineType, classify_segment_layer};
pub use paper::{
    DrawingScale, PaperOrientation, PaperSize, RevisionCloudMetadata, SheetPrimitive, TextAlign,
    TitleBlockSpec, generate_scale_bar, generate_title_block,
};
pub use publisher::{
    BatchPublishItem, BatchPublishReport, PublishedArtifact, RevisionCloud, RevisionEntry,
    SheetIssueRecord, TransmittalMatrix, TransmittalRow, publish_sheet_set,
    publish_sheet_set_with_model,
};
pub use schedule::{
    ScheduleColumn, ScheduleRow, ScheduleSpec, ScheduleTable, ScheduleValue,
    apply_schedule_cell_edit, compile_schedule, evaluate_formula,
};
pub use sheet::{DrawingSheet, EvaluatedSheet, SheetDimension, SheetFormat, SheetViewport};
pub use signing::{
    ExternalSigner, HmacSha256TestSigner, SignatureVerification, sign_pdf_a2b_detached,
    verify_pdf_a2b_signature,
};
pub use symbolic::{emit_symbolic_walls, extract_walls_from_pig};
pub use view_registry::{
    AreaPlanReport, AreaZone, AreaZoneKind, ElementGraphicsOverride, UnderlaySpec, ViewDiscipline,
    ViewFilterRule, ViewKind, ViewRange, ViewRangeBand, ViewRegistry, ViewSpec, ViewTemplate,
    compile_area_plan,
};
