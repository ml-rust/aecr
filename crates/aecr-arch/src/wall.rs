//! Multi-layer compound parametric walls with hosted openings, PIG nodes, and quantity takeoff.

use aecr_cost::{ElementInput, ElementKind, WallTakeoff, WorkSection};
use aecr_pig::{
    ContentHash, DatumAnchor, ElementGuid, NodeId, NodeKind, NodePayload, NodePhase, PhaseId,
    PigGraph, PigNode,
};
use cadr::brep::{BrepModel, EvolutionHistory, SolidId, TopologyReport};
use serde::{Deserialize, Serialize};

use crate::error::ArchError;
use crate::geom::{make_prism_at, subtract_cutters};
use crate::opening::OpeningSpec;

const OVERLAP_TOL: f64 = 1e-9;

/// Functional role of a layer inside a multi-layer compound [`WallAssembly`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LayerFunction {
    /// Primary structural or masonry core layer.
    Core,
    /// Weather-facing exterior cladding, render, or paint layer.
    FinishExterior,
    /// Room-facing interior plaster, lining, or paint layer.
    FinishInterior,
    /// Thermal or acoustic insulation layer.
    Insulation,
    /// Ventilated or unventilated cavity air gap.
    AirGap,
}

/// Single material layer within a compound [`WallAssembly`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WallLayer {
    /// Human-readable layer name (for example, `"Clay Brick Core"`).
    pub name: String,
    /// Functional role of this layer in the assembly.
    pub function: LayerFunction,
    /// Layer thickness in meters (`m`, strictly positive).
    pub thickness_m: f64,
    /// Material specification identifier.
    pub material: String,
}

impl WallLayer {
    /// Constructs a [`WallLayer`] from its name, function, thickness (`m`), and material.
    pub fn new(
        name: impl Into<String>,
        function: LayerFunction,
        thickness_m: f64,
        material: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            function,
            thickness_m,
            material: material.into(),
        }
    }
}

/// Ordered multi-layer wall build-up from exterior to interior face.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WallAssembly {
    /// Human-readable wall type or assembly designation.
    pub name: String,
    /// Ordered layer stack from exterior to interior.
    pub layers: Vec<WallLayer>,
}

impl WallAssembly {
    /// Returns the total wall thickness in meters (`m`) summed across all layers.
    pub fn total_thickness_m(&self) -> f64 {
        self.layers.iter().map(|l| l.thickness_m).sum()
    }

    /// Validates that the assembly is non-empty and all layer thicknesses are finite and positive.
    pub fn validate(&self) -> Result<(), ArchError> {
        if self.layers.is_empty() {
            return Err(ArchError::InvalidLayerAssembly(
                "wall assembly must contain at least one layer".to_owned(),
            ));
        }
        for (idx, layer) in self.layers.iter().enumerate() {
            if !layer.thickness_m.is_finite() || layer.thickness_m <= 0.0 {
                return Err(ArchError::InvalidLayerAssembly(format!(
                    "layer {idx} ('{}') thickness must be finite and > 0 (got {})",
                    layer.name, layer.thickness_m
                )));
            }
        }
        let total = self.total_thickness_m();
        if !total.is_finite() || total <= 0.0 {
            return Err(ArchError::InvalidLayerAssembly(format!(
                "total wall assembly thickness must be finite and > 0 (got {total})"
            )));
        }
        Ok(())
    }
}

/// Evaluated B-Rep wall solid, topology report, and CSG evolution histories.
#[derive(Debug, Clone)]
pub struct BuiltWall {
    /// Exact rational B-Rep model owning `solid`.
    pub model: BrepModel,
    /// Handle to the evaluated wall solid inside `model`.
    pub solid: SolidId,
    /// Manifold, Euler-Poincare, volume, and surface area report for `solid`.
    pub report: TopologyReport,
    /// Per-opening Boolean subtraction evolution history records.
    pub histories: Vec<EvolutionHistory>,
}

