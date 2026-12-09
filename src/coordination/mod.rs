//! Multi-discipline linked models, 3D hard/clearance clash detection, and pure-Rust BCF 3.0 I/O.

pub mod bcf;
#[cfg(feature = "bcf-rest")]
pub mod bcf_rest;
pub mod clash;
pub mod error;
pub mod federation;
pub mod links;
pub(crate) mod narrow_phase;

pub use bcf::{
    BcfComment, BcfTopic, BcfViewpoint, PNG_MAGIC, export_clashes_to_bcf3_zip,
    export_clashes_to_bcf3_zip_with_snapshots, export_topics_to_bcf3_zip, import_bcf3_zip,
    validate_png_bytes,
};
#[cfg(feature = "bcf-rest")]
pub use bcf_rest::{BcfRestClient, BcfRestConfig, RedactedToken};
pub use clash::{
    ClashCluster, ClashKind, ClashReconcileReport, ClashRecord, ClashRule, ClashSession,
    ClashStatus, cluster_clashes_by_proximity,
};
pub use error::CoordinationError;
pub use federation::{
    AECR_CACHE_MAGIC, AECR_CACHE_VERSION, FederationCacheResult, FederationFormat,
    FederationLoadConfig, decode_federation_cache, encode_federation_cache, load_dxf_bytes,
    load_federation_bytes, load_glb_bytes, load_gltf_bytes, load_obj_bytes,
    load_or_build_federation_cache, load_stl_bytes,
};
pub use links::{
    AmbiguousMatch, Cylinder, DisciplineTag, GeometricRemap, LinkedElement, LinkedModel,
    NarrowGeometry, OrientedBox, ReloadMatchConfig, ReloadReport, reload_link_with_matching,
};
