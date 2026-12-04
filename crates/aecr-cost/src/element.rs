//! Takeoff input DTOs and `aecr-pig` node conversion helpers for 1:1 BIM traceability.

use aecr_pig::{ElementGuid, NodeId, NodePayload, PigNode};
use serde::{Deserialize, Serialize};

use crate::building::{WorkSection, ensure_positive_finite};
use crate::civil::CivilClass;
use crate::error::CostError;
use crate::units::{MeasureUnit, MeasurementStandard};

/// Rectangular opening or structural void cutout evaluated against opening deduction thresholds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpeningCutout {
    /// Stable opening or void identifier for audit trails.
    pub opening_id: String,
    /// Opening width in meters (`m`).
    pub width_m: f64,
    /// Opening height (or length in plan) in meters (`m`).
    pub height_m: f64,
}

/// Wall, partition, plastering, or painting elevation takeoff (`m2`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WallTakeoff {
    /// Building work section (for example, `BrickworkAndBlockwork`, `PlasteringAndFinishes`, `Painting`).
    pub work_section: WorkSection,
    /// Gross wall length in meters (`m`).
    pub length_m: f64,
    /// Gross wall height in meters (`m`).
    pub height_m: f64,
    /// Wall thickness in meters (`m`).
    pub thickness_m: f64,
    /// Hosted door, window, or service openings evaluated under opening deduction rules.
    pub openings: Vec<OpeningCutout>,
}

/// Slab concrete (`m3`) or soffit-plus-edge formwork (`m2`) takeoff.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlabTakeoff {
    /// Building work section (`ConcreteWork` or `Formwork`).
    pub work_section: WorkSection,
    /// Gross slab plan area in square meters (`m2`).
    pub area_m2: f64,
    /// Slab structural thickness in meters (`m`).
    pub thickness_m: f64,
    /// Slab exposed perimeter length in meters (`m`) used for edge formwork.
    pub perimeter_m: f64,
    /// Measures soffit + edge formwork (`m2`) when `true` or `work_section == Formwork`.
    pub measure_formwork: bool,
    /// Structural slab voids evaluated under opening deduction rules.
    pub voids: Vec<OpeningCutout>,
}

/// Steel bar reinforcement takeoff (`tonne`) priced by ISO 6935-2 / BS 4449 nominal mass.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RebarTakeoff {
    /// Nominal bar diameter in millimeters (`6, 8, 10, 12, 16, 20, 25, 32, 40`).
    pub bar_diameter_mm: u32,
    /// Cut length of one bar before lap allowance in meters (`m`).
    pub bar_length_m: f64,
    /// Total number of identical bars.
    pub bar_count: u32,
    /// Multiplicative lap and wastage factor (`>= 1.0`, for example `1.0` or `1.10`).
    pub lap_factor: f64,
}

/// Enumerated building component takeoff (`nr`), such as doors, windows, or sanitary fittings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FittingTakeoff {
    /// Building work section classifying this fitting.
    pub work_section: WorkSection,
    /// Number of units (`nr`).
    pub count: u32,
}

/// Linear building trim, skirting, kerb, or service run takeoff (`m`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinearTakeoff {
    /// Building work section classifying this linear item.
    pub work_section: WorkSection,
    /// Linear length in meters (`m`).
    pub length_m: f64,
}

/// Civil earthworks cut or fill takeoff (`m3`) under Civil Class E.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EarthworkTakeoff {
    /// `true` for excavation/cut; `false` for filling/embankment.
    pub is_cut: bool,
    /// Earthwork volume in cubic meters (`m3`).
    pub volume_m3: f64,
}

/// Depth-banded civil pipe trench takeoff (`m`) under Civil Class I/K.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PipeTrenchTakeoff {
    /// Civil work class (`ClassI` for pipes or `ClassK` for culverts/ancillaries).
    pub civil_class: CivilClass,
    /// Nominal internal pipe diameter in millimeters (`mm`).
    pub dn_mm: u32,
    /// Trench invert depth below ground/formation in meters (`m`).
    pub invert_depth_m: f64,
    /// Pipeline length in meters (`m`).
    pub length_m: f64,
}

