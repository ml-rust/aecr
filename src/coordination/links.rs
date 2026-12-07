//! Multi-discipline linked models, shared-coordinate AABB extraction, and ambiguous-ID reload matching.

use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::PI;
use std::fmt;

use aecr_arch::{RoofProfile, RoofSpec, SlabSpec, StairSpec, WallSpec};
use aecr_pig::physics::resolve_node_position;
use aecr_pig::physics::schema::{PigPhysicsSpec, StructuralSectionSpec};
use aecr_pig::{
    DatumAnchor, ElementGuid, NodeId, NodeKind, NodePayload, PigNode, PigSnapshot,
    SharedCoordinates, parse_physics_spec,
};
use serde::{Deserialize, Serialize};

use crate::ifc::{IfcImportConfig, import_ifc_bytes};

use super::error::CoordinationError;

const IDENTITY_MAT4: [f64; 16] = [
    1.0, 0.0, 0.0, 0.0, //
    0.0, 1.0, 0.0, 0.0, //
    0.0, 0.0, 1.0, 0.0, //
    0.0, 0.0, 0.0, 1.0,
];

const MM_TO_M: f64 = 0.001;
const MIN_EXTENT_M: f64 = 1e-9;

/// Engineering discipline classification for a linked federated model.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum DisciplineTag {
    /// Architectural envelope, partitions, slabs, stairs, and roofs.
    Architecture,
    /// Structural framing, columns, beams, foundations, and shear walls.
    Structure,
    /// Heating, ventilation, and air conditioning (HVAC) ductwork and equipment.
    Mechanical,
    /// Electrical conduits, cable trays, switchgear, and lighting.
    Electrical,
    /// Domestic water, sanitary drainage, and process piping.
    Plumbing,
    /// Fire protection sprinklers, risers, and suppression mains.
    Fire,
    /// Civil site grading, alignments, utilities, and earthworks.
    Civil,
    /// Custom or project-specific discipline tag.
    Other(String),
}

impl fmt::Display for DisciplineTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Architecture => f.write_str("Architecture"),
            Self::Structure => f.write_str("Structure"),
            Self::Mechanical => f.write_str("Mechanical"),
            Self::Electrical => f.write_str("Electrical"),
            Self::Plumbing => f.write_str("Plumbing"),
            Self::Fire => f.write_str("Fire"),
            Self::Civil => f.write_str("Civil"),
            Self::Other(label) => f.write_str(label),
        }
    }
}

/// Oriented 3D bounding box (OBB) in host-world meters.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct OrientedBox {
    /// Box center `[x, y, z]` in host-world meters.
    pub center: [f64; 3],
    /// Orthonormal right-handed local axes `[ux, uy, uz]` in host-world coordinates.
    pub axes: [[f64; 3]; 3],
    /// Half-extents `[hx, hy, hz]` along each local axis in meters (`>= 0.0`).
    pub half_extents: [f64; 3],
}

impl OrientedBox {
    /// Constructs an axis-aligned [`OrientedBox`] from `[min, max]` bounds.
    #[must_use]
    pub fn from_aabb(min: [f64; 3], max: [f64; 3]) -> Self {
        Self {
            center: [
                0.5 * (min[0] + max[0]),
                0.5 * (min[1] + max[1]),
                0.5 * (min[2] + max[2]),
            ],
            axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            half_extents: [
                (0.5 * (max[0] - min[0])).max(0.0),
                (0.5 * (max[1] - min[1])).max(0.0),
                (0.5 * (max[2] - min[2])).max(0.0),
            ],
        }
    }

    /// Constructs and validates an [`OrientedBox`], orthonormalizing the local frame.
    pub fn new(
        center: [f64; 3],
        axes: [[f64; 3]; 3],
        half_extents: [f64; 3],
    ) -> Result<Self, CoordinationError> {
        if !center.iter().all(|v| v.is_finite())
            || !half_extents.iter().all(|v| v.is_finite() && *v >= 0.0)
        {
            return Err(CoordinationError::InvalidModel(
                "OrientedBox center and half_extents must be finite and non-negative".to_owned(),
            ));
        }
        let u0 = normalize3(axes[0]).ok_or_else(|| {
            CoordinationError::InvalidModel("OrientedBox axis 0 is degenerate".to_owned())
        })?;
        let raw_1 = [
            axes[1][0] - dot3(axes[1], u0) * u0[0],
            axes[1][1] - dot3(axes[1], u0) * u0[1],
            axes[1][2] - dot3(axes[1], u0) * u0[2],
        ];
        let u1 = normalize3(raw_1).ok_or_else(|| {
            CoordinationError::InvalidModel("OrientedBox axis 1 is degenerate".to_owned())
        })?;
        let u2_cand = cross3(u0, u1);
        let u2 = if dot3(u2_cand, axes[2]) < 0.0 {
            [-u2_cand[0], -u2_cand[1], -u2_cand[2]]
        } else {
            u2_cand
        };
        Ok(Self {
            center,
            axes: [u0, u1, u2],
            half_extents,
        })
    }

    /// Computes the tight host-world axis-aligned bounding box enclosing this OBB.
    #[must_use]
    pub fn world_aabb(&self) -> ([f64; 3], [f64; 3]) {
        let mut min = [0.0; 3];
        let mut max = [0.0; 3];
        for k in 0..3 {
            let ext = self.half_extents[0] * self.axes[0][k].abs()
                + self.half_extents[1] * self.axes[1][k].abs()
                + self.half_extents[2] * self.axes[2][k].abs();
            min[k] = self.center[k] - ext;
            max[k] = self.center[k] + ext;
        }
        (min, max)
    }

    /// Returns the 8 corner vertices of this OBB in host-world meters.
    #[must_use]
    pub fn corners(&self) -> [[f64; 3]; 8] {
        let mut out = [[0.0; 3]; 8];
        let mut idx = 0_usize;
        for sx in [-self.half_extents[0], self.half_extents[0]] {
            for sy in [-self.half_extents[1], self.half_extents[1]] {
                for sz in [-self.half_extents[2], self.half_extents[2]] {
                    out[idx] = [
                        self.center[0]
                            + self.axes[0][0] * sx
                            + self.axes[1][0] * sy
                            + self.axes[2][0] * sz,
                        self.center[1]
                            + self.axes[0][1] * sx
                            + self.axes[1][1] * sy
                            + self.axes[2][1] * sz,
                        self.center[2]
                            + self.axes[0][2] * sx
                            + self.axes[1][2] * sy
                            + self.axes[2][2] * sz,
                    ];
                    idx += 1;
                }
            }
        }
        out
    }

    /// Returns the closest point on or inside this OBB to world point `p`.
    #[must_use]
    pub fn closest_point(&self, p: [f64; 3]) -> [f64; 3] {
        let d = [
            p[0] - self.center[0],
            p[1] - self.center[1],
            p[2] - self.center[2],
        ];
        let mut q = self.center;
        for k in 0..3 {
            let dist = dot3(d, self.axes[k]).clamp(-self.half_extents[k], self.half_extents[k]);
            q[0] += dist * self.axes[k][0];
            q[1] += dist * self.axes[k][1];
            q[2] += dist * self.axes[k][2];
        }
        q
    }
}

