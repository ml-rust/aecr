//! Instance-level 12-bin SAH AABB BVH: build, ray and closest-point traversal, frustum tests.

use cadr::BvhAabb;
use cadr::hlr::Aabb3;

use super::hit::norm3;

const SAH_BINS: usize = 12;
const LEAF_MAX_TRIS: usize = 4;
const LEAF_FORCE_SPLIT_THRESHOLD: usize = 16;

#[derive(Debug, Clone, Copy)]
pub(super) struct BvhNode {
    pub(super) aabb: Aabb3,
    pub(super) right_or_first: u32,
    pub(super) count: u32,
}

pub(super) trait BvhItem {
    fn bounds(&self) -> Aabb3;
    fn centroid(&self) -> [f64; 3];
}

pub(super) struct TraversalStack<T: Copy> {
    inline: [T; 64],
    len: usize,
    spill: Vec<T>,
}

impl<T: Copy> TraversalStack<T> {
    #[inline]
    pub(super) fn new(root: T) -> Self {
        let mut inline = [root; 64];
        inline[0] = root;
        Self {
            inline,
            len: 1,
            spill: Vec::new(),
        }
    }

    #[inline]
    pub(super) fn push(&mut self, val: T) {
        if self.len < 64 {
            self.inline[self.len] = val;
            self.len += 1;
        } else {
            self.spill.push(val);
        }
    }

