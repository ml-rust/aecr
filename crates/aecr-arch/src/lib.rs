//! Parametric architectural primitives: walls, openings, slabs, stairs, and roofs on
//! `cadr::brep`, `aecr-pig`, `aecr-codes`, and `aecr-cost`.

pub mod error;
pub mod geom;
pub mod opening;
pub mod roof;
pub mod slab;
pub mod stair;
pub mod wall;

pub use error::ArchError;
pub use geom::{make_planar_polyhedron, make_prism_at, subtract_cutters};
pub use opening::{DoorSwing, OpeningKind, OpeningSpec};
pub use roof::{RoofEdge, RoofProfile, RoofSpec};
pub use slab::{BuiltSlab, SlabSpec, SlabVoid};
pub use stair::{StairFlight, StairLanding, StairSpec};
pub use wall::{BuiltWall, LayerFunction, WallAssembly, WallLayer, WallSpec};