/// Finite right circular cylinder in host-world meters (pipes, conduits, round columns).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Cylinder {
    /// Base center `[x, y, z]` in host-world meters.
    pub p0: [f64; 3],
    /// Top center `[x, y, z]` in host-world meters.
    pub p1: [f64; 3],
    /// Outer cylinder radius in meters (`>= 0.0`).
    pub radius: f64,
}

impl Cylinder {
    /// Constructs and validates a finite circular cylinder between `p0` and `p1`.
    pub fn new(p0: [f64; 3], p1: [f64; 3], radius: f64) -> Result<Self, CoordinationError> {
        if !p0.iter().all(|v| v.is_finite())
            || !p1.iter().all(|v| v.is_finite())
            || !radius.is_finite()
            || radius < 0.0
        {
            return Err(CoordinationError::InvalidModel(
                "Cylinder endpoints and radius must be finite and non-negative".to_owned(),
            ));
        }
        Ok(Self { p0, p1, radius })
    }

    /// Returns `(unit_axis, length_m)` along `p0 -> p1` (falling back to `+Z` for zero length).
    #[must_use]
    pub fn axis_and_length(&self) -> ([f64; 3], f64) {
        let d = [
            self.p1[0] - self.p0[0],
            self.p1[1] - self.p0[1],
            self.p1[2] - self.p0[2],
        ];
        let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
        if !len.is_finite() || len <= 1e-12 {
            ([0.0, 0.0, 1.0], 0.0)
        } else {
            ([d[0] / len, d[1] / len, d[2] / len], len)
        }
    }

    /// Returns the geometric midpoint between `p0` and `p1`.
    #[must_use]
    pub fn centroid(&self) -> [f64; 3] {
        [
            0.5 * (self.p0[0] + self.p1[0]),
            0.5 * (self.p0[1] + self.p1[1]),
            0.5 * (self.p0[2] + self.p1[2]),
        ]
    }

    /// Returns the tight host-world axis-aligned bounding box enclosing this cylinder.
    #[must_use]
    pub fn world_aabb(&self) -> ([f64; 3], [f64; 3]) {
        let (u, _) = self.axis_and_length();
        let mut min = [0.0; 3];
        let mut max = [0.0; 3];
        for k in 0..3 {
            let radial = self.radius * (1.0 - u[k] * u[k]).max(0.0).sqrt();
            min[k] = self.p0[k].min(self.p1[k]) - radial;
            max[k] = self.p0[k].max(self.p1[k]) + radial;
        }
        (min, max)
    }

    /// Returns the enclosed cylinder volume in cubic meters (`m^3`).
    #[must_use]
    pub fn volume_m3(&self) -> f64 {
        let (_, len) = self.axis_and_length();
        (PI * self.radius * self.radius * len).max(0.0)
    }
}

/// Optional exact 3D narrow-phase geometry stored alongside the coarse `world_aabb`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum NarrowGeometry {
    /// Oriented bounding box (rotated structural beams, walls, boxes).
    OrientedBox(OrientedBox),
    /// Finite right circular cylinder (MEP pipes, conduits, round columns).
    Cylinder(Cylinder),
    /// Triangle mesh soup in host-world meters (roofs, stairs, faceted solids).
    Triangles(Vec<[[f64; 3]; 3]>),
}

impl NarrowGeometry {
    /// Computes the tight host-world axis-aligned bounding box enclosing this geometry.
    #[must_use]
    pub fn world_aabb(&self) -> ([f64; 3], [f64; 3]) {
        match self {
            Self::OrientedBox(obb) => obb.world_aabb(),
            Self::Cylinder(cyl) => cyl.world_aabb(),
            Self::Triangles(tris) => {
                if tris.is_empty() {
                    return ([0.0; 3], [0.0; 3]);
                }
                let mut min = [f64::INFINITY; 3];
                let mut max = [f64::NEG_INFINITY; 3];
                for tri in tris {
                    for p in tri {
                        for k in 0..3 {
                            min[k] = min[k].min(p[k]);
                            max[k] = max[k].max(p[k]);
                        }
                    }
                }
                (min, max)
            }
        }
    }

    /// Computes a representative host-world centroid in meters.
    #[must_use]
    pub fn centroid(&self) -> [f64; 3] {
        match self {
            Self::OrientedBox(obb) => obb.center,
            Self::Cylinder(cyl) => cyl.centroid(),
            Self::Triangles(tris) => {
                if tris.is_empty() {
                    return [0.0; 3];
                }
                let mut sum = [0.0; 3];
                let mut count = 0.0_f64;
                for tri in tris {
                    for p in tri {
                        sum[0] += p[0];
                        sum[1] += p[1];
                        sum[2] += p[2];
                        count += 1.0;
                    }
                }
                [sum[0] / count, sum[1] / count, sum[2] / count]
            }
        }
    }
}

/// Host-coordinate geometric proxy for a single element in a [`LinkedModel`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkedElement {
    /// Persistent 22-character buildingSMART IFC GlobalId.
    pub guid: ElementGuid,
    /// Human-readable element name.
    pub name: String,
    /// Semantic PIG node category.
    pub kind: NodeKind,
    /// Optional domain category label (for example, `"Wall"`, `"Beam"`, `"Pipe"`, `"Duct"`).
    #[serde(default)]
    pub category: Option<String>,
    /// Optional storey or datum level label (for example, `"Level 01"`).
    #[serde(default)]
    pub level: Option<String>,
    /// Minimum corner `[x, y, z]` of the host-world axis-aligned bounding box in meters.
    pub aabb_min: [f64; 3],
    /// Maximum corner `[x, y, z]` of the host-world axis-aligned bounding box in meters.
    pub aabb_max: [f64; 3],
    /// Evaluated solid volume in cubic meters (`m^3`).
    pub volume_m3: f64,
    /// Host-world geometric centroid `[x, y, z]` in meters.
    pub centroid: [f64; 3],
    /// Optional exact 3D narrow-phase geometry used to prevent false-positive AABB clashes.
    #[serde(default)]
    pub narrow_geometry: Option<NarrowGeometry>,
}

impl LinkedElement {
    /// Builds a [`LinkedElement`] whose `aabb_min`, `aabb_max`, and `centroid` are derived
    /// directly from `narrow`.
    #[must_use]
    pub fn from_narrow_geometry(
        guid: ElementGuid,
        name: impl Into<String>,
        kind: NodeKind,
        category: Option<String>,
        level: Option<String>,
        volume_m3: f64,
        narrow: NarrowGeometry,
    ) -> Self {
        let (aabb_min, aabb_max) = narrow.world_aabb();
        let centroid = narrow.centroid();
        Self {
            guid,
            name: name.into(),
            kind,
            category,
            level,
            aabb_min,
            aabb_max,
            volume_m3,
            centroid,
            narrow_geometry: Some(narrow),
        }
    }
}

/// Federated discipline model snapshot transformed into host project coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkedModel {
    /// Stable link identifier within the coordination federation (for example, `"LINK-STRUCT"`).
    pub id: String,
    /// Human-readable model title.
    pub name: String,
    /// Engineering discipline owning this model.
    pub discipline: DisciplineTag,
    /// Monotonic link revision number supplied by the coordination workflow.
    pub revision: u32,
    /// Shared coordinate definition of this linked model relative to the project survey frame.
    pub shared_coords: SharedCoordinates,
    /// Physical elements extracted into host project coordinates.
    pub elements: Vec<LinkedElement>,
}

