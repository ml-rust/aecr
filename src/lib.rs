//! Unified pure-Rust open-source AEC/BIM platform facade.

pub mod analytical;
pub mod coordination;
pub mod ifc;
pub mod revit_bridge;

pub use aecr_ai as ai;
pub use aecr_arch as arch;
pub use aecr_civil as civil;
pub use aecr_codes as codes;
pub use aecr_cost as cost;
pub use aecr_draw as draw;
pub use aecr_pig as pig;
pub use aecr_sync as sync;
pub use aecr_view as view;
pub use ifc::{
    AecrIfcError, IfcExportConfig, IfcImportConfig, IfcImportReport, export_pig_to_ifc,
    import_ifc_bytes, import_ifc_into_bus, write_pig_to_ifc,
};
pub use revit_bridge::{
    AecrError, ElementDto, GridDto, LevelDto, ProjectInfo, REVIT_BRIDGE_SCHEMA_VERSION,
    RevitExchangePacket, RevitImportReport, SharedCoordinatesDto, UnmappedIntentWarning,
    export_revit_packet, import_revit_packet, revit_unique_id_to_guid,
};