/// Parametric specification of a straight multi-layer architectural wall with hosted openings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WallSpec {
    /// Human-readable wall identifier (for example, `"WALL-G-01"`).
    pub id: String,
    /// Persistent 22-character buildingSMART IFC GlobalId.
    pub guid: ElementGuid,
    /// Centerline start point `[x, y]` in plan meters (`m`).
    pub start: [f64; 2],
    /// Centerline end point `[x, y]` in plan meters (`m`).
    pub end: [f64; 2],
    /// Semantic datum anchor binding the wall base elevation.
    pub base_anchor: DatumAnchor,
    /// Optional semantic datum anchor binding the wall top elevation.
    pub top_anchor: Option<DatumAnchor>,
    /// Optional semantic grid anchor binding the wall start point.
    pub start_grid: Option<DatumAnchor>,
    /// Optional semantic grid anchor binding the wall end point.
    pub end_grid: Option<DatumAnchor>,
    /// Wall base elevation in world meters (`m`).
    pub base_elevation_m: f64,
    /// Wall height above `base_elevation_m` in meters (`m`).
    pub height_m: f64,
    /// Multi-layer material build-up defining total wall thickness.
    pub assembly: WallAssembly,
    /// Hosted door and window openings subtracted from the wall solid.
    pub openings: Vec<OpeningSpec>,
    /// Governing building work section for wall area measurement.
    pub work_section: WorkSection,
    /// Schedule rate code referencing the active rate book.
    pub rate_code: String,
    /// Optional construction and demolition phase lifecycle for this wall.
    #[serde(default)]
    pub phase: Option<NodePhase>,
}

impl WallSpec {
    /// Returns the horizontal centerline length of the wall in meters (`m`).
    pub fn length_m(&self) -> f64 {
        (self.end[0] - self.start[0]).hypot(self.end[1] - self.start[1])
    }

    /// Resolves `base_anchor`, `top_anchor`, `start_grid`, and `end_grid` from `graph`, updating
    /// wall elevations and endpoints when anchored to `Level` or `GridIntersection` nodes.
    pub fn resolve_datums(&mut self, graph: &PigGraph) -> Result<(), ArchError> {
        if let Some(base_z) = resolve_level_anchor(graph, &self.base_anchor)? {
            self.base_elevation_m = base_z;
        }
        if let Some(top_anchor) = &self.top_anchor
            && let Some(top_z) = resolve_level_anchor(graph, top_anchor)?
        {
            let h = top_z - self.base_elevation_m;
            if !h.is_finite() || h <= 0.0 {
                return Err(ArchError::InvalidDimensions(format!(
                    "wall '{}' top datum ({top_z}) must exceed base datum ({})",
                    self.id, self.base_elevation_m
                )));
            }
            self.height_m = h;
        }
        if let Some(start_anchor) = &self.start_grid
            && let Some(pt) = resolve_grid_anchor(graph, start_anchor)?
        {
            self.start = pt;
        }
        if let Some(end_anchor) = &self.end_grid
            && let Some(pt) = resolve_grid_anchor(graph, end_anchor)?
        {
            self.end = pt;
        }
        Ok(())
    }

    /// Validates wall centerline, elevation, layer assembly, and non-overlapping hosted openings.
    pub fn validate(&self) -> Result<(), ArchError> {
        if self.id.trim().is_empty() {
            return Err(ArchError::InvalidDimensions(
                "wall id must not be empty".to_owned(),
            ));
        }
        if !self.start[0].is_finite()
            || !self.start[1].is_finite()
            || !self.end[0].is_finite()
            || !self.end[1].is_finite()
            || !self.base_elevation_m.is_finite()
            || !self.height_m.is_finite()
            || self.height_m <= 0.0
        {
            return Err(ArchError::InvalidDimensions(format!(
                "wall '{}' has non-finite or non-positive geometry",
                self.id
            )));
        }

        let len = self.length_m();
        if !len.is_finite() || len <= 1e-6 {
            return Err(ArchError::InvalidDimensions(format!(
                "wall '{}' length must be finite and > 1e-6 m (got {len})",
                self.id
            )));
        }

        self.assembly.validate()?;

        for opening in &self.openings {
            if !opening.host_wall_id.is_empty() && opening.host_wall_id != self.id {
                return Err(ArchError::OpeningOutOfWallBounds {
                    opening_id: opening.id.clone(),
                    wall_id: self.id.clone(),
                });
            }
            opening.validate_in_wall(len, self.height_m)?;
        }

        validate_openings_overlap(&self.openings)?;

        Ok(())
    }