/// Civil road corridor layer or kerb takeoff (`m`, `m2`, or `m3`) under Civil Class R.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoadCorridorTakeoff {
    /// Target measurement unit (`M` for kerbs, `M2` for surfaces, `M3` for premix volume).
    pub unit: MeasureUnit,
    /// Corridor centerline length in meters (`m`).
    pub length_m: f64,
    /// Carriageway width in meters (`m`, required for `M2` and `M3`).
    pub width_m: f64,
    /// Layer thickness in meters (`m`, required for `M3`).
    pub thickness_m: f64,
}

/// Typed takeoff geometry/quantity payload for an [`ElementInput`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ElementKind {
    /// Building wall, partition, plastering, or painting area (`m2`).
    Wall(WallTakeoff),
    /// Concrete slab (`m3`) or formwork (`m2`).
    Slab(SlabTakeoff),
    /// Steel bar reinforcement (`tonne`).
    Rebar(RebarTakeoff),
    /// Counted door, window, or MEP fitting (`nr`).
    Fitting(FittingTakeoff),
    /// Linear building item (`m`).
    Linear(LinearTakeoff),
    /// Civil Class E earthwork cut/fill (`m3`).
    Earthwork(EarthworkTakeoff),
    /// Civil Class I/K depth-banded pipe trench (`m`).
    PipeTrench(PipeTrenchTakeoff),
    /// Civil Class R roadwork layer or kerb (`m`, `m2`, or `m3`).
    RoadCorridor(RoadCorridorTakeoff),
    /// Civil stormwater drainage channel or culvert (`m`).
    Drainage {
        /// Civil work class (typically `ClassK`).
        civil_class: CivilClass,
        /// Linear drain length in meters (`m`).
        length_m: f64,
    },
}

/// Cost takeoff input element linked to `aecr-pig` node and IFC GlobalId identifiers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ElementInput {
    /// Stable application-level element identifier.
    pub element_id: String,
    /// Optional Parametric Intent Graph node identifier for 1:1 traceability.
    pub node_id: Option<NodeId>,
    /// Optional 22-character buildingSMART IFC GlobalId for 1:1 BIM traceability.
    pub global_id: Option<ElementGuid>,
    /// Rate code referencing a [`RateBook`](crate::rates::RateBook) entry.
    pub rate_code: String,
    /// Optional BOQ description override (falls back to the rate book description when empty).
    pub description: String,
    /// Typed takeoff geometry payload.
    pub kind: ElementKind,
}

impl ElementInput {
    /// Returns the governing [`MeasurementStandard`] category for this element's payload variant.
    #[inline]
    pub const fn standard(&self) -> MeasurementStandard {
        match &self.kind {
            ElementKind::Wall(_)
            | ElementKind::Slab(_)
            | ElementKind::Rebar(_)
            | ElementKind::Fitting(_)
            | ElementKind::Linear(_) => MeasurementStandard::Building,
            ElementKind::Earthwork(_)
            | ElementKind::PipeTrench(_)
            | ElementKind::RoadCorridor(_)
            | ElementKind::Drainage { .. } => MeasurementStandard::Civil,
        }
    }

    pub(crate) fn trace_ids(&self) -> (Vec<String>, Vec<String>) {
        let global_ids = self
            .global_id
            .iter()
            .map(|g| g.as_str().to_owned())
            .collect();
        (vec![self.element_id.clone()], global_ids)
    }
}

