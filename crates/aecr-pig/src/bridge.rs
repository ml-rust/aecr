//! GPU-native `numr::Runtime` placement bridge (`ifcr`) and content-addressed B-Rep cache (`cadr`).

use std::collections::HashMap;

use cadr::brep::{BrepModel, SolidId, TopologyReport};
use ifcr::geom::{GeomError, eval_world_matrices_shifted};
use ifcr::schema::{NO_PARENT, PlacementTable};
use numr::dtype::DType;
use numr::ops::{ScalarOps, TensorOps};
use numr::runtime::Runtime;

use crate::error::PigError;
use crate::graph::{NodePayload, PigGraph, PigNode};
use crate::ids::{ContentHash, NodeId};

/// Column-major 4x4 homogeneous transform matrix (`matrix[col][row]`) in meters.
pub type Mat4 = [[f64; 4]; 4];

/// Cached B-Rep solid and Euler-Poincare verification report for a solid feature node.
#[derive(Debug, Clone)]
pub struct CachedSolid {
    /// Evaluated radial-edge B-Rep model owning `solid`.
    pub model: BrepModel,
    /// Handle to the evaluated solid inside `model`.
    pub solid: SolidId,
    /// Manifoldness, Euler-Poincare, volume, and surface area report.
    pub report: TopologyReport,
}

/// Content-addressed B-Rep rebuild cache keyed by node [`ContentHash`].
#[derive(Debug, Clone, Default)]
pub struct CadrGeometryCache {
    entries: HashMap<ContentHash, CachedSolid>,
    hits: u64,
    misses: u64,
}

impl CadrGeometryCache {
    /// Creates an empty [`CadrGeometryCache`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Evaluates a `BoxSolid` or `CylinderSolid` node via `cadr::brep::BrepModel`, skipping
    /// rebuild on a [`ContentHash`] cache hit.
    ///
    /// Returns `Ok(None)` for nodes whose payload is not a supported solid primitive.
    pub fn eval_node(&mut self, node: &PigNode) -> Result<Option<&CachedSolid>, PigError> {
        let is_solid = matches!(
            node.payload,
            NodePayload::BoxSolid { .. } | NodePayload::CylinderSolid { .. }
        );
        if !is_solid {
            return Ok(None);
        }

        if self.entries.contains_key(&node.content_hash) {
            self.hits = self.hits.saturating_add(1);
            return Ok(self.entries.get(&node.content_hash));
        }

        let mut model = BrepModel::new();
        let solid = match &node.payload {
            NodePayload::BoxSolid { origin, size } => model.make_box(*origin, *size)?,
            NodePayload::CylinderSolid {
                origin,
                axis,
                radius,
                height,
            } => model.make_cylinder(*origin, *axis, *radius, *height)?,
            _ => return Ok(None),
        };
        let report = model.check_manifold_and_euler(solid)?;

        self.entries.insert(
            node.content_hash,
            CachedSolid {
                model,
                solid,
                report,
            },
        );
        self.misses = self.misses.saturating_add(1);
        Ok(self.entries.get(&node.content_hash))
    }

    /// Evaluates all dirty solid primitive nodes in `graph` in topological order.
    ///
    /// Returns `(node_id, cache_hit)` pairs for every solid primitive node visited.
    pub fn eval_dirty(&mut self, graph: &PigGraph) -> Result<Vec<(NodeId, bool)>, PigError> {
        let order = graph.dirty_evaluation_order()?;
        let mut results = Vec::new();
        for id in order {
            let Some(node) = graph.get(id) else {
                continue;
            };
            let pre_hits = self.hits;
            if self.eval_node(node)?.is_some() {
                results.push((id, self.hits > pre_hits));
            }
        }
        Ok(results)
    }

    /// Returns the number of cached solids currently stored.
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no cached solids are stored.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns total cache hit count since creation or last [`clear`](Self::clear).
    #[inline]
    pub fn hits(&self) -> u64 {
        self.hits
    }

    /// Returns total cache miss (rebuild) count since creation or last [`clear`](Self::clear).
    #[inline]
    pub fn misses(&self) -> u64 {
        self.misses
    }

    /// Returns `true` if a solid for `hash` is already cached.
    #[inline]
    pub fn contains(&self, hash: ContentHash) -> bool {
        self.entries.contains_key(&hash)
    }

    /// Looks up a previously evaluated solid by [`ContentHash`] without recording a hit/miss.
    #[inline]
    pub fn get(&self, hash: ContentHash) -> Option<&CachedSolid> {
        self.entries.get(&hash)
    }

    /// Clears all cached solids and resets hit/miss counters.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.hits = 0;
        self.misses = 0;
    }
}

