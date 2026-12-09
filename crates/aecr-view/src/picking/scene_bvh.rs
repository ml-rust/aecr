//! Single-level world-space triangle picking over a flattened [`SceneMesh`].

use aecr_pig::NodeId;
use cadr::TriangleBvh;
use cadr::hlr::Aabb3;
use numr::dtype::DType;
use numr::runtime::Runtime;

use super::aabb_bvh::to_aabb3;
use super::hit::{ClosestSurfaceHit, PICK_RAY_OPTIONS, PickHit, norm_sq3};
use crate::camera::{OrbitCamera, Ray3};
use crate::error::ViewError;
use crate::math::is_finite3;
use crate::scene::{SceneMesh, VisibilityMode};
use crate::section::SectionBox;

/// World-space `f64` triangle primitive stored inside [`SceneBvh`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneTriangle {
    /// First vertex in world meters.
    pub v0: [f64; 3],
    /// Second vertex in world meters.
    pub v1: [f64; 3],
    /// Third vertex in world meters.
    pub v2: [f64; 3],
    /// Owning PIG node or IFC element identifier.
    pub node_id: NodeId,
    /// Global triangle index in the source scene mesh.
    pub triangle_index: u32,
    /// Triangle centroid `(v0 + v1 + v2) / 3.0`.
    pub centroid: [f64; 3],
    /// Tight world-space bounding box of this triangle.
    pub aabb: Aabb3,
}

impl SceneTriangle {
    /// Constructs a [`SceneTriangle`] and precomputes its centroid and bounding box.
    #[inline]
    pub fn new(
        v0: [f64; 3],
        v1: [f64; 3],
        v2: [f64; 3],
        node_id: NodeId,
        triangle_index: u32,
    ) -> Self {
        let centroid = [
            (v0[0] + v1[0] + v2[0]) / 3.0,
            (v0[1] + v1[1] + v2[1]) / 3.0,
            (v0[2] + v1[2] + v2[2]) / 3.0,
        ];
        let aabb = Aabb3::from_points(&[v0, v1, v2]);
        Self {
            v0,
            v1,
            v2,
            node_id,
            triangle_index,
            centroid,
            aabb,
        }
    }
}

/// Zero-`unsafe` 12-bin SAH [`TriangleBvh`] over world-space `f64` scene triangles.
#[derive(Debug, Clone)]
pub struct SceneBvh {
    bvh: TriangleBvh,
    /// Scene triangles in input order; `bvh` triangle indices index this vector.
    triangles: Vec<SceneTriangle>,
}

impl SceneBvh {
    /// Builds a 12-bin SAH [`SceneBvh`] over `triangles`.
    pub fn build(triangles: Vec<SceneTriangle>) -> Self {
        let corners: Vec<[[f64; 3]; 3]> = triangles
            .iter()
            .map(|tri| [tri.v0, tri.v1, tri.v2])
            .collect();
        Self {
            bvh: TriangleBvh::build(&corners),
            triangles,
        }
    }