    /// Computes the CCW 2D footprint polygon of the wall centered on `[start, end]`.
    pub fn footprint_polygon_2d(&self) -> Result<Vec<[f64; 2]>, ArchError> {
        let dx = self.end[0] - self.start[0];
        let dy = self.end[1] - self.start[1];
        let len = dx.hypot(dy);
        if !len.is_finite() || len <= 1e-6 {
            return Err(ArchError::InvalidDimensions(format!(
                "wall '{}' length must be finite and > 1e-6 m",
                self.id
            )));
        }
        let half_t = self.assembly.total_thickness_m() * 0.5;
        if !half_t.is_finite() || half_t <= 0.0 {
            return Err(ArchError::InvalidLayerAssembly(
                "wall assembly thickness must be positive".to_owned(),
            ));
        }

        let ux = dx / len;
        let uy = dy / len;
        let nx = -uy;
        let ny = ux;

        Ok(vec![
            [self.start[0] - half_t * nx, self.start[1] - half_t * ny],
            [self.end[0] - half_t * nx, self.end[1] - half_t * ny],
            [self.end[0] + half_t * nx, self.end[1] + half_t * ny],
            [self.start[0] + half_t * nx, self.start[1] + half_t * ny],
        ])
    }

    /// Builds the exact rational B-Rep solid for this wall with all hosted openings subtracted,
    /// checking manifoldness and Euler-Poincare invariants.
    pub fn build_brep(&self) -> Result<BuiltWall, ArchError> {
        let active: Vec<&OpeningSpec> = self.openings.iter().collect();
        self.build_brep_with_openings(&active)
    }

    /// Builds the exact rational B-Rep solid for this wall subtracting only hosted openings active
    /// in `active_phase`, checking manifoldness and Euler-Poincare invariants.
    pub fn build_brep_for_phase(&self, active_phase: PhaseId) -> Result<BuiltWall, ArchError> {
        let active: Vec<&OpeningSpec> = self
            .openings
            .iter()
            .filter(|opening| opening.is_active_in_phase(active_phase))
            .collect();
        self.build_brep_with_openings(&active)
    }

    fn build_brep_with_openings(&self, openings: &[&OpeningSpec]) -> Result<BuiltWall, ArchError> {
        self.validate()?;
        let poly = self.footprint_polygon_2d()?;
        let thickness = self.assembly.total_thickness_m();

        let mut base_model = BrepModel::new();
        let base_solid =
            make_prism_at(&mut base_model, &poly, self.base_elevation_m, self.height_m)?;

        let cutters = build_opening_cutters(
            self.start,
            self.end,
            self.base_elevation_m,
            thickness,
            openings,
        )?;

        let (model, solid, histories) = subtract_cutters(base_model, base_solid, &cutters)?;
        let report = model.check_manifold_and_euler(solid)?;

        Ok(BuiltWall {
            model,
            solid,
            report,
            histories,
        })
    }