impl LinkedModel {
    /// Extracts a [`LinkedModel`] from a [`PigSnapshot`], transforming elements from
    /// `snapshot.bim_context.shared_coords` into `host_coords`.
    pub fn from_pig_snapshot(
        id: impl Into<String>,
        name: impl Into<String>,
        discipline: DisciplineTag,
        revision: u32,
        snapshot: &PigSnapshot,
        host_coords: &SharedCoordinates,
    ) -> Result<Self, CoordinationError> {
        Self::from_pig_snapshot_with_coords(
            id,
            name,
            discipline,
            revision,
            snapshot,
            snapshot.bim_context.shared_coords,
            host_coords,
        )
    }

    /// Extracts a [`LinkedModel`] from a [`PigSnapshot`] using explicit `link_coords`
    /// transformed into `host_coords`.
    pub fn from_pig_snapshot_with_coords(
        id: impl Into<String>,
        name: impl Into<String>,
        discipline: DisciplineTag,
        revision: u32,
        snapshot: &PigSnapshot,
        link_coords: SharedCoordinates,
        host_coords: &SharedCoordinates,
    ) -> Result<Self, CoordinationError> {
        let id_str = id.into();
        if id_str.trim().is_empty() {
            return Err(CoordinationError::InvalidModel(
                "linked model id must not be empty".to_owned(),
            ));
        }
        link_coords.validate()?;
        host_coords.validate()?;

        let placements = eval_snapshot_placements(snapshot)?;
        let mut elements = Vec::new();

        for node in snapshot.nodes.values() {
            if matches!(
                node.kind,
                NodeKind::Datum
                    | NodeKind::Parameter
                    | NodeKind::SketchConstraint
                    | NodeKind::Space
            ) {
                continue;
            }
            if let Some(elem) =
                extract_linked_element(snapshot, node, &placements, &link_coords, host_coords)?
            {
                elements.push(elem);
            }
        }

        Ok(Self {
            id: id_str,
            name: name.into(),
            discipline,
            revision,
            shared_coords: link_coords,
            elements,
        })
    }

    /// Imports an IFC4 / IFC4.3 STEP byte slice via [`import_ifc_bytes`] and builds a
    /// [`LinkedModel`] transformed from `link_coords` into `host_coords`.
    #[allow(clippy::too_many_arguments)]
    pub fn from_ifc_bytes(
        id: impl Into<String>,
        name: impl Into<String>,
        discipline: DisciplineTag,
        revision: u32,
        ifc_bytes: &[u8],
        import_cfg: &IfcImportConfig,
        link_coords: SharedCoordinates,
        host_coords: &SharedCoordinates,
    ) -> Result<Self, CoordinationError> {
        let (graph, _report) = import_ifc_bytes(ifc_bytes, import_cfg)?;
        let snapshot = graph.snapshot();
        Self::from_pig_snapshot_with_coords(
            id,
            name,
            discipline,
            revision,
            &snapshot,
            link_coords,
            host_coords,
        )
    }
}

/// Thresholds governing geometric fallback matching when an external exporter mutates `GlobalId`s.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ReloadMatchConfig {
    /// Maximum allowed Euclidean distance between old and new centroids in meters (`0.15 m`).
    pub max_centroid_dist_m: f64,
    /// Maximum allowed relative volume difference `|v1 - v2| / max(v1, v2)` (`0.05`).
    pub max_volume_rel_diff: f64,
    /// Minimum required 3D axis-aligned bounding box Intersection-over-Union (`0.70`).
    pub min_aabb_iou: f64,
}

impl Default for ReloadMatchConfig {
    fn default() -> Self {
        Self {
            max_centroid_dist_m: 0.15,
            max_volume_rel_diff: 0.05,
            min_aabb_iou: 0.70,
        }
    }
}

/// Unambiguous geometric remap linking a previous `ElementGuid` to a mutated `ElementGuid`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeometricRemap {
    /// Previous revision's IFC GlobalId.
    pub old_guid: ElementGuid,
    /// Revised model's replacement IFC GlobalId.
    pub new_guid: ElementGuid,
    /// 3D AABB Intersection-over-Union score (`0.0..=1.0`).
    pub iou: f64,
    /// Euclidean distance between centroids in meters.
    pub centroid_dist_m: f64,
}

/// Flagged reload ambiguity where two or more candidates satisfy geometric matching thresholds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AmbiguousMatch {
    /// Previous revision's IFC GlobalId that could not be uniquely remapped.
    pub old_guid: ElementGuid,
    /// Qualifying candidate GlobalIds in the revised model awaiting explicit disambiguation.
    pub candidate_guids: Vec<ElementGuid>,
}

/// Summary report produced by [`reload_link_with_matching`] across two revisions of a link.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ReloadReport {
    /// Number of elements matched directly by identical `ElementGuid`.
    pub exact_matches: usize,
    /// Unambiguous geometric remaps for elements whose exporter mutated `ElementGuid`.
    pub geometric_remaps: Vec<GeometricRemap>,
    /// Elements with multiple qualifying candidates or competing ties (never silently guessed).
    pub ambiguous_matches: Vec<AmbiguousMatch>,
    /// Newly introduced elements in `revised` with no exact, remapped, or ambiguous match.
    pub added_guids: Vec<ElementGuid>,
    /// Removed elements from `previous` with no exact, remapped, or ambiguous match.
    pub removed_guids: Vec<ElementGuid>,
}

impl ReloadReport {
    /// Builds a `BTreeMap<old_guid, new_guid>` from all unambiguous [`Self::geometric_remaps`].
    pub fn remap_map(&self) -> BTreeMap<ElementGuid, ElementGuid> {
        self.geometric_remaps
            .iter()
            .map(|r| (r.old_guid.clone(), r.new_guid.clone()))
            .collect()
    }
}

