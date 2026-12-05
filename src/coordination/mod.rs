//! Multi-discipline linked models, 3D hard/clearance clash detection, and pure-Rust BCF 3.0 I/O.

pub mod bcf;
pub mod clash;
pub mod error;
pub mod links;

pub use bcf::{BcfComment, BcfTopic, export_clashes_to_bcf3_zip, import_bcf3_zip};
pub use clash::{
    ClashKind, ClashReconcileReport, ClashRecord, ClashRule, ClashSession, ClashStatus,
};
pub use error::CoordinationError;
pub use links::{
    AmbiguousMatch, DisciplineTag, GeometricRemap, LinkedElement, LinkedModel, ReloadMatchConfig,
    ReloadReport, reload_link_with_matching,
};
