//! Bidirectional analytical solver exchange bridges (`SAF`, `EPANET 2.2`, `EPA SWMM 5.x`).

pub mod epanet;
pub mod error;
pub mod saf;
pub mod swmm;

pub use epanet::{export_pig_to_epanet_inp, import_epanet_inp_to_pig};
pub use error::AnalyticalError;
pub use saf::{
    SafCrossSection, SafCsvTables, SafDofCondition, SafLineLoad, SafLoadCase, SafMaterial,
    SafMember1D, SafMember1DType, SafModel, SafPoint, SafPointSupport, SafProject, SafSectionShape,
    export_pig_to_saf, export_saf_csv_tables, export_saf_json, import_saf_json, import_saf_to_pig,
};
pub use swmm::{
    SwmmConduit, SwmmJunction, SwmmModel, SwmmOutfall, SwmmOutfallType, SwmmStorage,
    SwmmSubcatchment, SwmmXSectionShape, export_swmm_inp, import_swmm_inp,
};