/// Reconciles element identity between `previous` and `revised` link revisions.
///
/// Exact [`ElementGuid`] matches are paired first. Remaining unmatched elements are matched by
/// identical [`NodeKind`], centroid proximity, relative volume difference, and 3D AABB IoU under
/// `cfg`. Whenever two or more new elements qualify for the same old element, or two or more old
/// elements compete for the same new element, the conflict is reported in
/// [`ReloadReport::ambiguous_matches`] rather than silently guessed.
pub fn reload_link_with_matching(
    previous: &LinkedModel,
    revised: &LinkedModel,
    cfg: &ReloadMatchConfig,
) -> ReloadReport {
    let prev_by_guid: BTreeMap<&ElementGuid, &LinkedElement> =
        previous.elements.iter().map(|e| (&e.guid, e)).collect();
    let rev_by_guid: BTreeMap<&ElementGuid, &LinkedElement> =
        revised.elements.iter().map(|e| (&e.guid, e)).collect();

    let mut exact_matches = 0_usize;
    let mut unmatched_old: Vec<&LinkedElement> = Vec::new();
    for (&guid, &elem) in &prev_by_guid {
        if rev_by_guid.contains_key(guid) {
            exact_matches += 1;
        } else {
            unmatched_old.push(elem);
        }
    }

    let mut unmatched_new: Vec<&LinkedElement> = Vec::new();
    for (&guid, &elem) in &rev_by_guid {
        if !prev_by_guid.contains_key(guid) {
            unmatched_new.push(elem);
        }
    }

    // Collect all qualifying (new_idx, iou, centroid_dist) candidates per old_idx.
    let mut old_candidates: Vec<Vec<(usize, f64, f64)>> = vec![Vec::new(); unmatched_old.len()];
    let mut new_claimants: Vec<Vec<usize>> = vec![Vec::new(); unmatched_new.len()];

    for (old_idx, (old_cands, old_elem)) in
        old_candidates.iter_mut().zip(&unmatched_old).enumerate()
    {
        for (new_idx, (claimants_slot, new_elem)) in
            new_claimants.iter_mut().zip(&unmatched_new).enumerate()
        {
            if let Some((iou, dist)) = geometric_match_score(old_elem, new_elem, cfg) {
                old_cands.push((new_idx, iou, dist));
                claimants_slot.push(old_idx);
            }
        }
    }

    let mut geometric_remaps = Vec::new();
    let mut ambiguous_matches = Vec::new();
    let mut removed_guids = Vec::new();
    let mut claimed_new: BTreeSet<usize> = BTreeSet::new();

    for (cands, old_elem) in old_candidates.iter().zip(&unmatched_old) {
        match cands.as_slice() {
            [] => {
                removed_guids.push(old_elem.guid.clone());
            }
            &[(new_idx, iou, centroid_dist_m)] => {
                let (Some(claimants), Some(new_elem)) =
                    (new_claimants.get(new_idx), unmatched_new.get(new_idx))
                else {
                    continue;
                };
                claimed_new.insert(new_idx);
                if claimants.len() == 1 {
                    geometric_remaps.push(GeometricRemap {
                        old_guid: old_elem.guid.clone(),
                        new_guid: new_elem.guid.clone(),
                        iou,
                        centroid_dist_m,
                    });
                } else {
                    ambiguous_matches.push(AmbiguousMatch {
                        old_guid: old_elem.guid.clone(),
                        candidate_guids: vec![new_elem.guid.clone()],
                    });
                }
            }
            many => {
                let mut candidate_guids = Vec::with_capacity(many.len());
                for &(new_idx, _, _) in many {
                    claimed_new.insert(new_idx);
                    if let Some(new_elem) = unmatched_new.get(new_idx) {
                        candidate_guids.push(new_elem.guid.clone());
                    }
                }
                candidate_guids.sort();
                ambiguous_matches.push(AmbiguousMatch {
                    old_guid: old_elem.guid.clone(),
                    candidate_guids,
                });
            }
        }
    }

    let mut added_guids = Vec::new();
    for (new_idx, new_elem) in unmatched_new.iter().enumerate() {
        if !claimed_new.contains(&new_idx) {
            added_guids.push(new_elem.guid.clone());
        }
    }

    ReloadReport {
        exact_matches,
        geometric_remaps,
        ambiguous_matches,
        added_guids,
        removed_guids,
    }
}

fn geometric_match_score(
    old_elem: &LinkedElement,
    new_elem: &LinkedElement,
    cfg: &ReloadMatchConfig,
) -> Option<(f64, f64)> {
    if old_elem.kind != new_elem.kind {
        return None;
    }
    let dist = point_dist(old_elem.centroid, new_elem.centroid);
    if !dist.is_finite() || dist > cfg.max_centroid_dist_m {
        return None;
    }
    let max_vol = old_elem.volume_m3.max(new_elem.volume_m3);
    let vol_rel_diff = if max_vol > 1e-12 {
        (old_elem.volume_m3 - new_elem.volume_m3).abs() / max_vol
    } else {
        0.0
    };
    if !vol_rel_diff.is_finite() || vol_rel_diff > cfg.max_volume_rel_diff {
        return None;
    }
    let iou = aabb_iou(
        old_elem.aabb_min,
        old_elem.aabb_max,
        new_elem.aabb_min,
        new_elem.aabb_max,
    );
    if !iou.is_finite() || iou < cfg.min_aabb_iou {
        return None;
    }
    Some((iou, dist))
}

fn point_dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn aabb_iou(a_min: [f64; 3], a_max: [f64; 3], b_min: [f64; 3], b_max: [f64; 3]) -> f64 {
    let ix = (a_max[0].min(b_max[0]) - a_min[0].max(b_min[0])).max(0.0);
    let iy = (a_max[1].min(b_max[1]) - a_min[1].max(b_min[1])).max(0.0);
    let iz = (a_max[2].min(b_max[2]) - a_min[2].max(b_min[2])).max(0.0);
    let inter = ix * iy * iz;
    let vol_a = aabb_volume(a_min, a_max);
    let vol_b = aabb_volume(b_min, b_max);
    let union = vol_a + vol_b - inter;
    if union <= 1e-15 {
        return 0.0;
    }
    (inter / union).clamp(0.0, 1.0)
}

fn aabb_volume(min: [f64; 3], max: [f64; 3]) -> f64 {
    ((max[0] - min[0]).max(0.0)) * ((max[1] - min[1]).max(0.0)) * ((max[2] - min[2]).max(0.0))
}

fn link_to_host_point(
    pt_link: [f64; 3],
    link_coords: &SharedCoordinates,
    host_coords: &SharedCoordinates,
) -> [f64; 3] {
    let survey = link_coords.project_to_survey(pt_link);
    host_coords.survey_to_project(survey)
}

fn link_to_host_dir(
    dir_link: [f64; 3],
    link_coords: &SharedCoordinates,
    host_coords: &SharedCoordinates,
) -> [f64; 3] {
    let p0 = link_to_host_point([0.0, 0.0, 0.0], link_coords, host_coords);
    let p1 = link_to_host_point(dir_link, link_coords, host_coords);
    [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]]
}

fn extract_node_level(snapshot: &PigSnapshot, node: &PigNode) -> Option<String> {
    for anchor in &node.anchors {
        if let DatumAnchor::LevelDatum { level_id, .. } = anchor
            && let Some(lvl) = snapshot.nodes.get(level_id)
        {
            if let NodePayload::Level { name, .. } = &lvl.payload {
                return Some(name.clone());
            }
            return Some(lvl.name.clone());
        }
    }
    for input_id in &node.inputs {
        if let Some(lvl) = snapshot.nodes.get(input_id)
            && let NodePayload::Level { name, .. } = &lvl.payload
        {
            return Some(name.clone());
        }
    }
    if let NodePayload::CustomJson(val) = &node.payload
        && let Some(lvl) = val.get("level").and_then(|v| v.as_str())
        && !lvl.trim().is_empty()
    {
        return Some(lvl.to_owned());
    }
    None
}

fn extract_box_obb(
    mat: [f64; 16],
    size: [f64; 3],
    centroid: [f64; 3],
    link_coords: &SharedCoordinates,
    host_coords: &SharedCoordinates,
) -> Option<NarrowGeometry> {
    let raw_axes = [
        link_to_host_dir(
            transform_vec3(mat, [1.0, 0.0, 0.0]),
            link_coords,
            host_coords,
        ),
        link_to_host_dir(
            transform_vec3(mat, [0.0, 1.0, 0.0]),
            link_coords,
            host_coords,
        ),
        link_to_host_dir(
            transform_vec3(mat, [0.0, 0.0, 1.0]),
            link_coords,
            host_coords,
        ),
    ];
    let mut unit_axes = [[0.0; 3]; 3];
    let mut scales = [0.0; 3];
    for k in 0..3 {
        let len = dot3(raw_axes[k], raw_axes[k]).sqrt();
        if !len.is_finite() || len <= 1e-12 {
            return None;
        }
        scales[k] = len;
        unit_axes[k] = [
            raw_axes[k][0] / len,
            raw_axes[k][1] / len,
            raw_axes[k][2] / len,
        ];
    }
    if dot3(unit_axes[0], unit_axes[1]).abs() > 1e-6
        || dot3(unit_axes[1], unit_axes[2]).abs() > 1e-6
        || dot3(unit_axes[2], unit_axes[0]).abs() > 1e-6
    {
        return None;
    }
    let half_extents = [
        0.5 * size[0].abs() * scales[0],
        0.5 * size[1].abs() * scales[1],
        0.5 * size[2].abs() * scales[2],
    ];
    OrientedBox::new(centroid, unit_axes, half_extents)
        .ok()
        .map(NarrowGeometry::OrientedBox)
}

