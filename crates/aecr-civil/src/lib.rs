//! Civil engineering authoring: TIN/DEM terrain, 3D alignments, corridors, site grading,
//! gravity pipe networks, earthworks, and detention stormwater.

pub mod alignment;
pub mod corridor;
pub mod crs;
pub mod csf;
pub mod deviation;
pub mod dxf_contour;
pub mod e57;
pub mod earthworks;
pub mod error;
pub mod grading;
pub mod icp;
pub mod landxml;
pub mod las;
pub mod laz;
pub mod octree;
pub mod pipe_network;
pub mod ransac;
pub mod sewerage;
pub mod shortcut;
pub mod stormwater;
pub mod summary;
pub mod surface_dag;
pub mod tin;
mod xml;

pub use alignment::{
    Alignment3D, AlignmentSample, HorizontalAlignment, HorizontalElement, TurnSign,
    VerticalElement, VerticalProfile,
};
pub use corridor::{
    Assembly, CorridorEngine, CorridorResult, CorridorSection, CorridorSpec, Subassembly,
    SuperelevationSchedule, SuperelevationStation,
};
pub use crs::{
    CrsAlignment, CrsDefinition, GEOKEY_GEOGRAPHIC_TYPE, GEOKEY_PROJECTED_CS_TYPE,
    GEOTIFF_KEY_DIRECTORY_RECORD_ID, HelmertTransform, UTM_FALSE_EASTING_M, UTM_SCALE_FACTOR,
    UTM_SOUTH_FALSE_NORTHING_M, WGS84_A_M, WGS84_F, WGS84_INV_F, extract_epsg_from_las_vlrs,
};
pub use csf::{
    CSF_OFF_GROUND_CLASS, CsfConfig, CsfResult, build_ground_tin_from_csf, classify_ground_csf,
};
pub use deviation::{
    DeviationBand, DeviationConfig, DeviationReport, DeviationSample, DeviationSummary,
    DeviationTolerance, ElementProgressBox, ElementProgressReport, ModelTriangle, ProgressStatus,
    compare_scans_for_4d_progress, compute_cloud_to_model_deviation,
};
pub use dxf_contour::{
    DxfContourImportConfig, DxfContourReport, import_dxf_contours_to_tin, parse_dxf_contours,
};
pub use e57::{
    E57_DEFAULT_PAGE_SIZE, E57_FILE_SIGNATURE, E57_HEADER_SIZE, E57Data3DMetadata, E57FieldKind,
    E57Header, E57Metadata, E57PointField, E57StreamReader, compute_e57_crc32c,
    parse_e57_xml_metadata, read_e57_header, strip_e57_crc_pages, strip_e57_crc_pages_verified,
    verify_e57_page_crc,
};
pub use earthworks::{EarthworkSummary, compute_cut_fill_tin, earthwork_to_cost_inputs};
pub use error::CivilError;
pub use grading::{
    FeatureLine3D, GradingEngine, GradingResult, GradingSide, GradingSpec, GradingTarget,
};
pub use icp::{
    IcpConfig, IcpReport, RigidTransform3D, register_icp_point_to_plane,
    register_icp_point_to_plane_xyz,
};
pub use landxml::{
    DisconnectedSegmentDiagnostic, LandXmlAlignment, LandXmlDocument, LandXmlSurface,
    LengthMismatchDiagnostic, inspect_alignment_continuity, parse_landxml,
};
pub use las::{
    LAS_GROUND_CLASS, LasFilter, LasHeader, LasPointCloud, LasStreamReader, LasVlr,
    parse_las_header, parse_las_points,
};
pub use laz::LazStreamReader;
pub use octree::{
    DiskTileSource, MemoryTileSource, OCTREE_TILE_BIN_MAGIC, OCTREE_TILE_BIN_VERSION,
    OctreeBuildConfig, OctreeLodEntry, OctreeLodIndex, OctreeTile, OctreeTileCache,
    OctreeTileSource, OutOfCoreOctreeBuilder, PointSample, TileCacheStats, TileGpuPayload,
    morton_encode_3d, read_tile_bin, write_tile_bin,
};
pub use pipe_network::{
    GravityPipe, Manhole, PipeCheckRule, PipeHydraulicResult, PipeNetwork, PipeNetworkReport,
    PipeViolation, PipeViolationKind,
};
pub use ransac::{
    ExtractedCylinder, ExtractedPlane, RansacConfig, ScanToBimExtraction,
    extract_primitives_from_tiles,
};
pub use sewerage::{
    ManholeInflow, ManholeScheduleRow, PeakFlowFormula, PumpingStationReport, PumpingStationSpec,
    PumpingStationViolation, SewerDesignCode, SewerFlowConfig, SewerNetwork, SewerNetworkReport,
    SewerPipe, SewerPipeMaterial, SewerPipeScheduleRow, SewerViolation, SewerViolationKind,
    analyze_pumping_station,
};
pub use shortcut::{
    DATA_SHORTCUT_SCHEMA_VERSION, DataShortcutEntry, DataShortcutKind, DataShortcutManifest,
    compute_payload_hash_hex,
};
pub use stormwater::{
    CatchmentSpec, GreenAmptSoilSpec, HydraulicsCheckReport, IdfCurve, OsdEvaluationResult,
    OsdPondSpec, evaluate_detention_pond, run_hydraulics_drainage_check,
};
pub use summary::{CivilSewerageSummary, CivilSiteSummary, SewerCodePreset};
pub use surface_dag::{SurfaceDefinition, SurfaceEditOp};
pub use tin::{CivilDomain, DemGrid, GradingPad, PadBalanceResult, TinSpatialIndex, TinSurface};