    /// Reconstructs world-space `f64` triangles from a [`SceneMesh`] and builds a [`SceneBvh`].
    ///
    /// Note: on `wasm32`, tensor readback is unavailable synchronously; prefer
    /// `SceneBuilder::build_with_bvh` when constructing on WebAssembly.
    pub fn from_scene_mesh<R: Runtime<DType = DType>>(
        mesh: &SceneMesh<R>,
    ) -> Result<Self, ViewError> {
        if mesh.is_empty() {
            return Ok(Self::build(Vec::new()));
        }

        let pos: Vec<f32> = mesh.positions.try_to_vec()?;
        let idx: Vec<i32> = mesh.indices.try_to_vec()?;
        let v_inst: Vec<i32> = mesh.vertex_instance.try_to_vec()?;
        let transforms: Vec<f32> = mesh.instance_transforms.try_to_vec()?;

        let n = mesh.vertex_count();
        let m = mesh.triangle_count();
        let k = mesh.instance_count();
        if pos.len() != n * 3
            || v_inst.len() != n
            || idx.len() != m * 3
            || transforms.len() != k * 16
            || mesh.instance_nodes.len() != k
        {
            return Err(ViewError::InvalidScene(
                "SceneMesh tensor sizes do not align for BVH extraction".to_owned(),
            ));
        }

        let mut world_pos = Vec::with_capacity(n);
        for (v, &inst_raw) in v_inst.iter().enumerate().take(n) {
            let inst = usize::try_from(inst_raw).map_err(|_| {
                ViewError::InvalidScene(format!("negative vertex_instance {inst_raw}"))
            })?;
            if inst >= k {
                return Err(ViewError::InvalidScene(format!(
                    "vertex_instance {inst} out of bounds for {k} instances"
                )));
            }
            let m_off = inst * 16;
            let p_off = v * 3;
            let lx = f64::from(pos[p_off]);
            let ly = f64::from(pos[p_off + 1]);
            let lz = f64::from(pos[p_off + 2]);

            let wx = f64::from(transforms[m_off]) * lx
                + f64::from(transforms[m_off + 4]) * ly
                + f64::from(transforms[m_off + 8]) * lz
                + f64::from(transforms[m_off + 12])
                + mesh.origin_shift_m[0];
            let wy = f64::from(transforms[m_off + 1]) * lx
                + f64::from(transforms[m_off + 5]) * ly
                + f64::from(transforms[m_off + 9]) * lz
                + f64::from(transforms[m_off + 13])
                + mesh.origin_shift_m[1];
            let wz = f64::from(transforms[m_off + 2]) * lx
                + f64::from(transforms[m_off + 6]) * ly
                + f64::from(transforms[m_off + 10]) * lz
                + f64::from(transforms[m_off + 14])
                + mesh.origin_shift_m[2];
            world_pos.push([wx, wy, wz]);
        }

        let mut triangles = Vec::with_capacity(m);
        for (tri_i, chunk) in idx.as_chunks::<3>().0.iter().enumerate() {
            let i0 = usize::try_from(chunk[0]).map_err(|_| {
                ViewError::InvalidScene(format!("negative triangle index {}", chunk[0]))
            })?;
            let i1 = usize::try_from(chunk[1]).map_err(|_| {
                ViewError::InvalidScene(format!("negative triangle index {}", chunk[1]))
            })?;
            let i2 = usize::try_from(chunk[2]).map_err(|_| {
                ViewError::InvalidScene(format!("negative triangle index {}", chunk[2]))
            })?;
            if i0 >= n || i1 >= n || i2 >= n {
                return Err(ViewError::InvalidScene(format!(
                    "triangle {tri_i} index out of bounds for {n} vertices"
                )));
            }
            let inst = usize::try_from(v_inst[i0]).map_err(|_| {
                ViewError::InvalidScene(format!("negative vertex_instance {}", v_inst[i0]))
            })?;
            let node_id = mesh.instance_nodes[inst];
            let tri_u32 = u32::try_from(tri_i).map_err(|_| {
                ViewError::InvalidScene("triangle index exceeds u32 capacity".to_owned())
            })?;
            triangles.push(SceneTriangle::new(
                world_pos[i0],
                world_pos[i1],
                world_pos[i2],
                node_id,
                tri_u32,
            ));
        }

        Ok(Self::build(triangles))
    }

    /// Returns the number of indexed world-space triangles.
    #[inline]
    pub fn triangle_count(&self) -> usize {
        self.triangles.len()
    }

    /// Returns the root world-space bounding box, or `None` if the BVH is empty.
    #[inline]
    pub fn root_bounds(&self) -> Option<Aabb3> {
        self.bvh.root_aabb().map(to_aabb3)
    }

    /// Picks the closest triangle along `ray` (`t >= 0`), filtering out clipped regions via `section`.
    pub fn pick(&self, ray: &Ray3, section: Option<&SectionBox>) -> Option<PickHit> {
        self.pick_in_range_filtered(ray, 0.0, f64::INFINITY, section, None)
    }

    /// Picks the closest visible triangle along `ray` (`t >= 0`), filtered by `section` and `visibility`.
    pub fn pick_filtered(
        &self,
        ray: &Ray3,
        section: Option<&SectionBox>,
        visibility: Option<&VisibilityMode>,
    ) -> Option<PickHit> {
        self.pick_in_range_filtered(ray, 0.0, f64::INFINITY, section, visibility)
    }

    /// Picks the closest triangle along `ray` within `[t_min, t_max]` and optional `section`.
    pub fn pick_in_range(
        &self,
        ray: &Ray3,
        t_min: f64,
        t_max: f64,
        section: Option<&SectionBox>,
    ) -> Option<PickHit> {
        self.pick_in_range_filtered(ray, t_min, t_max, section, None)
    }