    /// Converts this [`WallSpec`] into a [`PigNode`] carrying datum anchors, opening anchors, and
    /// a structured `CustomJson` payload.
    pub fn to_pig_node(&self, node_id: NodeId, inputs: Vec<NodeId>) -> Result<PigNode, ArchError> {
        self.validate()?;
        let mut anchors = vec![self.base_anchor.clone()];
        if let Some(top) = &self.top_anchor {
            anchors.push(top.clone());
        }
        if let Some(start_g) = &self.start_grid {
            anchors.push(start_g.clone());
        }
        if let Some(end_g) = &self.end_grid {
            anchors.push(end_g.clone());
        }
        for opening in &self.openings {
            anchors.push(DatumAnchor::OpeningAnchor {
                opening_guid: opening.guid.clone(),
            });
        }

        let value = serde_json::to_value(self)?;
        Ok(PigNode {
            id: node_id,
            guid: self.guid.clone(),
            name: self.id.clone(),
            kind: NodeKind::SolidFeature,
            inputs,
            anchors,
            payload: NodePayload::CustomJson(value),
            content_hash: ContentHash::ZERO,
        })
    }

    /// Emits building [`ElementInput`] entries for the wall area (with opening cutouts) and each
    /// hosted door or window fitting.
    pub fn to_cost_inputs(&self, node_id: Option<NodeId>) -> Vec<ElementInput> {
        let mut inputs = Vec::with_capacity(1 + self.openings.len());
        let cutouts = self
            .openings
            .iter()
            .map(OpeningSpec::to_opening_cutout)
            .collect();

        inputs.push(ElementInput {
            element_id: self.id.clone(),
            node_id,
            global_id: Some(self.guid.clone()),
            rate_code: self.rate_code.clone(),
            description: String::new(),
            kind: ElementKind::Wall(WallTakeoff {
                work_section: self.work_section,
                length_m: self.length_m(),
                height_m: self.height_m,
                thickness_m: self.assembly.total_thickness_m(),
                openings: cutouts,
            }),
        });

        for opening in &self.openings {
            inputs.push(opening.to_cost_fitting(node_id));
        }
        inputs
    }
}

pub(crate) fn phases_overlap(a: Option<NodePhase>, b: Option<NodePhase>) -> bool {
    match (a, b) {
        (Some(pa), Some(pb)) => {
            let a_before_b = pa.demolished.is_some_and(|d| d <= pb.created);
            let b_before_a = pb.demolished.is_some_and(|d| d <= pa.created);
            !(a_before_b || b_before_a)
        }
        _ => true,
    }
}

pub(crate) fn validate_openings_overlap(openings: &[OpeningSpec]) -> Result<(), ArchError> {
    for (i, a) in openings.iter().enumerate() {
        let a_s0 = a.offset_along_m;
        let a_s1 = a.offset_along_m + a.width_m;
        for b in openings.iter().skip(i + 1) {
            let b_s0 = b.offset_along_m;
            let b_s1 = b.offset_along_m + b.width_m;
            let s_overlap = a_s0 < b_s1 - OVERLAP_TOL && b_s0 < a_s1 - OVERLAP_TOL;
            let z_overlap = a.sill_m < b.head_m - OVERLAP_TOL && b.sill_m < a.head_m - OVERLAP_TOL;
            if a.id == b.id || (s_overlap && z_overlap && phases_overlap(a.phase, b.phase)) {
                return Err(ArchError::OverlappingOpenings {
                    a: a.id.clone(),
                    b: b.id.clone(),
                });
            }
        }
    }
    Ok(())
}

pub(crate) fn build_opening_cutters(
    start: [f64; 2],
    end: [f64; 2],
    base_elevation_m: f64,
    thickness_m: f64,
    openings: &[&OpeningSpec],
) -> Result<Vec<(BrepModel, SolidId)>, ArchError> {
    let mut cutters = Vec::with_capacity(openings.len());
    for opening in openings {
        let (cutter_poly, z_base, cutter_h) =
            opening.cutter_polygon_and_z(start, end, base_elevation_m, thickness_m)?;
        let mut cutter_model = BrepModel::new();
        let cutter_solid = make_prism_at(&mut cutter_model, &cutter_poly, z_base, cutter_h)?;
        cutters.push((cutter_model, cutter_solid));
    }
    Ok(cutters)
}

