//! Floor and suspended roof slabs with structural shaft voids, B-Rep cutouts, and quantity takeoff.

use aecr_cost::{ElementInput, ElementKind, OpeningCutout, SlabTakeoff, WorkSection};
use aecr_pig::{
    ContentHash, DatumAnchor, ElementGuid, NodeId, NodeKind, NodePayload, PigGraph, PigNode,
};
use cadr::brep::{BrepModel, EvolutionHistory, SolidId, TopologyReport};
use serde::{Deserialize, Serialize};

use crate::error::ArchError;
use crate::geom::{
    make_prism_at, polygon_area_and_perimeter_2d, subtract_cutters, validate_simple_polygon_2d,
};
use crate::opening::SkylightSpec;
use crate::wall::resolve_level_anchor;

const VOID_CUTTER_MARGIN_M: f64 = 0.10;

/// Closed 2D polygon describing a structural shaft, stair opening, or service void in a slab.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlabVoid {
    /// Human-readable void identifier (for example, `"SHAFT-01"`).
    pub id: String,
    /// Simple 2D boundary polygon `[x, y]` in plan meters (`m`).
    pub polygon_2d: Vec<[f64; 2]>,
}

/// Evaluated B-Rep slab solid, topology report, and void subtraction evolution histories.
#[derive(Debug, Clone)]
pub struct BuiltSlab {
    /// Exact rational B-Rep model owning `solid`.
    pub model: BrepModel,
    /// Handle to the evaluated slab solid inside `model`.
    pub solid: SolidId,
    /// Manifold, Euler-Poincare, volume, and surface area report for `solid`.
    pub report: TopologyReport,
    /// Per-void Boolean subtraction evolution history records.
    pub histories: Vec<EvolutionHistory>,
}

/// Parametric specification of a horizontal architectural or structural slab with voids.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlabSpec {
    /// Human-readable slab identifier (for example, `"SLAB-L01"`).
    pub id: String,
    /// Persistent 22-character buildingSMART IFC GlobalId.
    pub guid: ElementGuid,
    /// Semantic datum anchor binding the slab top surface elevation.
    pub level_anchor: DatumAnchor,
    /// Top-of-slab elevation in world meters (`m`).
    pub elevation_m: f64,
    /// Slab structural or finish thickness extending downward in meters (`m`).
    pub thickness_m: f64,
    /// Simple 2D outer boundary polygon `[x, y]` in plan meters (`m`).
    pub boundary_2d: Vec<[f64; 2]>,
    /// Floor penetrations and shaft voids subtracted from the slab solid.
    pub voids: Vec<SlabVoid>,
    /// `true` for load-bearing structural slabs; `false` for non-structural screeds/toppings.
    pub is_structural: bool,
    /// Schedule rate code for the slab volume (for example, `"ISO-CONC-C25"`).
    pub rate_code: String,
    /// Optional schedule rate code for soffit and edge formwork (`"ISO-FORM-SOFFIT"`).
    pub formwork_rate_code: Option<String>,
    /// Hosted roof/floor skylights subtracted from the slab solid and emitted as glazing items.
    #[serde(default)]
    pub skylights: Vec<SkylightSpec>,
}

impl SlabSpec {
    /// Resolves `level_anchor` against `graph` and updates `elevation_m` when level-anchored.
    pub fn resolve_datums(&mut self, graph: &PigGraph) -> Result<(), ArchError> {
        if let Some(elev) = resolve_level_anchor(graph, &self.level_anchor)? {
            self.elevation_m = elev;
        }
        Ok(())
    }

    /// Validates slab elevation, thickness, outer boundary polygon, and all void polygons.
    pub fn validate(&self) -> Result<(), ArchError> {
        if self.id.trim().is_empty() {
            return Err(ArchError::InvalidDimensions(
                "slab id must not be empty".to_owned(),
            ));
        }
        if !self.elevation_m.is_finite() || !self.thickness_m.is_finite() || self.thickness_m <= 0.0
        {
            return Err(ArchError::InvalidDimensions(format!(
                "slab '{}' elevation must be finite and thickness > 0 (got elev={}, t={})",
                self.id, self.elevation_m, self.thickness_m
            )));
        }
        if !(self.elevation_m - self.thickness_m).is_finite() {
            return Err(ArchError::InvalidDimensions(format!(
                "slab '{}' soffit elevation overflows finite f64",
                self.id
            )));
        }
        let _ = validate_simple_polygon_2d(&self.boundary_2d)?;
        for void in &self.voids {
            if void.id.trim().is_empty() {
                return Err(ArchError::InvalidDimensions(
                    "slab void id must not be empty".to_owned(),
                ));
            }
            let _ = validate_simple_polygon_2d(&void.polygon_2d)?;
        }
        for skylight in &self.skylights {
            skylight.validate()?;
        }
        Ok(())
    }