fn extract_linked_element(
    snapshot: &PigSnapshot,
    node: &PigNode,
    placements: &BTreeMap<NodeId, [f64; 16]>,
    link_coords: &SharedCoordinates,
    host_coords: &SharedCoordinates,
) -> Result<Option<LinkedElement>, CoordinationError> {
    let level = extract_node_level(snapshot, node);
    match &node.payload {
        NodePayload::BoxSolid { origin, size } => {
            let mat = node_world_mat(node, placements);
            let mut acc = AabbAccum::new();
            for sx in [0.0, size[0]] {
                for sy in [0.0, size[1]] {
                    for sz in [0.0, size[2]] {
                        let local = [origin[0] + sx, origin[1] + sy, origin[2] + sz];
                        let placed = transform_point3(mat, local);
                        acc.include(link_to_host_point(placed, link_coords, host_coords));
                    }
                }
            }
            let (aabb_min, aabb_max) = acc.finish()?;
            let local_mid = [
                origin[0] + 0.5 * size[0],
                origin[1] + 0.5 * size[1],
                origin[2] + 0.5 * size[2],
            ];
            let centroid =
                link_to_host_point(transform_point3(mat, local_mid), link_coords, host_coords);
            let volume_m3 = (size[0] * size[1] * size[2]).max(0.0);
            let narrow_geometry = extract_box_obb(mat, *size, centroid, link_coords, host_coords);
            Ok(Some(LinkedElement {
                guid: node.guid.clone(),
                name: node.name.clone(),
                kind: node.kind,
                category: None,
                level,
                aabb_min,
                aabb_max,
                volume_m3,
                centroid,
                narrow_geometry,
            }))
        }
        NodePayload::CylinderSolid {
            origin,
            axis,
            radius,
            height,
        } => {
            let mat = node_world_mat(node, placements);
            let u_local = normalize3(*axis).ok_or_else(|| {
                CoordinationError::InvalidModel(format!(
                    "CylinderSolid node {} has zero axis",
                    node.id
                ))
            })?;
            let p0_local = *origin;
            let p1_local = [
                origin[0] + u_local[0] * *height,
                origin[1] + u_local[1] * *height,
                origin[2] + u_local[2] * *height,
            ];
            let p0_host =
                link_to_host_point(transform_point3(mat, p0_local), link_coords, host_coords);
            let p1_host =
                link_to_host_point(transform_point3(mat, p1_local), link_coords, host_coords);
            let u_placed = transform_vec3(mat, u_local);
            let u_host = normalize3(link_to_host_dir(u_placed, link_coords, host_coords))
                .ok_or_else(|| {
                    CoordinationError::InvalidModel(format!(
                        "CylinderSolid node {} has degenerate transformed axis",
                        node.id
                    ))
                })?;
            let r = radius.abs();
            let mut aabb_min = [0.0; 3];
            let mut aabb_max = [0.0; 3];
            for k in 0..3 {
                let radial = r * (1.0 - u_host[k] * u_host[k]).max(0.0).sqrt();
                aabb_min[k] = p0_host[k].min(p1_host[k]) - radial;
                aabb_max[k] = p0_host[k].max(p1_host[k]) + radial;
            }
            let centroid = [
                0.5 * (p0_host[0] + p1_host[0]),
                0.5 * (p0_host[1] + p1_host[1]),
                0.5 * (p0_host[2] + p1_host[2]),
            ];
            let volume_m3 = (PI * r * r * height.abs()).max(0.0);
            let narrow_geometry = Some(NarrowGeometry::Cylinder(Cylinder {
                p0: p0_host,
                p1: p1_host,
                radius: r,
            }));
            Ok(Some(LinkedElement {
                guid: node.guid.clone(),
                name: node.name.clone(),
                kind: node.kind,
                category: None,
                level,
                aabb_min,
                aabb_max,
                volume_m3,
                centroid,
                narrow_geometry,
            }))
        }
        NodePayload::CustomJson(val) => {
            extract_custom_json_element(snapshot, node, val, level, link_coords, host_coords)
        }
        NodePayload::DatumPlane { .. }
        | NodePayload::GridAxis { .. }
        | NodePayload::Level { .. }
        | NodePayload::ScalarParam { .. }
        | NodePayload::Placement { .. }
        | NodePayload::CustomMsgPack(_) => Ok(None),
    }
}

fn extract_custom_json_element(
    snapshot: &PigSnapshot,
    node: &PigNode,
    val: &serde_json::Value,
    level: Option<String>,
    link_coords: &SharedCoordinates,
    host_coords: &SharedCoordinates,
) -> Result<Option<LinkedElement>, CoordinationError> {
    if let Some(physics) = parse_physics_spec(node)? {
        return extract_physics_member(snapshot, node, &physics, level, link_coords, host_coords);
    }

    let Some(obj) = val.as_object() else {
        return Ok(None);
    };

    if obj.contains_key("assembly") && obj.contains_key("openings") {
        let wall = WallSpec::deserialize(val).map_err(|err| {
            CoordinationError::InvalidModel(format!("invalid WallSpec on node {}: {err}", node.id))
        })?;
        return Ok(Some(wall_to_linked_element(
            node,
            &wall,
            level,
            link_coords,
            host_coords,
        )?));
    }

    if obj.contains_key("boundary_2d") && obj.contains_key("voids") {
        let slab = SlabSpec::deserialize(val).map_err(|err| {
            CoordinationError::InvalidModel(format!("invalid SlabSpec on node {}: {err}", node.id))
        })?;
        return Ok(Some(slab_to_linked_element(
            node,
            &slab,
            level,
            link_coords,
            host_coords,
        )?));
    }

    if obj.contains_key("eave_elevation_m") && obj.contains_key("profile") {
        let roof = RoofSpec::deserialize(val).map_err(|err| {
            CoordinationError::InvalidModel(format!("invalid RoofSpec on node {}: {err}", node.id))
        })?;
        return Ok(Some(roof_to_linked_element(
            node,
            &roof,
            level,
            link_coords,
            host_coords,
        )?));
    }

    if obj.contains_key("flights") && obj.contains_key("landings") {
        let stair = StairSpec::deserialize(val).map_err(|err| {
            CoordinationError::InvalidModel(format!("invalid StairSpec on node {}: {err}", node.id))
        })?;
        return Ok(Some(stair_to_linked_element(
            node,
            &stair,
            level,
            link_coords,
            host_coords,
        )?));
    }

    Ok(None)
}