pub(crate) fn resolve_level_anchor(
    graph: &PigGraph,
    anchor: &DatumAnchor,
) -> Result<Option<f64>, ArchError> {
    let DatumAnchor::LevelDatum {
        level_id,
        elevation_offset_m,
    } = anchor
    else {
        return Ok(None);
    };
    let node = graph.get(*level_id).ok_or_else(|| {
        ArchError::UnresolvedDatum(format!("missing Level datum node {level_id}"))
    })?;
    let NodePayload::Level { elevation_m, .. } = node.payload else {
        return Err(ArchError::UnresolvedDatum(format!(
            "datum node {level_id} is not a Level"
        )));
    };
    let resolved = elevation_m + elevation_offset_m;
    if !resolved.is_finite() {
        return Err(ArchError::UnresolvedDatum(format!(
            "resolved level elevation for node {level_id} is non-finite"
        )));
    }
    Ok(Some(resolved))
}

fn resolve_grid_anchor(
    graph: &PigGraph,
    anchor: &DatumAnchor,
) -> Result<Option<[f64; 2]>, ArchError> {
    let DatumAnchor::GridIntersection { grid_u, grid_v, .. } = anchor else {
        return Ok(None);
    };
    let (a0, a1) = extract_grid_axis(graph, *grid_u)?;
    let (b0, b1) = extract_grid_axis(graph, *grid_v)?;

    let dax = a1[0] - a0[0];
    let day = a1[1] - a0[1];
    let dbx = b1[0] - b0[0];
    let dby = b1[1] - b0[1];
    let denom = dax * dby - day * dbx;
    if denom.abs() <= 1e-12 {
        return Err(ArchError::UnresolvedDatum(format!(
            "grid axes {grid_u} and {grid_v} are parallel"
        )));
    }
    let rx = b0[0] - a0[0];
    let ry = b0[1] - a0[1];
    let t = (rx * dby - ry * dbx) / denom;
    let px = a0[0] + t * dax;
    let py = a0[1] + t * day;
    if !px.is_finite() || !py.is_finite() {
        return Err(ArchError::UnresolvedDatum(format!(
            "resolved grid intersection for axes {grid_u} and {grid_v} is non-finite"
        )));
    }
    Ok(Some([px, py]))
}

fn extract_grid_axis(graph: &PigGraph, grid_id: NodeId) -> Result<([f64; 2], [f64; 2]), ArchError> {
    let node = graph
        .get(grid_id)
        .ok_or_else(|| ArchError::UnresolvedDatum(format!("missing GridAxis node {grid_id}")))?;
    let NodePayload::GridAxis { start, end, .. } = node.payload else {
        return Err(ArchError::UnresolvedDatum(format!(
            "node {grid_id} is not a GridAxis"
        )));
    };
    Ok((start, end))
}

#[cfg(test)]
mod tests {
    use aecr_codes::{
        AuthorityId, BuildingComplianceInput, ComplianceEngine, JurisdictionId, PurposeGroup,
        Severity, StatutoryRulePack,
    };
    use aecr_cost::{BoqCompiler, RateBook, RegionCode};
    use aecr_pig::{
        ContentHash, DatumAnchor, ElementGuid, NodeId, NodeKind, NodePayload, NodePhase, PhaseId,
        PigGraph, PigNode,
    };

    use super::{LayerFunction, WallAssembly, WallLayer, WallSpec};
    use crate::error::ArchError;
    use crate::opening::{DoorSwing, OpeningKind, OpeningSpec};