    /// Returns total horizontal skylight daylight area hosted by this slab in square meters (`m2`).
    pub fn skylight_daylight_area_m2(&self) -> f64 {
        self.skylights
            .iter()
            .map(SkylightSpec::daylight_area_m2)
            .sum()
    }

    /// Extrudes `[elevation_m - thickness_m, elevation_m]`, subtracts all voids and hosted
    /// skylights cleanly, and verifies manifoldness and Euler-Poincare invariants.
    pub fn build_brep(&self) -> Result<BuiltSlab, ArchError> {
        self.validate()?;
        let z_base = self.elevation_m - self.thickness_m;

        let mut base_model = BrepModel::new();
        let base_solid =
            make_prism_at(&mut base_model, &self.boundary_2d, z_base, self.thickness_m)?;

        let cutter_z = z_base - VOID_CUTTER_MARGIN_M;
        let cutter_h = self.thickness_m + 2.0 * VOID_CUTTER_MARGIN_M;
        let mut cutters = Vec::with_capacity(self.voids.len() + self.skylights.len());
        for void in &self.voids {
            let mut cutter_model = BrepModel::new();
            let cutter_solid =
                make_prism_at(&mut cutter_model, &void.polygon_2d, cutter_z, cutter_h)?;
            cutters.push((cutter_model, cutter_solid));
        }
        for skylight in &self.skylights {
            let mut cutter_model = BrepModel::new();
            let cutter_solid = make_prism_at(
                &mut cutter_model,
                &skylight.footprint_2d(),
                cutter_z,
                cutter_h,
            )?;
            cutters.push((cutter_model, cutter_solid));
        }

        let (model, solid, histories) = subtract_cutters(base_model, base_solid, &cutters)?;
        let report = model.check_manifold_and_euler(solid)?;

        Ok(BuiltSlab {
            model,
            solid,
            report,
            histories,
        })
    }

    /// Converts this [`SlabSpec`] into a [`PigNode`] carrying `level_anchor` and JSON payload.
    pub fn to_pig_node(&self, node_id: NodeId, inputs: Vec<NodeId>) -> Result<PigNode, ArchError> {
        self.validate()?;
        let value = serde_json::to_value(self)?;
        Ok(PigNode {
            id: node_id,
            guid: self.guid.clone(),
            name: self.id.clone(),
            kind: NodeKind::SolidFeature,
            inputs,
            anchors: vec![self.level_anchor.clone()],
            payload: NodePayload::CustomJson(value),
            content_hash: ContentHash::ZERO,
        })
    }

    /// Emits building concrete (`m3`), optional formwork (`m2`), and hosted skylight glazing (`m2`)
    /// [`ElementInput`] items with void and skylight cutouts evaluated under the configured opening
    /// deduction threshold.
    pub fn to_cost_inputs(&self, node_id: Option<NodeId>) -> Vec<ElementInput> {
        let (area_m2, perimeter_m) =
            polygon_area_and_perimeter_2d(&self.boundary_2d).unwrap_or((0.0, 0.0));
        let mut voids: Vec<OpeningCutout> = self.voids.iter().map(void_to_opening_cutout).collect();
        voids.extend(self.skylights.iter().map(SkylightSpec::to_opening_cutout));

        let mut inputs = Vec::with_capacity(
            (if self.formwork_rate_code.is_some() {
                2
            } else {
                1
            }) + self.skylights.len(),
        );
        inputs.push(ElementInput {
            element_id: self.id.clone(),
            node_id,
            global_id: Some(self.guid.clone()),
            rate_code: self.rate_code.clone(),
            description: String::new(),
            kind: ElementKind::Slab(SlabTakeoff {
                work_section: WorkSection::ConcreteWork,
                area_m2,
                thickness_m: self.thickness_m,
                perimeter_m,
                measure_formwork: false,
                voids: voids.clone(),
            }),
        });

        if let Some(fw_rate) = &self.formwork_rate_code {
            inputs.push(ElementInput {
                element_id: format!("{}-formwork", self.id),
                node_id,
                global_id: Some(self.guid.clone()),
                rate_code: fw_rate.clone(),
                description: String::new(),
                kind: ElementKind::Slab(SlabTakeoff {
                    work_section: WorkSection::Formwork,
                    area_m2,
                    thickness_m: self.thickness_m,
                    perimeter_m,
                    measure_formwork: true,
                    voids,
                }),
            });
        }

        for skylight in &self.skylights {
            inputs.push(skylight.to_cost_input(node_id));
        }

        inputs
    }
}