    /// Picks the closest visible triangle along `ray` within `[t_min, t_max]`, filtered by `section`
    /// and `visibility`.
    pub fn pick_in_range_filtered(
        &self,
        ray: &Ray3,
        t_min: f64,
        t_max: f64,
        section: Option<&SectionBox>,
        visibility: Option<&VisibilityMode>,
    ) -> Option<PickHit> {
        if self.bvh.is_empty()
            || !is_finite3(ray.origin)
            || !is_finite3(ray.direction)
            || t_min > t_max
            || norm_sq3(ray.direction) == 0.0
        {
            return None;
        }
        if let Some(VisibilityMode::AllowList(allowed)) = visibility
            && allowed.is_empty()
        {
            return None;
        }

        let (eff_min, eff_max) = match section {
            Some(sbox) => {
                let (lo, hi) = sbox.clip_ray(ray, t_min, t_max)?;
                ((lo - 1e-11).max(t_min), (hi + 1e-11).min(t_max))
            }
            None => (t_min, t_max),
        };
        if eff_min > eff_max {
            return None;
        }

        let hit = self.bvh.ray_intersect_filtered(
            ray.origin,
            ray.direction,
            eff_min,
            eff_max,
            PICK_RAY_OPTIONS,
            |idx| self.triangle_visible(idx, visibility),
        )?;
        let tri = self.triangles.get(hit.triangle_index)?;
        Some(PickHit {
            node_id: tri.node_id,
            hit_point: ray.point_at(hit.t),
            distance: hit.t,
            triangle_index: tri.triangle_index,
        })
    }

    /// Casts a picking ray from viewport pixel `(screen_x, screen_y)` and returns the closest hit.
    pub fn pick_from_screen(
        &self,
        camera: &OrbitCamera,
        screen_x: f64,
        screen_y: f64,
        viewport_w: f64,
        viewport_h: f64,
        section: Option<&SectionBox>,
    ) -> Result<Option<PickHit>, ViewError> {
        self.pick_from_screen_filtered(
            camera, screen_x, screen_y, viewport_w, viewport_h, section, None,
        )
    }

    /// Casts a picking ray from viewport pixel `(screen_x, screen_y)` and returns the closest
    /// visible hit matching `section` and `visibility`.
    #[allow(clippy::too_many_arguments)]
    pub fn pick_from_screen_filtered(
        &self,
        camera: &OrbitCamera,
        screen_x: f64,
        screen_y: f64,
        viewport_w: f64,
        viewport_h: f64,
        section: Option<&SectionBox>,
        visibility: Option<&VisibilityMode>,
    ) -> Result<Option<PickHit>, ViewError> {
        let ray = camera.screen_to_world_ray(screen_x, screen_y, viewport_w, viewport_h)?;
        Ok(self.pick_filtered(&ray, section, visibility))
    }

    /// Finds the closest visible surface point within `max_dist` meters of `point` using
    /// branch-and-bound BVH traversal (nearer child first, pruning subtrees beyond best).
    pub fn closest_point(
        &self,
        point: [f64; 3],
        max_dist: f64,
        visibility: Option<&VisibilityMode>,
    ) -> Option<ClosestSurfaceHit> {
        if self.bvh.is_empty() || !is_finite3(point) || max_dist.is_nan() || max_dist < 0.0 {
            return None;
        }
        if let Some(VisibilityMode::AllowList(allowed)) = visibility
            && allowed.is_empty()
        {
            return None;
        }

        let max_dist_sq = if max_dist.is_infinite() {
            f64::INFINITY
        } else {
            max_dist * max_dist
        };
        let found = self
            .bvh
            .point_distance_sq_filtered(point, max_dist_sq, |idx| {
                self.triangle_visible(idx, visibility)
            })?;
        let tri = self.triangles.get(found.triangle_index)?;
        Some(ClosestSurfaceHit::from_triangle(
            point,
            found.point,
            found.distance_sq,
            [tri.v0, tri.v1, tri.v2],
            tri.node_id,
            tri.triangle_index,
        ))
    }

    /// Returns `true` when triangle `idx` exists and its node passes `visibility`.
    #[inline]
    fn triangle_visible(&self, idx: usize, visibility: Option<&VisibilityMode>) -> bool {
        match visibility {
            None => true,
            Some(vis) => self
                .triangles
                .get(idx)
                .is_some_and(|tri| vis.is_visible(tri.node_id)),
        }
    }
}
