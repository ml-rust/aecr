//! 12-bin SAH BVH, two-level instanced TLAS/BLAS picking, frustum culling, and `SectionBox` filtering.
//!
//! Per-mesh triangle levels are [`cadr::TriangleBvh`]s; the instance level stays in this module.

mod aabb_bvh;
mod hit;
mod instance;
mod scene_bvh;
mod two_level;

pub use aabb_bvh::aabb_distance_sq;
pub use hit::{ClosestSurfaceHit, PickHit, closest_point_on_triangle};
pub use instance::{Blas, LocalTriangle, MeshProto, MeshProtoId, Tlas, TlasInstance};
pub use scene_bvh::{SceneBvh, SceneTriangle};
pub use two_level::TwoLevelBvh;

#[cfg(test)]
mod tests;