fn void_to_opening_cutout(void: &SlabVoid) -> OpeningCutout {
    let (area, _) = polygon_area_and_perimeter_2d(&void.polygon_2d).unwrap_or((0.0, 0.0));
    let (width_m, height_m) = if let Some((dx, dy)) = bbox_dims(&void.polygon_2d)
        && area > 0.0
        && (dx * dy - area).abs() <= 1e-12 * area
    {
        (dx, dy)
    } else {
        (area, 1.0)
    };
    OpeningCutout {
        opening_id: void.id.clone(),
        width_m,
        height_m,
    }
}

fn bbox_dims(poly: &[[f64; 2]]) -> Option<(f64, f64)> {
    let first = poly.first()?;
    let (mut min_x, mut max_x) = (first[0], first[0]);
    let (mut min_y, mut max_y) = (first[1], first[1]);
    for p in poly.iter().skip(1) {
        min_x = min_x.min(p[0]);
        max_x = max_x.max(p[0]);
        min_y = min_y.min(p[1]);
        max_y = max_y.max(p[1]);
    }
    Some((max_x - min_x, max_y - min_y))
}

#[cfg(test)]
mod tests {
    use aecr_cost::{
        BoqCompiler, MeasureUnit, MeasurementConfig, RateBook, RegionCode, WorkSection,
        measure_building,
    };
    use aecr_pig::{DatumAnchor, ElementGuid, NodeId};

    use super::{SlabSpec, SlabVoid};
    use crate::error::ArchError;
    use crate::opening::SkylightSpec;

    #[test]
    fn slab_with_shaft_void_brep_and_cost() -> Result<(), ArchError> {
        let slab = SlabSpec {
            id: "SLAB-L01".to_owned(),
            guid: ElementGuid::from_seed(b"slab-l01"),
            level_anchor: DatumAnchor::LevelDatum {
                level_id: NodeId(1),
                elevation_offset_m: 0.0,
            },
            elevation_m: 3.5,
            thickness_m: 0.20,
            boundary_2d: vec![[0.0, 0.0], [8.0, 0.0], [8.0, 6.0], [0.0, 6.0]],
            voids: vec![SlabVoid {
                id: "SHAFT-LIFT".to_owned(),
                polygon_2d: vec![[3.0, 2.0], [5.0, 2.0], [5.0, 4.0], [3.0, 4.0]],
            }],
            is_structural: true,
            rate_code: "ISO-CONC-C25".to_owned(),
            formwork_rate_code: Some("ISO-FORM-SOFFIT".to_owned()),
            skylights: Vec::new(),
        };

        let built = slab.build_brep()?;
        let rep = built.model.check_manifold_and_euler(built.solid)?;
        assert_eq!(rep.genus, 1);
        assert_eq!(rep.inner_loops, 2);
        assert_eq!(built.histories.len(), 1);
        // Gross = 48 m2, void = 4 m2 => net area = 44 m2 => vol = 44 * 0.20 = 8.80 m3.
        assert!((rep.volume - 8.80).abs() < 1e-9);

        let cost_inputs = slab.to_cost_inputs(Some(NodeId(20)));
        assert_eq!(cost_inputs.len(), 2);

        let book = RateBook::builtin_pack("iso/generic")?;
        let compiler = BoqCompiler::new(book, RegionCode::default_region());
        let boq = compiler.compile("Slab With Shaft", &cost_inputs)?;
        assert_eq!(boq.lines.len(), 2);

        let conc = boq
            .lines
            .iter()
            .find(|l| l.rate_code == "ISO-CONC-C25")
            .ok_or_else(|| ArchError::InvalidDimensions("missing concrete line".to_owned()))?;
        assert_eq!(conc.unit, MeasureUnit::M3);
        assert!((conc.gross_qty - 9.6).abs() < 1e-9);
        assert!((conc.deducted_qty - 0.8).abs() < 1e-9);
        assert!((conc.net_qty - 8.8).abs() < 1e-9);
        assert_eq!(conc.amount_minor, 127_600);

        let form = boq
            .lines
            .iter()
            .find(|l| l.rate_code == "ISO-FORM-SOFFIT")
            .ok_or_else(|| ArchError::InvalidDimensions("missing formwork line".to_owned()))?;
        assert_eq!(form.unit, MeasureUnit::M2);
        // Gross formwork = 48.0 + 28.0 * 0.20 = 53.60 m2; deducted void = 4.0 m2; net = 49.60 m2.
        assert!((form.gross_qty - 53.6).abs() < 1e-9);
        assert!((form.deducted_qty - 4.0).abs() < 1e-9);
        assert!((form.net_qty - 49.6).abs() < 1e-9);
        assert_eq!(form.amount_minor, 138_880);
        assert_eq!(boq.total_minor, 266_480);
        Ok(())
    }