/// Evaluates world 4x4 column-major placement matrices in meters on any `numr::Runtime`.
///
/// Subtracts `origin_shift_m` from root translations in `f64` before narrowing to `dtype`
/// (`DType::F64` or `DType::F32`), preserving sub-millimeter precision on geodetic coordinates.
pub fn eval_node_world_matrices<R: Runtime<DType = DType>>(
    client: &R::Client,
    graph: &PigGraph,
    origin_shift_m: [f64; 3],
    dtype: DType,
) -> Result<Vec<(NodeId, Mat4)>, PigError>
where
    R::Client: TensorOps<R> + ScalarOps<R>,
{
    let mut placement_nodes: Vec<(NodeId, Option<NodeId>, Mat4)> = Vec::new();
    for (&id, node) in graph.nodes() {
        if let NodePayload::Placement { parent, matrix } = node.payload {
            placement_nodes.push((id, parent, matrix));
        }
    }

    if placement_nodes.is_empty() {
        let empty = PlacementTable {
            entity_ids: Vec::new(),
            parent_slot: Vec::new(),
            local_matrices: Vec::new(),
            topo_order: Vec::new(),
            level_offsets: vec![0],
            product_placements: Vec::new(),
            length_to_meters: 1.0,
        };
        let _ = eval_world_matrices_shifted::<R>(client, &empty, origin_shift_m, dtype)?;
        return Ok(Vec::new());
    }

    let n = placement_nodes.len();
    let mut entity_ids = Vec::with_capacity(n);
    let mut local_matrices = Vec::with_capacity(n);
    for &(id, _, matrix) in &placement_nodes {
        entity_ids.push(id.0);
        local_matrices.push(flatten_col_major(matrix));
    }

    let mut parent_slot = vec![NO_PARENT; n];
    for (slot, &(id, parent, _)) in placement_nodes.iter().enumerate() {
        if let Some(parent_id) = parent {
            let Ok(ps) = entity_ids.binary_search(&parent_id.0) else {
                if graph.get(parent_id).is_some() {
                    return Err(PigError::InvalidParameter(format!(
                        "placement node {id} references non-Placement parent {parent_id}"
                    )));
                }
                return Err(PigError::NodeNotFound(parent_id));
            };
            let ps_u32 = u32::try_from(ps).map_err(|_| {
                PigError::InvalidParameter("placement node count exceeds u32".to_owned())
            })?;
            parent_slot[slot] = ps_u32;
        }
    }

    let (topo_order, level_offsets) = compute_placement_levels(&entity_ids, &parent_slot)?;
    let table = PlacementTable {
        entity_ids,
        parent_slot,
        local_matrices,
        topo_order,
        level_offsets,
        product_placements: Vec::new(),
        length_to_meters: 1.0,
    };

    let tensor = eval_world_matrices_shifted::<R>(client, &table, origin_shift_m, dtype)?;
    let mut out = Vec::with_capacity(n);

    match dtype {
        DType::F64 => {
            let vals: Vec<f64> = tensor.try_to_vec()?;
            for (&raw_id, chunk) in table.entity_ids.iter().zip(vals.as_chunks::<16>().0.iter()) {
                out.push((NodeId(raw_id), unflatten_col_major_f64(chunk)));
            }
        }
        DType::F32 => {
            let vals: Vec<f32> = tensor.try_to_vec()?;
            for (&raw_id, chunk) in table.entity_ids.iter().zip(vals.as_chunks::<16>().0.iter()) {
                out.push((NodeId(raw_id), unflatten_col_major_f32(chunk)));
            }
        }
        other => {
            return Err(PigError::IfcrGeom(GeomError::UnsupportedDType {
                dtype: other,
                runtime: R::name(),
            }));
        }
    }

    Ok(out)
}

#[inline]
fn flatten_col_major(m: Mat4) -> [f64; 16] {
    [
        m[0][0], m[0][1], m[0][2], m[0][3], //
        m[1][0], m[1][1], m[1][2], m[1][3], //
        m[2][0], m[2][1], m[2][2], m[2][3], //
        m[3][0], m[3][1], m[3][2], m[3][3],
    ]
}

#[inline]
fn unflatten_col_major_f64(c: &[f64; 16]) -> Mat4 {
    [
        [c[0], c[1], c[2], c[3]],
        [c[4], c[5], c[6], c[7]],
        [c[8], c[9], c[10], c[11]],
        [c[12], c[13], c[14], c[15]],
    ]
}

#[inline]
fn unflatten_col_major_f32(c: &[f32; 16]) -> Mat4 {
    unflatten_col_major_f64(&c.map(f64::from))
}