    fn sample_wall() -> WallSpec {
        let assembly = WallAssembly {
            name: "155mm Plastered Brickwall".to_owned(),
            layers: vec![
                WallLayer::new(
                    "Ext Plaster",
                    LayerFunction::FinishExterior,
                    0.020,
                    "Cement",
                ),
                WallLayer::new("Clay Brick", LayerFunction::Core, 0.115, "Brick"),
                WallLayer::new(
                    "Int Plaster",
                    LayerFunction::FinishInterior,
                    0.020,
                    "Cement",
                ),
            ],
        };

        let door = OpeningSpec {
            id: "DR-01".to_owned(),
            guid: ElementGuid::from_seed(b"wall-door-01"),
            host_wall_id: "WALL-01".to_owned(),
            kind: OpeningKind::Door {
                swing: DoorSwing::LeftIn,
                is_main_entrance: true,
                leaf_clear_width_mm: 920.0,
            },
            offset_along_m: 0.5,
            width_m: 0.9,
            sill_m: 0.0,
            head_m: 2.1,
            frame_depth_m: 0.155,
            rate_code: "ISO-DOOR-TIMBER".to_owned(),
            phase: None,
        };

        let window = OpeningSpec {
            id: "WIN-01".to_owned(),
            guid: ElementGuid::from_seed(b"wall-win-01"),
            host_wall_id: "WALL-01".to_owned(),
            kind: OpeningKind::Window {
                glazing_ratio: 0.85,
                openable_vent_ratio: 0.5,
            },
            offset_along_m: 2.4,
            width_m: 1.2,
            sill_m: 0.9,
            head_m: 2.1,
            frame_depth_m: 0.10,
            rate_code: "ISO-WIN-ALUM".to_owned(),
            phase: None,
        };

        WallSpec {
            id: "WALL-01".to_owned(),
            guid: ElementGuid::from_seed(b"wall-spec-01"),
            start: [0.0, 0.0],
            end: [6.0, 0.0],
            base_anchor: DatumAnchor::LevelDatum {
                level_id: NodeId(1),
                elevation_offset_m: 0.0,
            },
            top_anchor: None,
            start_grid: None,
            end_grid: None,
            base_elevation_m: 0.0,
            height_m: 3.0,
            assembly,
            openings: vec![window, door],
            work_section: aecr_cost::WorkSection::BrickworkAndBlockwork,
            rate_code: "ISO-BRK-115".to_owned(),
            phase: None,
        }
    }

