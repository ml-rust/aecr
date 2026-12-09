//! Live 5D quantity takeoff and Bill of Quantities (BOQ) compiler.

pub mod boq;
pub mod building;
pub mod civil;
pub mod element;
pub mod error;
pub mod export;
pub mod export_cobie;
pub mod export_xlsx;
pub mod material_carbon;
pub mod pdf_qto;
pub mod rates;
pub mod rebar;
pub mod rebar_cage;
pub mod units;

pub use boq::{
    BoqChangeKind, BoqCompiler, BoqDiff, BoqDiffItem, BoqDocument, BoqLineItem, ElementalSummary,
    diff_boq,
};
pub use building::{DeductionRecord, MeasuredQuantity, WorkSection, measure_building};
pub use civil::{CivilClass, CivilMeasuredQuantity, TrenchDepthBand, measure_civil};
pub use element::{
    EarthworkTakeoff, ElementInput, ElementKind, FittingTakeoff, LinearTakeoff, OpeningCutout,
    PipeTrenchTakeoff, RebarTakeoff, RoadCorridorTakeoff, SlabTakeoff, WallTakeoff,
    from_pig_box_node,
};
pub use error::CostError;
pub use export::{to_csv, to_json};
pub use export_cobie::{
    COBIE_SHEET_NAMES, CobieAttribute, CobieComponent, CobieContact, CobieFloor, CobieMetadata,
    CobieSpace, CobieSystem, CobieType, CobieWorkbook, CobieZone, export_pig_to_cobie_xlsx,
    extract_cobie_from_pig, to_cobie_xlsx_bytes,
};
pub use export_xlsx::to_xlsx_bytes;
pub use material_carbon::{MaterialTakeoffSummary, compute_material_takeoff};
pub use pdf_qto::{
    PdfScaleCalibration, PdfTakeoffSheet, TakeoffItemKind, TakeoffMeasurement,
    TakeoffReconciliationRow, TakeoffReconciliationStatus, polyline_length_mm, shoelace_area_mm2,
};
pub use rates::{RateBook, RateItem, RegionCode};
pub use rebar::{
    BarBendingSchedule, BbsLine, Bs8666ShapeCode, MAX_BAR_DIAMETER_MM, MIN_BAR_DIAMETER_MM,
    RebarEntry, RebarGrade, bbs_to_csv, bbs_to_quantity_items, compile_bbs, cutting_length_mm,
    generate_beam_cage, generate_column_cage, min_mandrel_radius_mm, nominal_mass_kg_per_m,
};
pub use rebar_cage::{
    DEFAULT_LAP_DIAMETER_MULTIPLIER, H10, H12, H16, H20, H25, REBAR_MASS_FACTOR_KG_PER_M_MM2,
    RebarCage3D, RebarMemberKind, RebarPolyline3D, RebarSpec, STANDARD_BS8666_STOCK_LENGTH_M,
    centerline_bend_radius_mm, mandrel_diameter_mm, polyline_length_m, rebar_mass_kg,
};
pub use units::{
    CurrencyCode, DEFAULT_OPENING_DEDUCTION_THRESHOLD_M2, MeasureUnit, MeasurementConfig,
    MeasurementStandard, compute_amount_minor, format_minor_units, kg_to_tonne, mm_to_m, mm2_to_m2,
    mm3_to_m3, rebar_nominal_mass_kg_per_m, round_qty,
};
