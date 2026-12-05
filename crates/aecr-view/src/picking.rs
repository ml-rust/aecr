//! 12-bin SAH BVH and exact `f64` Möller-Trumbore ray picking with `SectionBox` filtering.

use aecr_pig::NodeId;
use cadr::hlr::Aabb3;
use numr::dtype::DType;
use numr::runtime::Runtime;

use crate::camera::{OrbitCamera, Ray3};
use crate::error::ViewError;
use crate::math::{cross3, dot3, is_finite3, sub3};
use crate::scene::SceneMesh;
use crate::section::SectionBox;

const SAH_BINS: usize = 12;
const LEAF_MAX_TRIS: usize = 4;
const LEAF_FORCE_SPLIT_THRESHOLD: usize = 16;

/// World-space ray picking intersection result.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PickHit {
    /// Identifier of the intersected PIG node or IFC element.
    pub node_id: NodeId,
    /// Exact world-space intersection coordinates `[x, y, z]` in meters.
    pub hit_point: [f64; 3],
    /// Ray parameter `t >= 0.0` from `ray.origin` along unit `ray.direction`.
    pub distance: f64,
    /// Zero-based global triangle index in the scene mesh.
    pub triangle_index: u32,
}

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

#[derive(Debug, Clone, Copy)]
struct BvhNode {
    aabb: Aabb3,
    right_or_first: u32,
    count: u32,
}

/// Zero-`unsafe` flat-array 12-bin SAH BVH over world-space `f64` scene triangles.
#[derive(Debug, Clone)]
pub struct SceneBvh {
    nodes: Vec<BvhNode>,
    triangles: Vec<SceneTriangle>,
}

impl SceneBvh {
    /// Builds a 12-bin SAH [`SceneBvh`] over `triangles`.
    pub fn build(mut triangles: Vec<SceneTriangle>) -> Self {
        if triangles.is_empty() {
            return Self {
                nodes: Vec::new(),
                triangles,
            };
        }
        let mut nodes = Vec::with_capacity(triangles.len().saturating_mul(2));
        build_recursive(&mut triangles, 0, &mut nodes);
        Self { nodes, triangles }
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
        self.nodes.first().map(|n| n.aabb)
    }

    /// Picks the closest triangle along `ray` (`t >= 0`), filtering out clipped regions via `section`.
    pub fn pick(&self, ray: &Ray3, section: Option<&SectionBox>) -> Option<PickHit> {
        self.pick_in_range(ray, 0.0, f64::INFINITY, section)
    }

    /// Picks the closest triangle along `ray` within `[t_min, t_max]` and optional `section`.
    pub fn pick_in_range(
        &self,
        ray: &Ray3,
        t_min: f64,
        t_max: f64,
        section: Option<&SectionBox>,
    ) -> Option<PickHit> {
        if self.nodes.is_empty()
            || !is_finite3(ray.origin)
            || !is_finite3(ray.direction)
            || t_min > t_max
            || norm_sq3(ray.direction) == 0.0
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

        ray_intersects_aabb(
            ray.origin,
            ray.direction,
            &self.nodes[0].aabb,
            eff_min,
            eff_max,
        )?;

        let mut best_t = eff_max;
        let mut best_hit: Option<PickHit> = None;
        let mut stack = TraversalStack::new(0);

        while let Some(node_idx) = stack.pop() {
            let node = self.nodes[node_idx];
            if ray_intersects_aabb(ray.origin, ray.direction, &node.aabb, eff_min, best_t).is_none()
            {
                continue;
            }
            if node.count > 0 {
                let start = node.right_or_first as usize;
                let end = start + node.count as usize;
                for tri in &self.triangles[start..end] {
                    if let Some(t) = ray_triangle(ray.origin, ray.direction, tri, eff_min, best_t) {
                        best_t = t;
                        best_hit = Some(PickHit {
                            node_id: tri.node_id,
                            hit_point: ray.point_at(t),
                            distance: t,
                            triangle_index: tri.triangle_index,
                        });
                    }
                }
            } else {
                let left = node_idx + 1;
                let right = node.right_or_first as usize;
                let t_left = ray_intersects_aabb(
                    ray.origin,
                    ray.direction,
                    &self.nodes[left].aabb,
                    eff_min,
                    best_t,
                );
                let t_right = ray_intersects_aabb(
                    ray.origin,
                    ray.direction,
                    &self.nodes[right].aabb,
                    eff_min,
                    best_t,
                );
                match (t_left, t_right) {
                    (Some(tl), Some(tr)) => {
                        if tl <= tr {
                            stack.push(right);
                            stack.push(left);
                        } else {
                            stack.push(left);
                            stack.push(right);
                        }
                    }
                    (Some(_), None) => stack.push(left),
                    (None, Some(_)) => stack.push(right),
                    (None, None) => {}
                }
            }
        }

        best_hit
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
        let ray = camera.screen_to_world_ray(screen_x, screen_y, viewport_w, viewport_h)?;
        Ok(self.pick(&ray, section))
    }
}