fn wall_to_linked_element(
    node: &PigNode,
    wall: &WallSpec,
    level: Option<String>,
    link_coords: &SharedCoordinates,
    host_coords: &SharedCoordinates,
) -> Result<LinkedElement, CoordinationError> {
    let dx = wall.end[0] - wall.start[0];
    let dy = wall.end[1] - wall.start[1];
    let len = dx.hypot(dy);
    if !len.is_finite() || len <= MIN_EXTENT_M {
        return Err(CoordinationError::InvalidModel(format!(
            "WallSpec '{}' has degenerate length",
            wall.id
        )));
    }
    let thick = wall.assembly.total_thickness_m();
    let nx = -dy / len;
    let ny = dx / len;
    let half_t = 0.5 * thick;
    let z0 = wall.base_elevation_m;
    let z1 = wall.base_elevation_m + wall.height_m;

    let plan_corners = [
        [wall.start[0] - nx * half_t, wall.start[1] - ny * half_t],
        [wall.start[0] + nx * half_t, wall.start[1] + ny * half_t],
        [wall.end[0] + nx * half_t, wall.end[1] + ny * half_t],
        [wall.end[0] - nx * half_t, wall.end[1] - ny * half_t],
    ];
    let mut acc = AabbAccum::new();
    for [x, y] in plan_corners {
        acc.include(link_to_host_point([x, y, z0], link_coords, host_coords));
        acc.include(link_to_host_point([x, y, z1], link_coords, host_coords));
    }
    let (aabb_min, aabb_max) = acc.finish()?;

    let opening_area: f64 = wall
        .openings
        .iter()
        .map(|op| op.width_m * (op.head_m - op.sill_m).max(0.0))
        .sum();
    let gross_area = len * wall.height_m;
    let volume_m3 = ((gross_area - opening_area).max(0.0)) * thick;
    let centroid = link_to_host_point(
        [
            0.5 * (wall.start[0] + wall.end[0]),
            0.5 * (wall.start[1] + wall.end[1]),
            z0 + 0.5 * wall.height_m,
        ],
        link_coords,
        host_coords,
    );
    let ux_host = normalize3(link_to_host_dir(
        [dx / len, dy / len, 0.0],
        link_coords,
        host_coords,
    ));
    let uy_host = normalize3(link_to_host_dir([nx, ny, 0.0], link_coords, host_coords));
    let narrow_geometry = match (ux_host, uy_host) {
        (Some(ux), Some(uy)) => OrientedBox::new(
            centroid,
            [ux, uy, [0.0, 0.0, 1.0]],
            [0.5 * len, half_t.abs(), 0.5 * wall.height_m.abs()],
        )
        .ok()
        .map(NarrowGeometry::OrientedBox),
        _ => None,
    };

    Ok(LinkedElement {
        guid: node.guid.clone(),
        name: node.name.clone(),
        kind: node.kind,
        category: Some("Wall".to_owned()),
        level,
        aabb_min,
        aabb_max,
        volume_m3,
        centroid,
        narrow_geometry,
    })
}

fn slab_to_linked_element(
    node: &PigNode,
    slab: &SlabSpec,
    level: Option<String>,
    link_coords: &SharedCoordinates,
    host_coords: &SharedCoordinates,
) -> Result<LinkedElement, CoordinationError> {
    if slab.boundary_2d.len() < 3 {
        return Err(CoordinationError::InvalidModel(format!(
            "SlabSpec '{}' requires at least 3 boundary vertices",
            slab.id
        )));
    }
    let z_top = slab.elevation_m;
    let z_bot = slab.elevation_m - slab.thickness_m;
    let mut acc = AabbAccum::new();
    let mut sx = 0.0_f64;
    let mut sy = 0.0_f64;
    for &[x, y] in &slab.boundary_2d {
        acc.include(link_to_host_point([x, y, z_bot], link_coords, host_coords));
        acc.include(link_to_host_point([x, y, z_top], link_coords, host_coords));
        sx += x;
        sy += y;
    }
    let (aabb_min, aabb_max) = acc.finish()?;

    let outer_area = polygon_area_2d(&slab.boundary_2d);
    let void_area: f64 = slab
        .voids
        .iter()
        .map(|v| polygon_area_2d(&v.polygon_2d))
        .sum();
    let volume_m3 = (outer_area - void_area).max(0.0) * slab.thickness_m.max(0.0);
    let inv_n = 1.0 / (slab.boundary_2d.len() as f64);
    let centroid = link_to_host_point(
        [sx * inv_n, sy * inv_n, z_top - 0.5 * slab.thickness_m],
        link_coords,
        host_coords,
    );

    Ok(LinkedElement {
        guid: node.guid.clone(),
        name: node.name.clone(),
        kind: node.kind,
        category: Some("Slab".to_owned()),
        level,
        aabb_min,
        aabb_max,
        volume_m3,
        centroid,
        narrow_geometry: None,
    })
}

fn roof_to_linked_element(
    node: &PigNode,
    roof: &RoofSpec,
    level: Option<String>,
    link_coords: &SharedCoordinates,
    host_coords: &SharedCoordinates,
) -> Result<LinkedElement, CoordinationError> {
    let x0 = roof.min_xy[0] - roof.overhang_m;
    let y0 = roof.min_xy[1] - roof.overhang_m;
    let x1 = roof.max_xy[0] + roof.overhang_m;
    let y1 = roof.max_xy[1] + roof.overhang_m;
    let span_x = (x1 - x0).max(0.0);
    let span_y = (y1 - y0).max(0.0);

    let (rise_m, pitch_rad) = match roof.profile {
        RoofProfile::Flat { slope_rad } => {
            let rad = slope_rad.abs().min(1.5);
            (span_x.max(span_y) * rad.tan(), rad)
        }
        RoofProfile::MonoPitch {
            pitch_deg,
            high_edge,
        } => {
            let rad = pitch_deg.abs().to_radians().min(1.5);
            let run = match high_edge {
                aecr_arch::RoofEdge::MinX | aecr_arch::RoofEdge::MaxX => span_x,
                aecr_arch::RoofEdge::MinY | aecr_arch::RoofEdge::MaxY => span_y,
            };
            (run * rad.tan(), rad)
        }
        RoofProfile::Gable {
            pitch_deg,
            ridge_along_x,
        } => {
            let rad = pitch_deg.abs().to_radians().min(1.5);
            let half_run = if ridge_along_x {
                0.5 * span_y
            } else {
                0.5 * span_x
            };
            (half_run * rad.tan(), rad)
        }
    };

    let cos_p = pitch_rad.cos().max(0.05);
    let z0 = roof.eave_elevation_m;
    let z1 = roof.eave_elevation_m + rise_m + roof.thickness_m / cos_p;

    let mut acc = AabbAccum::new();
    for x in [x0, x1] {
        for y in [y0, y1] {
            for z in [z0, z1] {
                acc.include(link_to_host_point([x, y, z], link_coords, host_coords));
            }
        }
    }
    let (aabb_min, aabb_max) = acc.finish()?;
    let volume_m3 = (span_x * span_y / cos_p) * roof.thickness_m.max(0.0);
    let centroid = link_to_host_point(
        [0.5 * (x0 + x1), 0.5 * (y0 + y1), 0.5 * (z0 + z1)],
        link_coords,
        host_coords,
    );

    Ok(LinkedElement {
        guid: node.guid.clone(),
        name: node.name.clone(),
        kind: node.kind,
        category: Some("Roof".to_owned()),
        level,
        aabb_min,
        aabb_max,
        volume_m3,
        centroid,
        narrow_geometry: None,
    })
}