/// Converts an [`aecr_pig::PigNode`] with [`NodePayload::BoxSolid`] into an [`ElementInput`].
pub fn from_pig_box_node(
    node: &PigNode,
    rate_code: &str,
    work_section: WorkSection,
) -> Result<ElementInput, CostError> {
    let element_id = if node.name.trim().is_empty() {
        format!("pig-node-{}", node.id.get())
    } else {
        node.name.clone()
    };

    let NodePayload::BoxSolid { origin: _, size } = &node.payload else {
        return Err(CostError::InvalidGeometry {
            element_id,
            reason: "from_pig_box_node requires NodePayload::BoxSolid".to_owned(),
        });
    };

    let dx = ensure_positive_finite(&element_id, "box.size[0]", size[0])?;
    let dy = ensure_positive_finite(&element_id, "box.size[1]", size[1])?;
    let dz = ensure_positive_finite(&element_id, "box.size[2]", size[2])?;

    let kind = match work_section {
        WorkSection::ConcreteWork | WorkSection::ExcavationAndEarthwork | WorkSection::Formwork => {
            ElementKind::Slab(SlabTakeoff {
                work_section,
                area_m2: dx * dy,
                thickness_m: dz,
                perimeter_m: 2.0 * (dx + dy),
                measure_formwork: work_section == WorkSection::Formwork,
                voids: Vec::new(),
            })
        }
        WorkSection::BrickworkAndBlockwork
        | WorkSection::PlasteringAndFinishes
        | WorkSection::Painting
        | WorkSection::Roofing
        | WorkSection::Glazing => ElementKind::Wall(WallTakeoff {
            work_section,
            length_m: dx.max(dy),
            height_m: dz,
            thickness_m: dx.min(dy),
            openings: Vec::new(),
        }),
        WorkSection::Piling => ElementKind::Linear(LinearTakeoff {
            work_section,
            length_m: dz,
        }),
        WorkSection::CarpentryAndJoinery | WorkSection::Metalwork | WorkSection::PlumbingAndMep => {
            ElementKind::Fitting(FittingTakeoff {
                work_section,
                count: 1,
            })
        }
        WorkSection::Preliminaries | WorkSection::Reinforcement => {
            return Err(CostError::InvalidGeometry {
                element_id,
                reason: format!(
                    "cannot derive {work_section} takeoff directly from BoxSolid dimensions"
                ),
            });
        }
    };

    Ok(ElementInput {
        element_id,
        node_id: Some(node.id),
        global_id: Some(node.guid.clone()),
        rate_code: rate_code.to_owned(),
        description: String::new(),
        kind,
    })
}

#[cfg(test)]
mod tests {
    use aecr_pig::{ContentHash, ElementGuid, NodeId, NodeKind, NodePayload, PigNode};

    use super::{ElementKind, from_pig_box_node};
    use crate::building::{WorkSection, measure_building};
    use crate::error::CostError;
    use crate::units::{MeasureUnit, MeasurementConfig, MeasurementStandard};

    #[test]
    fn converts_pig_box_solid_to_wall_and_slab_takeoff() -> Result<(), CostError> {
        let cfg = MeasurementConfig::default();
        let wall_node = PigNode {
            id: NodeId(7),
            guid: ElementGuid::from_seed(b"grid-a-wall-01"),
            name: "wall-grid-a".to_owned(),
            kind: NodeKind::SolidFeature,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::BoxSolid {
                origin: [0.0, 0.0, 0.0],
                size: [6.0, 0.115, 3.0],
            },
            content_hash: ContentHash::ZERO,
        };

        let wall_input = from_pig_box_node(
            &wall_node,
            "ISO-BRK-115",
            WorkSection::BrickworkAndBlockwork,
        )?;
        assert_eq!(wall_input.standard(), MeasurementStandard::Building);
        assert_eq!(wall_input.node_id, Some(NodeId(7)));
        assert_eq!(
            wall_input.global_id.as_ref().map(|g| g.as_str()),
            Some(wall_node.guid.as_str())
        );

        let wall_qty = measure_building(&wall_input, &cfg)?;
        assert_eq!(wall_qty.unit, MeasureUnit::M2);
        assert!((wall_qty.net_qty - 18.0).abs() < 1e-9);

        let slab_node = PigNode {
            id: NodeId(8),
            guid: ElementGuid::from_seed(b"slab-l1-01"),
            name: "slab-level-01".to_owned(),
            kind: NodeKind::SolidFeature,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::BoxSolid {
                origin: [0.0, 0.0, 3.0],
                size: [8.0, 5.0, 0.25],
            },
            content_hash: ContentHash::ZERO,
        };

        let slab_input = from_pig_box_node(&slab_node, "ISO-CONC-C25", WorkSection::ConcreteWork)?;
        assert!(matches!(slab_input.kind, ElementKind::Slab(_)));
        let slab_qty = measure_building(&slab_input, &cfg)?;
        assert_eq!(slab_qty.unit, MeasureUnit::M3);
        assert!((slab_qty.net_qty - 10.0).abs() < 1e-9);

        let non_box_node = PigNode {
            id: NodeId(9),
            guid: ElementGuid::from_seed(b"param-9"),
            name: "height-param".to_owned(),
            kind: NodeKind::Parameter,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: NodePayload::ScalarParam {
                value: 3.0,
                unit: "m".to_owned(),
            },
            content_hash: ContentHash::ZERO,
        };
        assert!(matches!(
            from_pig_box_node(&non_box_node, "ISO-CONC-C25", WorkSection::ConcreteWork),
            Err(CostError::InvalidGeometry { .. })
        ));
        Ok(())
    }
}