    #[inline]
    pub(super) fn pop(&mut self) -> Option<T> {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FrustumRelation {
    Outside,
    Intersect,
    Inside,
}

#[inline]
pub(super) fn planes_are_finite(planes: &[[f64; 4]; 6]) -> bool {
    planes
        .iter()
        .all(|p| p[0].is_finite() && p[1].is_finite() && p[2].is_finite() && p[3].is_finite())
}

#[inline]
pub(super) fn classify_aabb_frustum(aabb: &Aabb3, planes: &[[f64; 4]; 6]) -> FrustumRelation {
    if aabb.is_empty() {
        return FrustumRelation::Outside;
    }
    let mut all_inside = true;
    for &[nx, ny, nz, d] in planes {
        let px = if nx >= 0.0 { aabb.max[0] } else { aabb.min[0] };
        let py = if ny >= 0.0 { aabb.max[1] } else { aabb.min[1] };
        let pz = if nz >= 0.0 { aabb.max[2] } else { aabb.min[2] };
        if nx * px + ny * py + nz * pz + d < 0.0 {
            return FrustumRelation::Outside;
        }

        let qx = if nx >= 0.0 { aabb.min[0] } else { aabb.max[0] };
        let qy = if ny >= 0.0 { aabb.min[1] } else { aabb.max[1] };
        let qz = if nz >= 0.0 { aabb.min[2] } else { aabb.max[2] };
        if nx * qx + ny * qy + nz * qz + d < 0.0 {
            all_inside = false;
        }
    }
    if all_inside {
        FrustumRelation::Inside
    } else {
        FrustumRelation::Intersect
    }
}

pub(super) fn build_bvh<T: BvhItem>(items: &mut [T]) -> Vec<BvhNode> {
    if items.is_empty() {
        return Vec::new();
    }
    let mut nodes = Vec::with_capacity(items.len().saturating_mul(2));
    build_recursive(items, 0, &mut nodes);
    nodes
}

pub(super) fn traverse_ray_bvh(
    nodes: &[BvhNode],
    origin: [f64; 3],
    dir: [f64; 3],
    t_min: f64,
    t_max: f64,
    mut on_leaf: impl FnMut(usize, usize, &mut f64),
) {
    if nodes.is_empty() || t_min > t_max {
        return;
    }
    let dir_len = norm3(dir);
    if !dir_len.is_finite() || dir_len == 0.0 {
        return;
    }
    let dir_eps = 1e-15 * dir_len;
    if ray_intersects_aabb(origin, dir, dir_eps, &nodes[0].aabb, t_min, t_max).is_none() {
        return;
    }

    let mut best_t = t_max;
    let mut stack = TraversalStack::new(0usize);

    while let Some(node_idx) = stack.pop() {
        let node = nodes[node_idx];
        if ray_intersects_aabb(origin, dir, dir_eps, &node.aabb, t_min, best_t).is_none() {
            continue;
        }
        if node.count > 0 {
            let start = node.right_or_first as usize;
            let end = start + node.count as usize;
            on_leaf(start, end, &mut best_t);
        } else {
            let left = node_idx + 1;
            let right = node.right_or_first as usize;
            let t_left =
                ray_intersects_aabb(origin, dir, dir_eps, &nodes[left].aabb, t_min, best_t);
            let t_right =
                ray_intersects_aabb(origin, dir, dir_eps, &nodes[right].aabb, t_min, best_t);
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
}

/// Computes the exact squared Euclidean distance from point `p` to `aabb` (`0.0` when inside or on
/// the boundary, `f64::INFINITY` when `aabb` is empty).
#[inline]
pub fn aabb_distance_sq(aabb: &Aabb3, p: [f64; 3]) -> f64 {
    if aabb.is_empty() {
        return f64::INFINITY;
    }
    let dx = if p[0] < aabb.min[0] {
        aabb.min[0] - p[0]
    } else if p[0] > aabb.max[0] {
        p[0] - aabb.max[0]
    } else {
        0.0
    };
    let dy = if p[1] < aabb.min[1] {
        aabb.min[1] - p[1]
    } else if p[1] > aabb.max[1] {
        p[1] - aabb.max[1]
    } else {
        0.0
    };
    let dz = if p[2] < aabb.min[2] {
        aabb.min[2] - p[2]
    } else if p[2] > aabb.max[2] {
        p[2] - aabb.max[2]
    } else {
        0.0
    };
    dx * dx + dy * dy + dz * dz
}

pub(super) fn traverse_closest_bvh(
    nodes: &[BvhNode],
    point: [f64; 3],
    max_dist_sq: f64,
    mut on_leaf: impl FnMut(usize, usize, &mut f64, &mut bool),
) {
    if nodes.is_empty() {
        return;
    }
    let root_dist_sq = aabb_distance_sq(&nodes[0].aabb, point);
    if root_dist_sq > max_dist_sq {
        return;
    }

    let mut best_dist_sq = max_dist_sq;
    let mut found = false;
    let mut stack = TraversalStack::new((0usize, root_dist_sq));

    while let Some((node_idx, node_dist_sq)) = stack.pop() {
        if found {
            if node_dist_sq >= best_dist_sq {
                continue;
            }
        } else if node_dist_sq > best_dist_sq {
            continue;
        }

        let node = nodes[node_idx];
        if node.count > 0 {
            let start = node.right_or_first as usize;
            let end = start + node.count as usize;
            on_leaf(start, end, &mut best_dist_sq, &mut found);
        } else {
            let left = node_idx + 1;
            let right = node.right_or_first as usize;
            let dl = aabb_distance_sq(&nodes[left].aabb, point);
            let dr = aabb_distance_sq(&nodes[right].aabb, point);
            let keep_l = if found {
                dl < best_dist_sq
            } else {
                dl <= best_dist_sq
            };
            let keep_r = if found {
                dr < best_dist_sq
            } else {
                dr <= best_dist_sq
            };
            match (keep_l, keep_r) {
                (true, true) => {
                    if dl <= dr {
                        stack.push((right, dr));
                        stack.push((left, dl));
                    } else {
                        stack.push((left, dl));
                        stack.push((right, dr));
                    }
                }
                (true, false) => stack.push((left, dl)),
                (false, true) => stack.push((right, dr)),
                (false, false) => {}
            }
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

fn build_recursive<T: BvhItem>(
    items: &mut [T],
    first_index: usize,
    nodes: &mut Vec<BvhNode>,
) -> usize {
    let mut node_aabb = Aabb3::EMPTY;
    let mut centroid_aabb = Aabb3::EMPTY;
    for item in items.iter() {
        node_aabb = node_aabb.union(item.bounds());
        centroid_aabb.expand_point(item.centroid());
    }

    let node_idx = nodes.len();
    let count = items.len();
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
        let span = c_max - c_min;
        if !span.is_finite() || span <= 1e-12 {
            continue;
        }

        let mut bins = [SahBin::default(); SAH_BINS];
        let scale = (SAH_BINS as f64) / span;
        for item in items.iter() {
            let b = (((item.centroid()[axis] - c_min) * scale) as usize).min(SAH_BINS - 1);
            bins[b].count += 1;
            bins[b].aabb = bins[b].aabb.union(item.bounds());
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
            partition_slice(items, |item| item.centroid()[axis] < best_split_pos)
        }
        _ if count > LEAF_FORCE_SPLIT_THRESHOLD => {
            let axis = centroid_aabb.longest_axis();
            let mid_idx = count / 2;
            items.select_nth_unstable_by(mid_idx, |a, b| {
                a.centroid()[axis].total_cmp(&b.centroid()[axis])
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

    let (left_items, right_items) = items.split_at_mut(split);
    nodes[node_idx].count = 0;
    let _ = build_recursive(left_items, first_index, nodes);
    let right_idx = build_recursive(right_items, first_index + split, nodes);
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
pub(super) fn ray_intersects_aabb(
    origin: [f64; 3],
    dir: [f64; 3],
    dir_eps: f64,
    aabb: &Aabb3,
    t_min: f64,
    t_max: f64,
) -> Option<f64> {
    let mut t0 = t_min;
    let mut t1 = t_max;
    for axis in 0..3 {
        let d = dir[axis];
        let o = origin[axis];
        if d.abs() <= dir_eps {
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

/// Converts a `cadr` triangle-BVH box into the viewport's [`Aabb3`].
#[inline]
pub(super) fn to_aabb3(aabb: BvhAabb) -> Aabb3 {
    Aabb3 {
        min: aabb.min,
        max: aabb.max,
    }
}