struct TraversalStack {
    inline: [usize; 64],
    len: usize,
    spill: Vec<usize>,
}

impl TraversalStack {
    #[inline]
    fn new(root: usize) -> Self {
        let mut inline = [0usize; 64];
        inline[0] = root;
        Self {
            inline,
            len: 1,
            spill: Vec::new(),
        }
    }

    #[inline]
    fn push(&mut self, val: usize) {
        if self.len < 64 {
            self.inline[self.len] = val;
            self.len += 1;
        } else {
            self.spill.push(val);
        }
    }

    #[inline]
    fn pop(&mut self) -> Option<usize> {
        if let Some(v) = self.spill.pop() {
            return Some(v);
        }
        if self.len == 0 {
            None
        } else {
            self.len -= 1;
            Some(self.inline[self.len])
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct SahBin {
    aabb: Aabb3,
    count: usize,
}

impl Default for SahBin {
    fn default() -> Self {
        Self {
            aabb: Aabb3::EMPTY,
            count: 0,
        }
    }
}

fn build_recursive(
    triangles: &mut [SceneTriangle],
    first_index: usize,
    nodes: &mut Vec<BvhNode>,
) -> usize {
    let mut node_aabb = Aabb3::EMPTY;
    let mut centroid_aabb = Aabb3::EMPTY;
    for tri in triangles.iter() {
        node_aabb = node_aabb.union(tri.aabb);
        centroid_aabb.expand_point(tri.centroid);
    }

    let node_idx = nodes.len();
    let count = triangles.len();
    nodes.push(BvhNode {
        aabb: node_aabb,
        right_or_first: first_index as u32,
        count: count as u32,
    });

    if count <= LEAF_MAX_TRIS {
        return node_idx;
    }

    let mut best_axis = None;
    let mut best_split_pos = 0.0_f64;
    let mut best_cost = f64::INFINITY;
    let parent_area = node_aabb.surface_area().max(1e-18);

    for axis in 0..3 {
        let c_min = centroid_aabb.min[axis];
        let c_max = centroid_aabb.max[axis];
        if c_max - c_min <= 1e-12 {
            continue;
        }

        let mut bins = [SahBin::default(); SAH_BINS];
        let scale = (SAH_BINS as f64) / (c_max - c_min);
        for tri in triangles.iter() {
            let b = (((tri.centroid[axis] - c_min) * scale) as usize).min(SAH_BINS - 1);
            bins[b].count += 1;
            bins[b].aabb = bins[b].aabb.union(tri.aabb);
        }

        let mut left_area = [0.0_f64; SAH_BINS - 1];
        let mut left_count = [0_usize; SAH_BINS - 1];
        let mut cur_box = Aabb3::EMPTY;
        let mut cur_cnt = 0usize;
        for i in 0..(SAH_BINS - 1) {
            cur_box = cur_box.union(bins[i].aabb);
            cur_cnt += bins[i].count;
            left_area[i] = cur_box.surface_area();
            left_count[i] = cur_cnt;
        }

        let mut right_box = Aabb3::EMPTY;
        let mut right_cnt = 0usize;
        for i in (1..SAH_BINS).rev() {
            right_box = right_box.union(bins[i].aabb);
            right_cnt += bins[i].count;
            let lc = left_count[i - 1];
            if lc == 0 || right_cnt == 0 {
                continue;
            }
            let cost = 1.0
                + (lc as f64 * left_area[i - 1] + right_cnt as f64 * right_box.surface_area())
                    / parent_area;
            if cost < best_cost {
                best_cost = cost;
                best_axis = Some(axis);
                best_split_pos = c_min + (i as f64) / scale;
            }
        }
    }

    let leaf_cost = count as f64;
    let mid = match best_axis {
        Some(axis) if best_cost < leaf_cost || count > LEAF_FORCE_SPLIT_THRESHOLD => {
            partition_slice(triangles, |tri| tri.centroid[axis] < best_split_pos)
        }
        _ if count > LEAF_FORCE_SPLIT_THRESHOLD => {
            let axis = centroid_aabb.longest_axis();
            let mid_idx = count / 2;
            triangles.select_nth_unstable_by(mid_idx, |a, b| {
                a.centroid[axis].total_cmp(&b.centroid[axis])
            });
            mid_idx
        }
        _ => return node_idx,
    };

    let split = if mid == 0 || mid == count {
        if count <= LEAF_FORCE_SPLIT_THRESHOLD {
            return node_idx;
        }
        count / 2
    } else {
        mid
    };

    let (left_tris, right_tris) = triangles.split_at_mut(split);
    nodes[node_idx].count = 0;
    let _ = build_recursive(left_tris, first_index, nodes);
    let right_idx = build_recursive(right_tris, first_index + split, nodes);
    nodes[node_idx].right_or_first = right_idx as u32;
    node_idx
}

fn partition_slice<T>(slice: &mut [T], mut pred: impl FnMut(&T) -> bool) -> usize {
    let mut left = 0usize;
    let mut right = slice.len();
    while left < right {
        if pred(&slice[left]) {
            left += 1;
        } else {
            right -= 1;
            slice.swap(left, right);
        }
    }
    left
}

#[inline]
fn ray_intersects_aabb(
    origin: [f64; 3],
    dir: [f64; 3],
    aabb: &Aabb3,
    t_min: f64,
    t_max: f64,
) -> Option<f64> {
    let mut t0 = t_min;
    let mut t1 = t_max;
    for axis in 0..3 {
        let d = dir[axis];
        let o = origin[axis];
        if d.abs() <= 1e-15 {
            if o < aabb.min[axis] || o > aabb.max[axis] {
                return None;
            }
            continue;
        }
        let inv_d = 1.0 / d;
        let a = (aabb.min[axis] - o) * inv_d;
        let b = (aabb.max[axis] - o) * inv_d;
        let (near_t, far_t) = if a <= b { (a, b) } else { (b, a) };
        t0 = t0.max(near_t);
        t1 = t1.min(far_t);
        if t1 < t0 {
            return None;
        }
    }
    Some(t0)
}

#[inline]
fn ray_triangle(
    origin: [f64; 3],
    dir: [f64; 3],
    tri: &SceneTriangle,
    t_min: f64,
    t_max: f64,
) -> Option<f64> {
    const EDGE_EPS: f64 = 1e-9;
    let e1 = sub3(tri.v1, tri.v0);
    let e2 = sub3(tri.v2, tri.v0);
    let pvec = cross3(dir, e2);
    let det = dot3(e1, pvec);
    let scale = norm3(e1) * norm3(e2);
    if scale == 0.0 || det.abs() <= 1e-12 * scale {
        return None;
    }
    let inv_det = 1.0 / det;
    let tvec = sub3(origin, tri.v0);
    let u = dot3(tvec, pvec) * inv_det;
    if !(-EDGE_EPS..=1.0 + EDGE_EPS).contains(&u) {
        return None;
    }
    let qvec = cross3(tvec, e1);
    let v = dot3(dir, qvec) * inv_det;
    if v < -EDGE_EPS || u + v > 1.0 + EDGE_EPS {
        return None;
    }
    let t = dot3(e2, qvec) * inv_det;
    if t >= t_min && t <= t_max {
        Some(t)
    } else {
        None
    }
}

#[inline]
fn norm_sq3(a: [f64; 3]) -> f64 {
    dot3(a, a)
}

#[inline]
fn norm3(a: [f64; 3]) -> f64 {
    norm_sq3(a).sqrt()
}

#[cfg(test)]
mod tests {
    use std::f64::consts::FRAC_PI_4;

    use aecr_pig::NodeId;
    use cadr::hlr::Aabb3;

    use super::{SceneBvh, SceneTriangle};
    use crate::camera::{OrbitCamera, ProjectionMode, Ray3};
    use crate::error::ViewError;
    use crate::section::{FACE_MAX_Z, SectionBox};

    fn push_box_tris(tris: &mut Vec<SceneTriangle>, min: [f64; 3], max: [f64; 3], node_id: NodeId) {
        let p = [
            [min[0], min[1], min[2]],
            [max[0], min[1], min[2]],
            [max[0], max[1], min[2]],
            [min[0], max[1], min[2]],
            [min[0], min[1], max[2]],
            [max[0], min[1], max[2]],
            [max[0], max[1], max[2]],
            [min[0], max[1], max[2]],
        ];
        let faces = [
            [0, 2, 1],
            [0, 3, 2], // bottom -Z
            [4, 5, 6],
            [4, 6, 7], // top +Z
            [0, 1, 5],
            [0, 5, 4], // -Y
            [2, 3, 7],
            [2, 7, 6], // +Y
            [1, 2, 6],
            [1, 6, 5], // +X
            [3, 0, 4],
            [3, 4, 7], // -X
        ];
        for [a, b, c] in faces {
            let idx = u32::try_from(tris.len()).unwrap_or(0);
            tris.push(SceneTriangle::new(p[a], p[b], p[c], node_id, idx));
        }
    }

    #[test]
    fn bvh_picks_stacked_boxes_and_section_box_exposes_interior() -> Result<(), ViewError> {
        let mut tris = Vec::new();
        // Outer enclosing box [0, 10]^3 (top face at z = 10).
        push_box_tris(&mut tris, [0.0, 0.0, 0.0], [10.0, 10.0, 10.0], NodeId(100));
        // Interior box [3, 7] x [3, 7] x [2, 5] (top face at z = 5).
        push_box_tris(&mut tris, [3.0, 3.0, 2.0], [7.0, 7.0, 5.0], NodeId(200));

        let bvh = SceneBvh::build(tris);
        assert_eq!(bvh.triangle_count(), 24);

        let ray = Ray3::new([5.0, 5.0, 20.0], [0.0, 0.0, -1.0])?;

        // Without section clipping, the outer shell top face at z = 10 occludes NodeId(200).
        let unclipped = bvh
            .pick(&ray, None)
            .ok_or_else(|| ViewError::InvalidScene("expected outer box hit".to_owned()))?;
        assert_eq!(unclipped.node_id, NodeId(100));
        assert!((unclipped.hit_point[2] - 10.0).abs() < 1e-9);
        assert!((unclipped.distance - 10.0).abs() < 1e-9);

        // Clipping +Z at z = 6.5 removes the outer shell top face and exposes interior NodeId(200).
        let mut sbox = SectionBox::from_aabb(Aabb3 {
            min: [-1.0, -1.0, -1.0],
            max: [11.0, 11.0, 11.0],
        })?;
        sbox.set_face_offset(FACE_MAX_Z, 6.5)?;

        let clipped = bvh
            .pick(&ray, Some(&sbox))
            .ok_or_else(|| ViewError::InvalidScene("expected interior box hit".to_owned()))?;
        assert_eq!(clipped.node_id, NodeId(200));
        assert!((clipped.hit_point[2] - 5.0).abs() < 1e-9);
        assert!((clipped.distance - 15.0).abs() < 1e-9);

        // Screen-space center ray from top-down plan camera hits the same interior box when clipped.
        let plan_cam = OrbitCamera::plan_2d([5.0, 5.0, 0.0], 20.0, 8.0)?;
        let screen_hit = plan_cam_pick(&bvh, &plan_cam, &sbox)?;
        assert_eq!(screen_hit.node_id, NodeId(200));

        // Perspective corner miss returns None.
        let persp = OrbitCamera::new(
            [5.0, 5.0, 5.0],
            0.0,
            0.3,
            30.0,
            ProjectionMode::Perspective {
                fov_y_rad: FRAC_PI_4,
            },
        )?;
        assert!(
            bvh.pick_from_screen(&persp, 0.0, 0.0, 800.0, 600.0, Some(&sbox))?
                .is_none()
        );
        Ok(())
    }

    fn plan_cam_pick(
        bvh: &SceneBvh,
        cam: &OrbitCamera,
        sbox: &SectionBox,
    ) -> Result<super::PickHit, ViewError> {
        bvh.pick_from_screen(cam, 400.0, 300.0, 800.0, 600.0, Some(sbox))?
            .ok_or_else(|| ViewError::InvalidScene("expected screen center hit".to_owned()))
    }
}