    #[test]
    fn wall_with_window_and_door_brep_boq_and_codes() -> Result<(), ArchError> {
        let wall = sample_wall();
        assert!((wall.assembly.total_thickness_m() - 0.155).abs() < 1e-12);

        let built = wall.build_brep()?;
        let rep = built.model.check_manifold_and_euler(built.solid)?;
        assert_eq!(rep.genus, 1);
        assert_eq!(rep.inner_loops, 2);
        assert_eq!(built.histories.len(), 2);
        for hist in &built.histories {
            assert!(!hist.faces.is_empty());
            assert!(!hist.edges.is_empty());
        }

        let inner_loop_faces = built
            .model
            .faces
            .iter()
            .filter(|(_, f)| f.inner_loops.len() == 1)
            .count();
        assert_eq!(inner_loop_faces, 2);

        let expected_vol = (6.0 * 3.0 - 1.2 * 1.2 - 0.9 * 2.1) * 0.155;
        assert!((rep.volume - expected_vol).abs() < 1e-9);

        // Compile building BOQ with > 0.50 m2 deduction for both window (1.44 m2) and door (1.89 m2).
        let book = RateBook::builtin_pack("iso/generic")?;
        let compiler = BoqCompiler::new(book, RegionCode::default_region());
        let cost_inputs = wall.to_cost_inputs(Some(NodeId(10)));
        assert_eq!(cost_inputs.len(), 3);
        let boq = compiler.compile("Wall + Openings", &cost_inputs)?;
        let wall_line = boq
            .lines
            .iter()
            .find(|l| l.rate_code == "ISO-BRK-115")
            .ok_or_else(|| ArchError::InvalidDimensions("missing wall BOQ line".to_owned()))?;
        assert!((wall_line.gross_qty - 18.0).abs() < 1e-9);
        assert!((wall_line.deducted_qty - 3.33).abs() < 1e-9);
        assert!((wall_line.net_qty - 14.67).abs() < 1e-9);
        assert_eq!(wall_line.amount_minor, 46_944);
        assert_eq!(boq.total_minor, 129_944);

        // Evaluate door via aecr-codes ComplianceEngine.
        let door_input = wall.openings[1]
            .to_code_door_input(Some(NodeId(11)))
            .ok_or_else(|| ArchError::InvalidDimensions("expected DoorInput".to_owned()))?;
        let comp_in = BuildingComplianceInput {
            project_name: "Wall Door Compliance".to_owned(),
            jurisdiction: JurisdictionId::iso_baseline(),
            local_authority: AuthorityId::default_authority(),
            purpose_group: PurposeGroup::Office,
            topmost_occupied_floor_m: 0.0,
            sprinklered: false,
            has_fire_lift: false,
            has_dry_riser: false,
            has_wet_riser: false,
            compartments: Vec::new(),
            escape_routes: Vec::new(),
            staircases: Vec::new(),
            doors: vec![door_input],
            corridors: Vec::new(),
            ramps: Vec::new(),
            accessible_toilets: Vec::new(),
            habitable_rooms: Vec::new(),
        };
        let pack = StatutoryRulePack::builtin("iso-baseline")?;
        let code_rep = ComplianceEngine::evaluate(&comp_in, &pack)?;
        let dr_finding = code_rep
            .findings
            .iter()
            .find(|f| f.element_id.as_deref() == Some("DR-01"));
        assert_eq!(dr_finding.map(|f| f.severity), Some(Severity::Pass));
        assert_eq!(
            dr_finding.map(|f| f.rule_id.as_str()),
            Some("ACCESSIBILITY_DOOR_CLEAR_WIDTH")
        );

        // Insert into PIG graph and verify datum resolution.
        let mut graph = PigGraph::new();
        graph.insert_node(PigNode {
            id: NodeId(1),
            guid: ElementGuid::from_seed(b"level-01"),
            name: "Level 01".to_owned(),
            kind: NodeKind::Datum,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::Level {
                elevation_m: 3.5,
                name: "L01".to_owned(),
            },
            content_hash: ContentHash::ZERO,
        })?;
        let mut anchored_wall = wall.clone();
        anchored_wall.resolve_datums(&graph)?;
        assert!((anchored_wall.base_elevation_m - 3.5).abs() < 1e-12);
        let wall_node = anchored_wall.to_pig_node(NodeId(10), vec![NodeId(1)])?;
        graph.insert_node(wall_node)?;
        assert!(graph.get(NodeId(10)).is_some());
        Ok(())
    }

    #[test]
    fn wall_rejects_overlapping_openings_and_empty_assembly() {
        let mut wall = sample_wall();
        wall.openings[1].offset_along_m = 2.6;
        assert!(matches!(
            wall.build_brep(),
            Err(ArchError::OverlappingOpenings { .. })
        ));

        let mut empty_asm = sample_wall();
        empty_asm.assembly.layers.clear();
        assert!(matches!(
            empty_asm.build_brep(),
            Err(ArchError::InvalidLayerAssembly(_))
        ));
    }

