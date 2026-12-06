//! Lossless IFC4 / IFC4.3 ADD2 STEP Part 21 export and import bridge over `aecr-pig` and `ifcr`.

pub mod config;
pub mod error;
pub mod export;
mod export_arch;
mod export_civil;
mod export_domain;
mod export_rebar;
mod geom_read;
pub mod import;
mod import_pig;
mod pset;
mod step_read;
mod third_party;
mod third_party_civil;
mod third_party_domain;

pub use config::{IfcExportConfig, IfcImportConfig, IfcImportReport};
pub use error::AecrIfcError;
pub use export::{export_pig_to_ifc, write_pig_to_ifc};
pub use export_rebar::{
    append_rebar_cage_to_ifc, export_rebar_cage_ifc43, export_rebar_cage_ifc43_with_config,
};
pub use import::{import_ifc_bytes, import_ifc_into_bus};