    #[test]
    fn slab_hosted_skylight_reduces_volume_and_emits_cost_takeoff() -> Result<(), ArchError> {
        let base = SlabSpec {
            id: "SLAB-ROOF-01".to_owned(),
            guid: ElementGuid::from_seed(b"slab-roof-sky-01"),
            level_anchor: DatumAnchor::LevelDatum {
                level_id: NodeId(2),
                elevation_offset_m: 0.0,
            },
            elevation_m: 6.5,
            thickness_m: 0.25,
            boundary_2d: vec![[0.0, 0.0], [10.0, 0.0], [10.0, 8.0], [0.0, 8.0]],
            voids: Vec::new(),
            is_structural: true,
            rate_code: "ISO-CONC-C25".to_owned(),
            formwork_rate_code: None,
            skylights: Vec::new(),
        };
        let orig_vol = base.build_brep()?.report.volume;

        let mut with_sky = base;
        with_sky.skylights.push(SkylightSpec {
            id: "SKY-SLAB-01".to_owned(),
            guid: ElementGuid::from_seed(b"slab-sky-01"),
            center_xy_m: [5.0, 4.0],
            width_m: 2.0,
            length_m: 1.5,
            curb_height_m: 0.20,
            u_value_w_m2k: 1.2,
        });

        let built = with_sky.build_brep()?;
        let rep = built.model.check_manifold_and_euler(built.solid)?;
        assert_eq!(rep.genus, 1);
        assert_eq!(rep.inner_loops, 2);
        let opening_vol = 2.0 * 1.5 * with_sky.thickness_m;
        assert!((rep.volume - (orig_vol - opening_vol)).abs() < 1e-9);
        assert!((with_sky.skylight_daylight_area_m2() - 3.0).abs() < 1e-12);

        let cost_inputs = with_sky.to_cost_inputs(Some(NodeId(21)));
        assert_eq!(cost_inputs.len(), 2);

        let conc_qty = measure_building(&cost_inputs[0], &MeasurementConfig::default())?;
        assert_eq!(conc_qty.work_section, WorkSection::ConcreteWork);
        assert_eq!(conc_qty.unit, MeasureUnit::M3);
        assert!((conc_qty.gross_qty - orig_vol).abs() < 1e-9);
        assert!((conc_qty.deducted_qty - opening_vol).abs() < 1e-9);
        assert!((conc_qty.net_qty - (orig_vol - opening_vol)).abs() < 1e-9);

        let sky_qty = measure_building(&cost_inputs[1], &MeasurementConfig::default())?;
        assert_eq!(sky_qty.work_section, WorkSection::Glazing);
        assert_eq!(sky_qty.unit, MeasureUnit::M2);
        assert!((sky_qty.net_qty - 3.0).abs() < 1e-9);
        Ok(())
    }
}