fn compute_placement_levels(
    entity_ids: &[u64],
    parent_slot: &[u32],
) -> Result<(Vec<u32>, Vec<u32>), PigError> {
    let n = entity_ids.len();
    let mut color = vec![0_u8; n];
    let mut depth = vec![0_u32; n];
    let mut path: Vec<usize> = Vec::new();

    for start in 0..n {
        if color[start] != 0 {
            continue;
        }
        path.clear();
        let mut cur = start;
        loop {
            match color[cur] {
                1 => {
                    let cur_id = NodeId(entity_ids[cur]);
                    let parent_id = parent_slot
                        .get(cur)
                        .and_then(|&ps| entity_ids.get(ps as usize).copied())
                        .map_or(cur_id, NodeId);
                    return Err(PigError::CycleDetected {
                        from: cur_id,
                        to: parent_id,
                    });
                }
                2 => break,
                _ => {}
            }
            color[cur] = 1;
            path.push(cur);
            let p = parent_slot[cur];
            if p == NO_PARENT {
                break;
            }
            cur = p as usize;
        }

        while let Some(node) = path.pop() {
            color[node] = 2;
            let p = parent_slot[node];
            depth[node] = if p == NO_PARENT {
                0
            } else {
                depth[p as usize].saturating_add(1)
            };
        }
    }

    let max_depth = depth.iter().copied().max().unwrap_or(0) as usize;
    let num_levels = max_depth + 1;
    let mut level_counts = vec![0_u32; num_levels];
    for &d in &depth {
        if let Some(cnt) = level_counts.get_mut(d as usize) {
            *cnt += 1;
        }
    }

    let mut level_offsets = Vec::with_capacity(num_levels + 1);
    level_offsets.push(0_u32);
    let mut acc = 0_u32;
    for &count in &level_counts {
        acc += count;
        level_offsets.push(acc);
    }

    let mut write_cursors = level_offsets[..num_levels].to_vec();
    let mut topo_order = vec![0_u32; n];
    for (slot, &d) in depth.iter().enumerate() {
        let cursor = &mut write_cursors[d as usize];
        let pos = *cursor as usize;
        *cursor += 1;
        topo_order[pos] = slot as u32;
    }

    Ok((topo_order, level_offsets))
}

#[cfg(test)]
mod tests {
    use std::f64::consts::PI;

    use numr::dtype::DType;
    use numr::runtime::Runtime;
    use numr::runtime::cpu::{CpuDevice, CpuRuntime};

    use super::{CadrGeometryCache, eval_node_world_matrices};
    use crate::error::PigError;
    use crate::graph::{NodeKind, NodePayload, PigGraph, PigNode};
    use crate::ids::{ContentHash, ElementGuid, NodeId};

    fn make_placement_node(id: u64, parent: Option<NodeId>, matrix: [[f64; 4]; 4]) -> PigNode {
        PigNode {
            id: NodeId(id),
            guid: ElementGuid::from_seed(&id.to_le_bytes()),
            name: format!("place_{id}"),
            kind: NodeKind::Assembly,
            inputs: parent.into_iter().collect(),
            anchors: Vec::new(),
            payload: NodePayload::Placement { parent, matrix },
            content_hash: ContentHash::ZERO,
        }
    }

    #[test]
    fn eval_node_world_matrices_f64_and_f32_with_geodetic_shift() -> Result<(), PigError> {
        let device = CpuDevice::new();
        let client = CpuRuntime::default_client(&device);

        // Empty graph returns empty Vec and still validates dtype.
        let empty = PigGraph::new();
        let empty_mats =
            eval_node_world_matrices::<CpuRuntime>(&client, &empty, [0.0; 3], DType::F64)?;
        assert!(empty_mats.is_empty());
        assert!(matches!(
            eval_node_world_matrices::<CpuRuntime>(&client, &empty, [0.0; 3], DType::I32),
            Err(PigError::IfcrGeom(_))
        ));

        let mut graph = PigGraph::new();
        // Root at geodetic offset (380_000, 5_600_000, 120) rotated +90 deg around Z:
        // local X' -> world +Y, local Y' -> world -X.
        let root_mat = [
            [0.0, 1.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [380_000.0, 5_600_000.0, 120.0, 1.0],
        ];
        // Child offset by local (2.0, 1.0, 3.0) -> world shift (-1.0, +2.0, +3.0).
        let child_mat = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [2.0, 1.0, 3.0, 1.0],
        ];
        graph.upsert_node(make_placement_node(10, None, root_mat))?;
        graph.upsert_node(make_placement_node(20, Some(NodeId(10)), child_mat))?;

        let shift = [380_000.0, 5_600_000.0, 120.0];
        let world_f64 = eval_node_world_matrices::<CpuRuntime>(&client, &graph, shift, DType::F64)?;
        let world_f32 = eval_node_world_matrices::<CpuRuntime>(&client, &graph, shift, DType::F32)?;

        assert_eq!(world_f64.len(), 2);
        assert_eq!(world_f32.len(), 2);
        assert_eq!(world_f64[0].0, NodeId(10));
        assert_eq!(world_f64[1].0, NodeId(20));

        // Shifted root translation is [0, 0, 0]; shifted child translation is [-1, 2, 3].
        assert!(world_f64[0].1[3][0].abs() < 1e-12);
        assert!(world_f64[0].1[3][1].abs() < 1e-12);
        assert!(world_f64[0].1[3][2].abs() < 1e-12);
        assert!((world_f64[1].1[3][0] - (-1.0)).abs() < 1e-12);
        assert!((world_f64[1].1[3][1] - 2.0).abs() < 1e-12);
        assert!((world_f64[1].1[3][2] - 3.0).abs() < 1e-12);

        // Shifted F32 preserves sub-millimeter precision despite geodetic root magnitude.
        for (col_32, col_64) in world_f32[1].1.iter().zip(world_f64[1].1.iter()) {
            for (val_32, val_64) in col_32.iter().zip(col_64.iter()) {
                assert!((val_32 - val_64).abs() < 1e-6);
            }
        }
        Ok(())
    }