    #[test]
    fn phased_openings_overlap_and_build_brep_for_phase() -> Result<(), ArchError> {
        let mut wall = sample_wall();
        wall.openings.clear();

        let existing_door = OpeningSpec {
            id: "DR-OLD".to_owned(),
            guid: ElementGuid::from_seed(b"phased-door-old"),
            host_wall_id: "WALL-01".to_owned(),
            kind: OpeningKind::Door {
                swing: DoorSwing::LeftIn,
                is_main_entrance: true,
                leaf_clear_width_mm: 920.0,
            },
            offset_along_m: 1.5,
            width_m: 1.0,
            sill_m: 0.0,
            head_m: 2.1,
            frame_depth_m: 0.155,
            rate_code: "ISO-DOOR-TIMBER".to_owned(),
            phase: Some(NodePhase {
                created: PhaseId::EXISTING,
                demolished: Some(PhaseId::NEW_CONSTRUCTION),
            }),
        };

        let new_window_same_span = OpeningSpec {
            id: "WIN-NEW".to_owned(),
            guid: ElementGuid::from_seed(b"phased-win-new"),
            host_wall_id: "WALL-01".to_owned(),
            kind: OpeningKind::Window {
                glazing_ratio: 0.85,
                openable_vent_ratio: 0.50,
            },
            offset_along_m: 1.5,
            width_m: 1.4,
            sill_m: 0.9,
            head_m: 2.1,
            frame_depth_m: 0.10,
            rate_code: "ISO-WIN-ALUM".to_owned(),
            phase: Some(NodePhase {
                created: PhaseId::NEW_CONSTRUCTION,
                demolished: Some(PhaseId(2)),
            }),
        };

        // Same-phase overlapping openings must be rejected.
        let mut same_phase_wall = wall.clone();
        let mut overlap_same = new_window_same_span.clone();
        overlap_same.id = "WIN-SAME-PHASE".to_owned();
        same_phase_wall.openings = vec![new_window_same_span.clone(), overlap_same];
        assert!(matches!(
            same_phase_wall.validate(),
            Err(ArchError::OverlappingOpenings { .. })
        ));

        // Unphased + phased overlapping openings must be rejected.
        let mut mixed_phase_wall = wall.clone();
        let mut unphased = new_window_same_span.clone();
        unphased.id = "WIN-UNPHASED".to_owned();
        unphased.phase = None;
        mixed_phase_wall.openings = vec![new_window_same_span.clone(), unphased];
        assert!(matches!(
            mixed_phase_wall.validate(),
            Err(ArchError::OverlappingOpenings { .. })
        ));

        // Non-overlapping phases (demolished at NEW_CONSTRUCTION, replacement created at NEW_CONSTRUCTION) pass.
        wall.openings = vec![existing_door, new_window_same_span];
        wall.validate()?;

        let built_existing = wall.build_brep_for_phase(PhaseId::EXISTING)?;
        let rep_existing = built_existing
            .model
            .check_manifold_and_euler(built_existing.solid)?;
        // Floor-flush door creates a U-notch along the bottom edge (genus 0), while subtracting its exact volume.
        assert_eq!(rep_existing.genus, 0);
        assert_eq!(rep_existing.inner_loops, 0);
        assert_eq!(built_existing.histories.len(), 1);
        let expected_vol_existing = (6.0 * 3.0 - 1.0 * 2.1) * 0.155;
        assert!((rep_existing.volume - expected_vol_existing).abs() < 1e-9);

        let built_new = wall.build_brep_for_phase(PhaseId::NEW_CONSTRUCTION)?;
        let rep_new = built_new.model.check_manifold_and_euler(built_new.solid)?;
        assert_eq!(rep_new.genus, 1);
        assert_eq!(rep_new.inner_loops, 2);
        assert_eq!(built_new.histories.len(), 1);
        let expected_vol_new = (6.0 * 3.0 - 1.4 * 1.2) * 0.155;
        assert!((rep_new.volume - expected_vol_new).abs() < 1e-9);

        // In Phase 2, both phased openings are demolished -> solid wall with 0 cutouts.
        let built_phase2 = wall.build_brep_for_phase(PhaseId(2))?;
        let rep_phase2 = built_phase2
            .model
            .check_manifold_and_euler(built_phase2.solid)?;
        assert_eq!(rep_phase2.genus, 0);
        assert_eq!(rep_phase2.inner_loops, 0);
        assert!(built_phase2.histories.is_empty());
        assert!((rep_phase2.volume - 6.0 * 3.0 * 0.155).abs() < 1e-9);
        Ok(())
    }
}
