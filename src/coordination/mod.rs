//! Multi-discipline linked models, 3D hard/clearance clash detection, and pure-Rust BCF 3.0 I/O.

pub mod bcf;
pub mod clash;
pub mod error;
pub mod links;
pub(crate) mod narrow_phase;

pub use bcf::{BcfComment, BcfTopic, export_clashes_to_bcf3_zip, import_bcf3_zip};
pub use clash::{
    ClashCluster, ClashKind, ClashReconcileReport, ClashRecord, ClashRule, ClashSession,
    ClashStatus, cluster_clashes_by_proximity,
};
pub use error::CoordinationError;
pub use links::{
    AmbiguousMatch, Cylinder, DisciplineTag, GeometricRemap, LinkedElement, LinkedModel,
    NarrowGeometry, OrientedBox, ReloadMatchConfig, ReloadReport, reload_link_with_matching,
};