    #[test]
    fn cadr_geometry_cache_evaluates_solids_and_skips_rebuilds_on_hit() -> Result<(), PigError> {
        let mut graph = PigGraph::new();
        graph.upsert_node(PigNode {
            id: NodeId(1),
            guid: ElementGuid::from_seed(b"param-1"),
            name: "width".to_owned(),
            kind: NodeKind::Parameter,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::ScalarParam {
                value: 2.0,
                unit: "m".to_owned(),
            },
            content_hash: ContentHash::ZERO,
        })?;
        graph.upsert_node(PigNode {
            id: NodeId(2),
            guid: ElementGuid::from_seed(b"box-2"),
            name: "slab".to_owned(),
            kind: NodeKind::SolidFeature,
            inputs: vec![NodeId(1)],
            anchors: Vec::new(),
            payload: NodePayload::BoxSolid {
                origin: [0.0, 0.0, 0.0],
                size: [2.0, 3.0, 0.5],
            },
            content_hash: ContentHash::ZERO,
        })?;
        graph.upsert_node(PigNode {
            id: NodeId(3),
            guid: ElementGuid::from_seed(b"cyl-3"),
            name: "column".to_owned(),
            kind: NodeKind::SolidFeature,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::CylinderSolid {
                origin: [0.0, 0.0, 0.0],
                axis: [0.0, 0.0, 1.0],
                radius: 0.5,
                height: 4.0,
            },
            content_hash: ContentHash::ZERO,
        })?;

        let mut cache = CadrGeometryCache::new();
        let eval_first = cache.eval_dirty(&graph)?;
        assert_eq!(eval_first, vec![(NodeId(2), false), (NodeId(3), false)]);
        assert_eq!(cache.misses(), 2);
        assert_eq!(cache.hits(), 0);

        let box_hash = graph
            .get(NodeId(2))
            .ok_or(PigError::NodeNotFound(NodeId(2)))?
            .content_hash;
        let cached_box = cache
            .get(box_hash)
            .ok_or(PigError::NodeNotFound(NodeId(2)))?;
        assert!((cached_box.report.volume - 3.0).abs() < 1e-12);

        let cyl_hash = graph
            .get(NodeId(3))
            .ok_or(PigError::NodeNotFound(NodeId(3)))?
            .content_hash;
        let cached_cyl = cache
            .get(cyl_hash)
            .ok_or(PigError::NodeNotFound(NodeId(3)))?;
        assert!((cached_cyl.report.volume - PI * 0.25 * 4.0).abs() < 1e-11);

        // Second evaluation of unchanged dirty nodes must hit the cache without rebuilding.
        let eval_second = cache.eval_dirty(&graph)?;
        assert_eq!(eval_second, vec![(NodeId(2), true), (NodeId(3), true)]);
        assert_eq!(cache.misses(), 2);
        assert_eq!(cache.hits(), 2);

        // Mutating upstream parameter invalidates downstream box ContentHash -> cache miss.
        graph.clear_dirty();
        graph.set_payload(
            NodeId(1),
            NodePayload::ScalarParam {
                value: 2.5,
                unit: "m".to_owned(),
            },
        )?;
        let eval_third = cache.eval_dirty(&graph)?;
        assert_eq!(eval_third, vec![(NodeId(2), false)]);
        assert_eq!(cache.misses(), 3);
        assert_eq!(cache.hits(), 2);
        Ok(())
    }
}