fn stair_to_linked_element(
    node: &PigNode,
    stair: &StairSpec,
    level: Option<String>,
    link_coords: &SharedCoordinates,
    host_coords: &SharedCoordinates,
) -> Result<LinkedElement, CoordinationError> {
    let mut acc = AabbAccum::new();
    let mut volume_m3 = 0.0_f64;

    for flight in &stair.flights {
        let len = flight.direction[0].hypot(flight.direction[1]);
        if !len.is_finite() || len <= MIN_EXTENT_M {
            return Err(CoordinationError::InvalidModel(format!(
                "StairFlight '{}' has zero direction",
                flight.id
            )));
        }
        let ux = flight.direction[0] / len;
        let uy = flight.direction[1] / len;
        let px = -uy;
        let py = ux;
        let run = flight.total_run_m();
        let rise = flight.total_rise_m();
        let width = flight.clear_width_mm * MM_TO_M;
        let waist = flight.waist_thickness_mm * MM_TO_M;
        let z0 = flight.origin[2] - waist;
        let z1 = flight.origin[2] + rise;

        for a in [0.0, run] {
            for b in [0.0, width] {
                let x = flight.origin[0] + ux * a + px * b;
                let y = flight.origin[1] + uy * a + py * b;
                acc.include(link_to_host_point([x, y, z0], link_coords, host_coords));
                acc.include(link_to_host_point([x, y, z1], link_coords, host_coords));
            }
        }
        let slope_len = run.hypot(rise);
        volume_m3 += slope_len * width * waist;
    }

    for landing in &stair.landings {
        let len = landing.direction[0].hypot(landing.direction[1]);
        if !len.is_finite() || len <= MIN_EXTENT_M {
            return Err(CoordinationError::InvalidModel(format!(
                "StairLanding '{}' has zero direction",
                landing.id
            )));
        }
        let ux = landing.direction[0] / len;
        let uy = landing.direction[1] / len;
        let px = -uy;
        let py = ux;
        let l = landing.length_mm * MM_TO_M;
        let w = landing.width_mm * MM_TO_M;
        let t = landing.thickness_mm * MM_TO_M;
        let z0 = landing.origin[2] - t;
        let z1 = landing.origin[2];

        for a in [0.0, l] {
            for b in [0.0, w] {
                let x = landing.origin[0] + ux * a + px * b;
                let y = landing.origin[1] + uy * a + py * b;
                acc.include(link_to_host_point([x, y, z0], link_coords, host_coords));
                acc.include(link_to_host_point([x, y, z1], link_coords, host_coords));
            }
        }
        volume_m3 += l * w * t;
    }

    let (aabb_min, aabb_max) = acc.finish()?;
    let centroid = [
        0.5 * (aabb_min[0] + aabb_max[0]),
        0.5 * (aabb_min[1] + aabb_max[1]),
        0.5 * (aabb_min[2] + aabb_max[2]),
    ];

    Ok(LinkedElement {
        guid: node.guid.clone(),
        name: node.name.clone(),
        kind: node.kind,
        category: Some("Stair".to_owned()),
        level,
        aabb_min,
        aabb_max,
        volume_m3,
        centroid,
        narrow_geometry: None,
    })
}

fn extract_physics_member(
    snapshot: &PigSnapshot,
    node: &PigNode,
    physics: &PigPhysicsSpec,
    level: Option<String>,
    link_coords: &SharedCoordinates,
    host_coords: &SharedCoordinates,
) -> Result<Option<LinkedElement>, CoordinationError> {
    let (start_node, end_node, section, ref_vector, category) = match physics {
        PigPhysicsSpec::StructuralColumn {
            start_node,
            end_node,
            section,
            ref_vector,
            ..
        } => (*start_node, *end_node, section, *ref_vector, "Column"),
        PigPhysicsSpec::StructuralBeam {
            start_node,
            end_node,
            section,
            ref_vector,
            ..
        } => (*start_node, *end_node, section, *ref_vector, "Beam"),
        _ => return Ok(None),
    };

    let n0 = snapshot
        .nodes
        .get(&start_node)
        .ok_or(aecr_pig::PigError::NodeNotFound(start_node))?;
    let n1 = snapshot
        .nodes
        .get(&end_node)
        .ok_or(aecr_pig::PigError::NodeNotFound(end_node))?;
    let p0 = resolve_node_position(snapshot, n0, extract_node_coords(n0)?)?;
    let p1 = resolve_node_position(snapshot, n1, extract_node_coords(n1)?)?;
    let chord = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
    let len_m = (chord[0] * chord[0] + chord[1] * chord[1] + chord[2] * chord[2]).sqrt();
    if !len_m.is_finite() || len_m <= 1e-6 {
        return Err(CoordinationError::InvalidModel(format!(
            "structural member {} has degenerate length {len_m}",
            node.id
        )));
    }
    let z_dir = normalize3(chord).ok_or_else(|| {
        CoordinationError::InvalidModel(format!("structural member {} zero axis", node.id))
    })?;
    let x_dir = choose_ref_dir(z_dir, ref_vector);
    let y_dir = cross3(z_dir, x_dir);

    let (width_m, depth_m, area_m2) = section_dims_and_area(section);
    let hx = 0.5 * width_m;
    let hy = 0.5 * depth_m;

    let mut acc = AabbAccum::new();
    for end_pt in [p0, p1] {
        for sx in [-hx, hx] {
            for sy in [-hy, hy] {
                let pt = [
                    end_pt[0] + x_dir[0] * sx + y_dir[0] * sy,
                    end_pt[1] + x_dir[1] * sx + y_dir[1] * sy,
                    end_pt[2] + x_dir[2] * sx + y_dir[2] * sy,
                ];
                acc.include(link_to_host_point(pt, link_coords, host_coords));
            }
        }
    }
    let (aabb_min, aabb_max) = acc.finish()?;
    let mid = [
        0.5 * (p0[0] + p1[0]),
        0.5 * (p0[1] + p1[1]),
        0.5 * (p0[2] + p1[2]),
    ];
    let centroid = link_to_host_point(mid, link_coords, host_coords);
    let narrow_geometry = match section {
        StructuralSectionSpec::Circular { diameter_m } => {
            let p0_host = link_to_host_point(p0, link_coords, host_coords);
            let p1_host = link_to_host_point(p1, link_coords, host_coords);
            Some(NarrowGeometry::Cylinder(Cylinder {
                p0: p0_host,
                p1: p1_host,
                radius: 0.5 * diameter_m.abs(),
            }))
        }
        _ => {
            let xh = normalize3(link_to_host_dir(x_dir, link_coords, host_coords));
            let yh = normalize3(link_to_host_dir(y_dir, link_coords, host_coords));
            let zh = normalize3(link_to_host_dir(z_dir, link_coords, host_coords));
            match (xh, yh, zh) {
                (Some(ax0), Some(ax1), Some(ax2)) => {
                    OrientedBox::new(centroid, [ax0, ax1, ax2], [hx.abs(), hy.abs(), 0.5 * len_m])
                        .ok()
                        .map(NarrowGeometry::OrientedBox)
                }
                _ => None,
            }
        }
    };

    Ok(Some(LinkedElement {
        guid: node.guid.clone(),
        name: node.name.clone(),
        kind: node.kind,
        category: Some(category.to_owned()),
        level,
        aabb_min,
        aabb_max,
        volume_m3: (area_m2 * len_m).max(0.0),
        centroid,
        narrow_geometry,
    }))
}

