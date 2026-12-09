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
pub mod opening_schedule;
pub mod paper;
#[cfg(feature = "pdf-unicode")]
pub mod pdf_unicode;
pub mod publisher;
pub mod schedule;
pub mod scope_box;
pub mod sewerage_sheets;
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
    AutoDimConfig, DimensionChain, DimensionSnapTarget, DimensionTick, GridOptions, OpeningDimMode,
    TemporaryDimension, WallDimReference, WallLayerSide, WitnessHandle,
    apply_temporary_dimension_value, auto_dimension_building_chains, auto_dimension_chains,
    build_auto_dimension_chains, build_section_elevation_chains,
    build_temporary_dimensions_for_node, cycle_witness_handle, project_dimension_chain,
    project_grid_axes, project_grid_axes_with_options, promote_to_permanent,
    resolve_chain_overlaps, resolve_dimension_chain, resolve_snap_target,
};
pub use error::DrawError;
pub use export_dxf::{DxfVersion, to_dxf};
pub use export_pdf::{
    PdfOutlineNode, encode_pdf_text_string, to_pdf, to_pdf_multipage, write_outlines_objects,
};
pub use export_pdf_a::{
    PdfA2bArtifact, PdfA2bBinderOptions, PdfA2bOptions, compute_pdf_byterange_sha256,
    embed_signature_contents, to_pdf_a2b, to_pdf_a2b_multipage,
};
pub use export_svg::{primitives_to_svg_fragment, to_svg};
pub use hatch::{HatchPattern, hatch_cut_loops};
pub use keynote::{
    Keynote, KeynoteDatabase, KeynoteEntry, KeynoteLegend, KeynoteTag,
    compile_sheet_keynote_legend, emit_keynote,
};
pub use layers::{DrawingLayer, LayerStyle, LineType, classify_segment_layer};
pub use opening_schedule::{
    CompiledOpeningSchedule, OpeningScheduleCategory, OpeningScheduleSheetLayout,
    OpeningScheduleSpec, OpeningTypeThumbnail, build_opening_schedule_sheet,
    compile_opening_schedule,
};
pub use paper::{
    DrawingScale, PaperOrientation, PaperSize, RevisionCloudMetadata, SheetPrimitive, TextAlign,
    TitleBlockSpec, generate_scale_bar, generate_title_block,
};
#[cfg(feature = "pdf-unicode")]
pub use pdf_unicode::{SubsetFontPlan, TYPE0_OBJECT_COUNT};
pub use publisher::{
    BatchPublishItem, BatchPublishReport, BinderPublishOptions, PublishedArtifact, RevisionCloud,
    RevisionEntry, SheetIssueRecord, TransmittalMatrix, TransmittalRow, publish_pdf_binder,
    publish_sheet_set, publish_sheet_set_with_model,
};
pub use schedule::{
    ConditionalCellStyle, ConditionalFormatOp, ConditionalFormatRule, GroupedScheduleSpec,
    GroupedScheduleTable, ScheduleColumn, ScheduleGroupSection, ScheduleRow, ScheduleSpec,
    ScheduleTable, ScheduleValue, apply_schedule_cell_edit, compile_grouped_schedule,
    compile_schedule, evaluate_conditional_rule, evaluate_formula,
};
pub use scope_box::{
    CropAnnotationMode, ScopeBox, ViewportClipRegion, clip_polygon_to_convex_polygon,
    clip_primitives_to_polygon, clip_segment_to_convex_polygon, convex_hull_ccw,
    point_in_convex_polygon, scope_box_boundary_primitives,
};
pub use sewerage_sheets::{
    SewerBackdropDrop, SewerLongSectionInput, SewerLongSectionSheetSpec, SewerManholeNode,
    SewerManholeScheduleInput, SewerPipeSpan, build_sewer_long_section_sheet,
    build_sewer_schedule_sheet,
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