fn section_dims_and_area(section: &StructuralSectionSpec) -> (f64, f64, f64) {
    match section {
        StructuralSectionSpec::Rectangular { width_m, depth_m } => {
            (*width_m, *depth_m, width_m * depth_m)
        }
        StructuralSectionSpec::Circular { diameter_m } => {
            let r = 0.5 * *diameter_m;
            (*diameter_m, *diameter_m, PI * r * r)
        }
        StructuralSectionSpec::ISection {
            depth_m,
            flange_width_m,
            flange_thick_m,
            web_thick_m,
        } => {
            let web_h = (*depth_m - 2.0 * *flange_thick_m).max(0.0);
            let area = 2.0 * *flange_width_m * *flange_thick_m + web_h * *web_thick_m;
            (*flange_width_m, *depth_m, area)
        }
        StructuralSectionSpec::Beam { section } => {
            let area = serde_json::to_value(section)
                .ok()
                .and_then(|v| {
                    v.get("area")
                        .or_else(|| v.get("area_m2"))
                        .and_then(|n| n.as_f64())
                })
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(0.04);
            let side = area.sqrt();
            (side, side, area)
        }
    }
}

fn extract_node_coords(node: &PigNode) -> Result<Option<[f64; 3]>, CoordinationError> {
    if let Some(PigPhysicsSpec::StructuralNode { coords_m, .. }) = parse_physics_spec(node)? {
        return Ok(coords_m);
    }
    Ok(None)
}

fn polygon_area_2d(pts: &[[f64; 2]]) -> f64 {
    if pts.len() < 3 {
        return 0.0;
    }
    let (Some(&first), Some(&last)) = (pts.first(), pts.last()) else {
        return 0.0;
    };
    let mut sum = 0.0_f64;
    for pair in pts.windows(2) {
        if let [a, b] = pair {
            sum += a[0] * b[1] - b[0] * a[1];
        }
    }
    sum += last[0] * first[1] - first[0] * last[1];
    0.5 * sum.abs()
}

struct AabbAccum {
    min: [f64; 3],
    max: [f64; 3],
    has_point: bool,
}

impl AabbAccum {
    fn new() -> Self {
        Self {
            min: [f64::INFINITY; 3],
            max: [f64::NEG_INFINITY; 3],
            has_point: false,
        }
    }

    fn include(&mut self, p: [f64; 3]) {
        self.has_point = true;
        for k in 0..3 {
            self.min[k] = self.min[k].min(p[k]);
            self.max[k] = self.max[k].max(p[k]);
        }
    }

    fn finish(self) -> Result<([f64; 3], [f64; 3]), CoordinationError> {
        if !self.has_point
            || !self.min.iter().all(|v| v.is_finite())
            || !self.max.iter().all(|v| v.is_finite())
        {
            return Err(CoordinationError::InvalidModel(
                "element produced empty or non-finite AABB".to_owned(),
            ));
        }
        Ok((self.min, self.max))
    }
}

fn eval_snapshot_placements(
    snapshot: &PigSnapshot,
) -> Result<BTreeMap<NodeId, [f64; 16]>, CoordinationError> {
    let mut locals: BTreeMap<NodeId, (Option<NodeId>, [[f64; 4]; 4])> = BTreeMap::new();
    for (&id, node) in &snapshot.nodes {
        if let NodePayload::Placement { parent, matrix } = node.payload {
            locals.insert(id, (parent, matrix));
        }
    }
    let mut resolved = BTreeMap::new();
    let mut visiting = Vec::new();
    for &id in locals.keys() {
        resolve_placement(id, &locals, &mut visiting, &mut resolved)?;
    }
    Ok(resolved)
}

fn resolve_placement(
    id: NodeId,
    locals: &BTreeMap<NodeId, (Option<NodeId>, [[f64; 4]; 4])>,
    visiting: &mut Vec<NodeId>,
    resolved: &mut BTreeMap<NodeId, [f64; 16]>,
) -> Result<[f64; 16], CoordinationError> {
    if let Some(&mat) = resolved.get(&id) {
        return Ok(mat);
    }
    let &(parent_opt, mat4) = locals
        .get(&id)
        .ok_or(aecr_pig::PigError::NodeNotFound(id))?;
    if visiting.contains(&id) {
        return Err(aecr_pig::PigError::CycleDetected { from: id, to: id }.into());
    }
    visiting.push(id);
    let local_flat = [
        mat4[0][0], mat4[0][1], mat4[0][2], mat4[0][3], //
        mat4[1][0], mat4[1][1], mat4[1][2], mat4[1][3], //
        mat4[2][0], mat4[2][1], mat4[2][2], mat4[2][3], //
        mat4[3][0], mat4[3][1], mat4[3][2], mat4[3][3],
    ];
    let world = match parent_opt {
        None => local_flat,
        Some(pid) => mul_mat4(
            resolve_placement(pid, locals, visiting, resolved)?,
            local_flat,
        ),
    };
    visiting.pop();
    resolved.insert(id, world);
    Ok(world)
}

fn node_world_mat(node: &PigNode, placements: &BTreeMap<NodeId, [f64; 16]>) -> [f64; 16] {
    for input_id in &node.inputs {
        if let Some(&mat) = placements.get(input_id) {
            return mat;
        }
    }
    IDENTITY_MAT4
}

fn mul_mat4(a: [f64; 16], b: [f64; 16]) -> [f64; 16] {
    let mut out = [0.0_f64; 16];
    for col in 0..4 {
        for row in 0..4 {
            let mut sum = 0.0;
            for k in 0..4 {
                sum += a[k * 4 + row] * b[col * 4 + k];
            }
            out[col * 4 + row] = sum;
        }
    }
    out
}

fn transform_point3(m: [f64; 16], p: [f64; 3]) -> [f64; 3] {
    [
        m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12],
        m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13],
        m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14],
    ]
}

fn transform_vec3(m: [f64; 16], v: [f64; 3]) -> [f64; 3] {
    [
        m[0] * v[0] + m[4] * v[1] + m[8] * v[2],
        m[1] * v[0] + m[5] * v[1] + m[9] * v[2],
        m[2] * v[0] + m[6] * v[1] + m[10] * v[2],
    ]
}

fn normalize3(v: [f64; 3]) -> Option<[f64; 3]> {
    if !v.iter().all(|c| c.is_finite()) {
        return None;
    }
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if !len.is_finite() || len <= 1e-12 {
        return None;
    }
    Some([v[0] / len, v[1] / len, v[2] / len])
}

fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn choose_ref_dir(z_dir: [f64; 3], preferred: Option<[f64; 3]>) -> [f64; 3] {
    let candidates = [
        preferred,
        Some([0.0, 0.0, 1.0]),
        Some([1.0, 0.0, 0.0]),
        Some([0.0, 1.0, 0.0]),
    ];
    for cand in candidates.into_iter().flatten() {
        let proj = dot3(cand, z_dir);
        let orth = [
            cand[0] - proj * z_dir[0],
            cand[1] - proj * z_dir[1],
            cand[2] - proj * z_dir[2],
        ];
        if let Some(u) = normalize3(orth) {
            return u;
        }
    }
    [1.0, 0.0, 0.0]
}
