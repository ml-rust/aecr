//! Structural Analytical Format (SAF 2.x) JSON and CSV table exchange bridge over `aecr-pig`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use aecr_pig::physics::{
    PigBeamDistributedLoad, PigPhysicsSpec, StructuralMaterialSpec, StructuralSectionSpec,
    parse_physics_spec, resolve_node_position,
};
use aecr_pig::{ContentHash, ElementGuid, NodeId, NodeKind, PigGraph, PigNode, PigSnapshot};
use femr::core::{BeamSection, DofMask, MaterialKind};
use serde::{Deserialize, Serialize};

use crate::analytical::error::AnalyticalError;

const STEEL_S355_E_PA: f64 = 210.0e9;
const STEEL_S355_NU: f64 = 0.3;
const STEEL_S355_RHO: f64 = 7850.0;
const STEEL_S355_ALPHA: f64 = 1.2e-5;

const CONCRETE_C30_E_PA: f64 = 33.0e9;
const CONCRETE_C30_NU: f64 = 0.2;
const CONCRETE_C30_RHO: f64 = 2500.0;
const CONCRETE_C30_ALPHA: f64 = 1.0e-5;

/// SAF 2.x project metadata header (`Model` sheet).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafProject {
    /// Human-readable project or structural model title.
    pub name: String,
    /// SAF specification version string (defaults to `"2.0.0"`).
    pub saf_version: String,
    /// Unit system identifier (`"SI"` — meters, Pascals, Newtons, kilograms).
    pub system_of_units: String,
    /// Global vertical coordinate axis (`"Z"`).
    pub gcs_vertical_axis: String,
}

impl SafProject {
    /// Creates a standard SI / Z-up SAF 2.0.0 project header.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            saf_version: "2.0.0".to_owned(),
            system_of_units: "SI".to_owned(),
            gcs_vertical_axis: "Z".to_owned(),
        }
    }
}

/// SAF analytical structural node (`StructuralPointConnection`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SafPoint {
    /// Unique node identifier within the SAF model.
    pub name: String,
    /// Global `X` coordinate in meters.
    pub x_m: f64,
    /// Global `Y` coordinate in meters.
    pub y_m: f64,
    /// Global `Z` coordinate in meters.
    pub z_m: f64,
    /// Diagonal lumped nodal mass/inertia `[mx, my, mz, Ix, Iy, Iz]` (`kg`, `kg*m^2`).
    #[serde(default)]
    pub lumped_mass_kg: [f64; 6],
}

/// SAF structural material definition (`StructuralMaterial`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SafMaterial {
    /// Unique material name (for example, `"S355"` or `"C30"`).
    pub name: String,
    /// Material category (`"Steel"`, `"Concrete"`, or `"Custom"`).
    pub material_type: String,
    /// Young's modulus `E` in Pa (`> 0`).
    pub elastic_modulus_pa: f64,
    /// Poisson's ratio `nu` (`-1 < nu < 0.5`).
    pub poisson_ratio: f64,
    /// Mass density in `kg/m^3` (`>= 0`).
    pub density_kg_m3: f64,
    /// Linear coefficient of thermal expansion in `1/K`.
    #[serde(default)]
    pub thermal_coeff_per_k: f64,
}

/// Parametric cross-section shape stored on a [`SafCrossSection`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "shape", rename_all = "snake_case")]
pub enum SafSectionShape {
    /// Solid rectangular section (`width_m` along local `y`, `depth_m` along local `z`).
    Rectangular {
        /// Cross-section width in meters (`> 0`).
        width_m: f64,
        /// Cross-section depth in meters (`> 0`).
        depth_m: f64,
    },
    /// Solid circular section of `diameter_m`.
    Circular {
        /// Outer diameter in meters (`> 0`).
        diameter_m: f64,
    },
    /// Doubly-symmetric I-section.
    ISection {
        /// Overall section depth in meters (`> 0`).
        depth_m: f64,
        /// Flange width in meters (`> 0`).
        flange_width_m: f64,
        /// Flange thickness in meters (`> 0`).
        flange_thick_m: f64,
        /// Web thickness in meters (`> 0`).
        web_thick_m: f64,
    },
    /// General explicit beam section properties.
    General {
        /// Timoshenko shear correction factor along local `y`.
        ky_shear: f64,
        /// Timoshenko shear correction factor along local `z`.
        kz_shear: f64,
        /// Elastic section modulus about local `y` in `m^3`.
        zy_m3: f64,
        /// Elastic section modulus about local `z` in `m^3`.
        zz_m3: f64,
    },
}

/// SAF cross-section definition (`StructuralCrossSection`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SafCrossSection {
    /// Unique cross-section identifier.
    pub name: String,
    /// Referenced [`SafMaterial::name`].
    pub material: String,
    /// Parametric shape geometry or general shear/modulus parameters.
    pub shape: SafSectionShape,
    /// Cross-sectional area `A` in `m^2`.
    pub area_m2: f64,
    /// Strong-axis second moment of area `I_y` in `m^4`.
    pub iy_m4: f64,
    /// Weak-axis second moment of area `I_z` in `m^4`.
    pub iz_m4: f64,
    /// Saint-Venant torsion constant `J` in `m^4`.
    pub j_torsion_m4: f64,
}

/// Role classification of a 1D structural curve member in SAF.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SafMember1DType {
    /// Primarily vertical compression/bending column.
    Column,
    /// Primarily horizontal or inclined flexural beam.
    Beam,
    /// Unclassified 1D member (resolved by geometry on import).
    General,
}

/// SAF 1D analytical member (`StructuralCurveMember`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SafMember1D {
    /// Unique member name.
    pub name: String,
    /// Member structural role (`Column`, `Beam`, or `General`).
    pub member_type: SafMember1DType,
    /// Start [`SafPoint::name`].
    pub start_node: String,
    /// End [`SafPoint::name`].
    pub end_node: String,
    /// Referenced [`SafCrossSection::name`].
    pub cross_section: String,
    /// Referenced [`SafMaterial::name`].
    pub material: String,
    /// Optional local orientation reference vector.
    #[serde(default)]
    pub ref_vector: Option<[f64; 3]>,
    /// Use Timoshenko shear-deformable beam formulation when `true`.
    #[serde(default)]
    pub timoshenko: bool,
}

/// SAF nodal degree-of-freedom boundary condition (`Free` or `Rigid`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SafDofCondition {
    /// Unrestrained degree of freedom.
    Free,
    /// Fully fixed (zero displacement/rotation) degree of freedom.
    Rigid,
}

impl SafDofCondition {
    const fn from_bool(restrained: bool) -> Self {
        if restrained { Self::Rigid } else { Self::Free }
    }

    const fn is_rigid(self) -> bool {
        matches!(self, Self::Rigid)
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Free => "Free",
            Self::Rigid => "Rigid",
        }
    }
}

/// SAF nodal boundary support (`StructuralPointSupport`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafPointSupport {
    /// Unique support identifier.
    pub name: String,
    /// Target [`SafPoint::name`].
    pub node: String,
    /// Global `X` translation restraint.
    pub ux: SafDofCondition,
    /// Global `Y` translation restraint.
    pub uy: SafDofCondition,
    /// Global `Z` translation restraint.
    pub uz: SafDofCondition,
    /// Global `X` rotation restraint.
    pub rx: SafDofCondition,
    /// Global `Y` rotation restraint.
    pub ry: SafDofCondition,
    /// Global `Z` rotation restraint.
    pub rz: SafDofCondition,
}

/// SAF structural load case (`StructuralLoadCase`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SafLoadCase {
    /// Unique load case name.
    pub name: String,
    /// Scalar multiplier applied to loads in this case.
    pub load_factor: f64,
    /// Optional gravity acceleration vector `[gx, gy, gz]` in `m/s^2`.
    #[serde(default)]
    pub gravity_m_s2: Option<[f64; 3]>,
    /// Whether geometric P-Delta analysis is enabled for this load case.
    #[serde(default)]
    pub pdelta: bool,
}

/// SAF uniform distributed line load on a 1D member (`StructuralCurveAction`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SafLineLoad {
    /// Unique line load identifier.
    pub name: String,
    /// Owning [`SafLoadCase::name`].
    pub load_case: String,
    /// Target [`SafMember1D::name`].
    pub member: String,
    /// Distributed force along local `x` in `N/m`.
    pub qx_n_per_m: f64,
    /// Distributed force along local `y` in `N/m`.
    pub qy_n_per_m: f64,
    /// Distributed force along local `z` in `N/m`.
    pub qz_n_per_m: f64,
}

/// Complete SAF 2.x analytical structural model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SafModel {
    /// Project metadata header.
    pub project: SafProject,
    /// Analytical structural point connections.
    pub nodes: Vec<SafPoint>,
    /// Analytical 1D curve members (columns and beams).
    pub members_1d: Vec<SafMember1D>,
    /// Cross-section definitions referenced by `members_1d`.
    pub cross_sections: Vec<SafCrossSection>,
    /// Material definitions referenced by `cross_sections` and `members_1d`.
    pub materials: Vec<SafMaterial>,
    /// Nodal boundary supports referencing `nodes`.
    pub point_supports: Vec<SafPointSupport>,
    /// Load case definitions.
    pub load_cases: Vec<SafLoadCase>,
    /// Uniform distributed line loads referencing `load_cases` and `members_1d`.
    pub line_loads: Vec<SafLineLoad>,
}

/// CSV spreadsheet tables corresponding to standard SAF 2.x workbook sheets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafCsvTables {
    /// `StructuralPointConnection` CSV table.
    pub nodes_csv: String,
    /// `StructuralCurveMember` CSV table.
    pub members_1d_csv: String,
    /// `StructuralCrossSection` CSV table.
    pub cross_sections_csv: String,
    /// `StructuralMaterial` CSV table.
    pub materials_csv: String,
    /// `StructuralPointSupport` CSV table.
    pub point_supports_csv: String,
    /// `StructuralLoadCase` CSV table.
    pub load_cases_csv: String,
    /// `StructuralCurveAction` CSV table.
    pub line_loads_csv: String,
}

/// Exports structural elements in a [`PigSnapshot`] into a [`SafModel`].
pub fn export_pig_to_saf(
    snapshot: &PigSnapshot,
    project_name: &str,
) -> Result<SafModel, AnalyticalError> {
    let mut node_names: BTreeMap<NodeId, String> = BTreeMap::new();
    let mut used_node_names: BTreeSet<String> = BTreeSet::new();
    let mut nodes = Vec::new();
    let mut point_supports = Vec::new();

    struct RawMember<'a> {
        pig_id: NodeId,
        pig_name: &'a str,
        member_type: SafMember1DType,
        start_node: NodeId,
        end_node: NodeId,
        material: StructuralMaterialSpec,
        section: StructuralSectionSpec,
        ref_vector: Option<[f64; 3]>,
        timoshenko: bool,
    }
    struct RawLoadCase {
        name: String,
        beam_loads: Vec<PigBeamDistributedLoad>,
        gravity_m_s2: Option<[f64; 3]>,
        load_factor: f64,
        pdelta: bool,
    }

    let mut raw_members = Vec::new();
    let mut raw_load_cases = Vec::new();

    for (id, node) in &snapshot.nodes {
        let Some(spec) = parse_physics_spec(node)? else {
            continue;
        };
        match spec {
            PigPhysicsSpec::StructuralNode {
                coords_m,
                restraint,
                lumped_mass_kg,
            } => {
                let pos = resolve_node_position(snapshot, node, coords_m)?;
                let name = unique_label(&node.name, "N", *id, &mut used_node_names);
                node_names.insert(*id, name.clone());
                nodes.push(SafPoint {
                    name: name.clone(),
                    x_m: pos[0],
                    y_m: pos[1],
                    z_m: pos[2],
                    lumped_mass_kg,
                });
                if restraint != DofMask::free() {
                    point_supports.push(SafPointSupport {
                        name: format!("SUP_{name}"),
                        node: name,
                        ux: SafDofCondition::from_bool(restraint.ux),
                        uy: SafDofCondition::from_bool(restraint.uy),
                        uz: SafDofCondition::from_bool(restraint.uz),
                        rx: SafDofCondition::from_bool(restraint.rx),
                        ry: SafDofCondition::from_bool(restraint.ry),
                        rz: SafDofCondition::from_bool(restraint.rz),
                    });
                }
            }
            PigPhysicsSpec::StructuralColumn {
                start_node,
                end_node,
                material,
                section,
                ref_vector,
                timoshenko,
                ..
            } => {
                raw_members.push(RawMember {
                    pig_id: *id,
                    pig_name: &node.name,
                    member_type: SafMember1DType::Column,
                    start_node,
                    end_node,
                    material,
                    section,
                    ref_vector,
                    timoshenko,
                });
            }
            PigPhysicsSpec::StructuralBeam {
                start_node,
                end_node,
                material,
                section,
                ref_vector,
                timoshenko,
                ..
            } => {
                raw_members.push(RawMember {
                    pig_id: *id,
                    pig_name: &node.name,
                    member_type: SafMember1DType::Beam,
                    start_node,
                    end_node,
                    material,
                    section,
                    ref_vector,
                    timoshenko,
                });
            }
            PigPhysicsSpec::StructuralLoadCase {
                name,
                beam_loads,
                gravity_m_s2,
                load_factor,
                pdelta,
                ..
            } => {
                raw_load_cases.push(RawLoadCase {
                    name,
                    beam_loads,
                    gravity_m_s2,
                    load_factor,
                    pdelta,
                });
            }
            _ => {}
        }
    }

    let mut material_map: BTreeMap<String, SafMaterial> = BTreeMap::new();
    let mut section_map: BTreeMap<String, SafCrossSection> = BTreeMap::new();
    let mut member_names: BTreeMap<NodeId, String> = BTreeMap::new();
    let mut used_member_names: BTreeSet<String> = BTreeSet::new();
    let mut members_1d = Vec::with_capacity(raw_members.len());

    for raw in raw_members {
        let start_name = node_names.get(&raw.start_node).ok_or_else(|| {
            AnalyticalError::InvalidModel(format!(
                "member {} references missing structural start_node {}",
                raw.pig_id, raw.start_node
            ))
        })?;
        let end_name = node_names.get(&raw.end_node).ok_or_else(|| {
            AnalyticalError::InvalidModel(format!(
                "member {} references missing structural end_node {}",
                raw.pig_id, raw.end_node
            ))
        })?;

        let mat = material_spec_to_saf(&raw.material);
        let mat_name = mat.name.clone();
        if !material_map.contains_key(&mat_name) {
            material_map.insert(mat_name.clone(), mat);
        }

        let sec = section_spec_to_saf(&raw.section, &mat_name)?;
        let sec_name = sec.name.clone();
        if !section_map.contains_key(&sec_name) {
            section_map.insert(sec_name.clone(), sec);
        }

        let prefix = match raw.member_type {
            SafMember1DType::Column => "C",
            SafMember1DType::Beam => "B",
            SafMember1DType::General => "M",
        };
        let member_name = unique_label(raw.pig_name, prefix, raw.pig_id, &mut used_member_names);
        member_names.insert(raw.pig_id, member_name.clone());

        members_1d.push(SafMember1D {
            name: member_name,
            member_type: raw.member_type,
            start_node: start_name.clone(),
            end_node: end_name.clone(),
            cross_section: sec_name,
            material: mat_name,
            ref_vector: raw.ref_vector,
            timoshenko: raw.timoshenko,
        });
    }

    let mut load_cases = Vec::with_capacity(raw_load_cases.len());
    let mut line_loads = Vec::new();
    let mut used_lc_names: BTreeSet<String> = BTreeSet::new();
    for (lc_idx, raw_lc) in raw_load_cases.into_iter().enumerate() {
        let lc_name = if raw_lc.name.trim().is_empty() || used_lc_names.contains(&raw_lc.name) {
            format!("LC{}", lc_idx + 1)
        } else {
            raw_lc.name
        };
        used_lc_names.insert(lc_name.clone());

        for (load_idx, bl) in raw_lc.beam_loads.into_iter().enumerate() {
            let member_name = member_names.get(&bl.member).ok_or_else(|| {
                AnalyticalError::InvalidModel(format!(
                    "load case '{lc_name}' references unknown structural member {}",
                    bl.member
                ))
            })?;
            line_loads.push(SafLineLoad {
                name: format!("LL_{}_{}", lc_name, load_idx + 1),
                load_case: lc_name.clone(),
                member: member_name.clone(),
                qx_n_per_m: bl.local_force_n_per_m[0],
                qy_n_per_m: bl.local_force_n_per_m[1],
                qz_n_per_m: bl.local_force_n_per_m[2],
            });
        }

        load_cases.push(SafLoadCase {
            name: lc_name,
            load_factor: raw_lc.load_factor,
            gravity_m_s2: raw_lc.gravity_m_s2,
            pdelta: raw_lc.pdelta,
        });
    }

    Ok(SafModel {
        project: SafProject::new(project_name),
        nodes,
        members_1d,
        cross_sections: section_map.into_values().collect(),
        materials: material_map.into_values().collect(),
        point_supports,
        load_cases,
        line_loads,
    })
}

/// Imports a [`SafModel`] into a deterministic [`PigGraph`] containing `StructuralNode`,
/// `StructuralColumn`, `StructuralBeam`, and `StructuralLoadCase` nodes.
pub fn import_saf_to_pig(model: &SafModel) -> Result<PigGraph, AnalyticalError> {
    let mut graph = PigGraph::new();
    let mut next_id = 1_u64;

    let mut support_by_node: BTreeMap<&str, DofMask> = BTreeMap::new();
    for sup in &model.point_supports {
        let mask = DofMask {
            ux: sup.ux.is_rigid(),
            uy: sup.uy.is_rigid(),
            uz: sup.uz.is_rigid(),
            rx: sup.rx.is_rigid(),
            ry: sup.ry.is_rigid(),
            rz: sup.rz.is_rigid(),
        };
        let entry = support_by_node
            .entry(sup.node.as_str())
            .or_insert_with(DofMask::free);
        entry.ux |= mask.ux;
        entry.uy |= mask.uy;
        entry.uz |= mask.uz;
        entry.rx |= mask.rx;
        entry.ry |= mask.ry;
        entry.rz |= mask.rz;
    }

    let mut node_map: BTreeMap<String, (NodeId, [f64; 3])> = BTreeMap::new();
    for pt in &model.nodes {
        if pt.name.trim().is_empty() {
            return Err(AnalyticalError::InvalidModel(
                "SAF point name must not be empty".to_owned(),
            ));
        }
        if node_map.contains_key(&pt.name) {
            return Err(AnalyticalError::InvalidModel(format!(
                "duplicate SAF point name '{}'",
                pt.name
            )));
        }
        if !(pt.x_m.is_finite() && pt.y_m.is_finite() && pt.z_m.is_finite()) {
            return Err(AnalyticalError::InvalidModel(format!(
                "SAF point '{}' contains non-finite coordinates",
                pt.name
            )));
        }

        let id = NodeId::new(next_id);
        next_id += 1;
        let coords = [pt.x_m, pt.y_m, pt.z_m];
        let restraint = support_by_node
            .get(pt.name.as_str())
            .copied()
            .unwrap_or_else(DofMask::free);
        let spec = PigPhysicsSpec::StructuralNode {
            coords_m: Some(coords),
            restraint,
            lumped_mass_kg: pt.lumped_mass_kg,
        };
        graph.insert_node(PigNode {
            id,
            guid: ElementGuid::from_seed(format!("saf:node:{}", pt.name).as_bytes()),
            name: pt.name.clone(),
            kind: NodeKind::Datum,
            inputs: Vec::new(),
            anchors: Vec::new(),
            payload: spec.to_payload()?,
            content_hash: ContentHash::ZERO,
        })?;
        node_map.insert(pt.name.clone(), (id, coords));
    }

    for sup in &model.point_supports {
        if !node_map.contains_key(&sup.node) {
            return Err(AnalyticalError::InvalidModel(format!(
                "SAF point support '{}' references unknown node '{}'",
                sup.name, sup.node
            )));
        }
    }

    let mut material_map: BTreeMap<&str, &SafMaterial> = BTreeMap::new();
    for mat in &model.materials {
        if material_map.insert(mat.name.as_str(), mat).is_some() {
            return Err(AnalyticalError::InvalidModel(format!(
                "duplicate SAF material '{}'",
                mat.name
            )));
        }
    }

    let mut section_map: BTreeMap<&str, &SafCrossSection> = BTreeMap::new();
    for sec in &model.cross_sections {
        if section_map.insert(sec.name.as_str(), sec).is_some() {
            return Err(AnalyticalError::InvalidModel(format!(
                "duplicate SAF cross-section '{}'",
                sec.name
            )));
        }
    }

    let mut member_id_map: BTreeMap<String, NodeId> = BTreeMap::new();
    for member in &model.members_1d {
        if member_id_map.contains_key(&member.name) {
            return Err(AnalyticalError::InvalidModel(format!(
                "duplicate SAF 1D member '{}'",
                member.name
            )));
        }
        let &(start_id, start_xyz) = node_map.get(&member.start_node).ok_or_else(|| {
            AnalyticalError::InvalidModel(format!(
                "SAF member '{}' references unknown start_node '{}'",
                member.name, member.start_node
            ))
        })?;
        let &(end_id, end_xyz) = node_map.get(&member.end_node).ok_or_else(|| {
            AnalyticalError::InvalidModel(format!(
                "SAF member '{}' references unknown end_node '{}'",
                member.name, member.end_node
            ))
        })?;
        let saf_mat = material_map.get(member.material.as_str()).ok_or_else(|| {
            AnalyticalError::InvalidModel(format!(
                "SAF member '{}' references unknown material '{}'",
                member.name, member.material
            ))
        })?;
        let saf_sec = section_map
            .get(member.cross_section.as_str())
            .ok_or_else(|| {
                AnalyticalError::InvalidModel(format!(
                    "SAF member '{}' references unknown cross_section '{}'",
                    member.name, member.cross_section
                ))
            })?;

        let material = saf_to_material_spec(saf_mat)?;
        let section = saf_to_section_spec(saf_sec)?;

        let is_column = match member.member_type {
            SafMember1DType::Column => true,
            SafMember1DType::Beam => false,
            SafMember1DType::General => {
                let dx = end_xyz[0] - start_xyz[0];
                let dy = end_xyz[1] - start_xyz[1];
                let dz = end_xyz[2] - start_xyz[2];
                dz.abs() > dx.hypot(dy)
            }
        };

        let spec = if is_column {
            PigPhysicsSpec::StructuralColumn {
                start_node: start_id,
                end_node: end_id,
                material,
                section,
                member_design: None,
                ref_vector: member.ref_vector,
                timoshenko: member.timoshenko,
                story_drift_limit_ratio: None,
            }
        } else {
            PigPhysicsSpec::StructuralBeam {
                start_node: start_id,
                end_node: end_id,
                material,
                section,
                member_design: None,
                ref_vector: member.ref_vector,
                timoshenko: member.timoshenko,
            }
        };

        let id = NodeId::new(next_id);
        next_id += 1;
        graph.insert_node(PigNode {
            id,
            guid: ElementGuid::from_seed(format!("saf:member:{}", member.name).as_bytes()),
            name: member.name.clone(),
            kind: NodeKind::SolidFeature,
            inputs: vec![start_id, end_id],
            anchors: Vec::new(),
            payload: spec.to_payload()?,
            content_hash: ContentHash::ZERO,
        })?;
        member_id_map.insert(member.name.clone(), id);
    }

    let mut loads_by_case: BTreeMap<&str, Vec<PigBeamDistributedLoad>> = BTreeMap::new();
    for line_load in &model.line_loads {
        let &member_id = member_id_map.get(&line_load.member).ok_or_else(|| {
            AnalyticalError::InvalidModel(format!(
                "SAF line load '{}' references unknown member '{}'",
                line_load.name, line_load.member
            ))
        })?;
        loads_by_case
            .entry(line_load.load_case.as_str())
            .or_default()
            .push(PigBeamDistributedLoad {
                member: member_id,
                local_force_n_per_m: [
                    line_load.qx_n_per_m,
                    line_load.qy_n_per_m,
                    line_load.qz_n_per_m,
                ],
            });
    }

    for lc in &model.load_cases {
        let beam_loads = loads_by_case.remove(lc.name.as_str()).unwrap_or_default();
        let inputs: Vec<NodeId> = beam_loads
            .iter()
            .map(|bl| bl.member)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let spec = PigPhysicsSpec::StructuralLoadCase {
            name: lc.name.clone(),
            nodal_loads: Vec::new(),
            beam_loads,
            gravity_m_s2: lc.gravity_m_s2,
            load_factor: lc.load_factor,
            pdelta: lc.pdelta,
        };
        let id = NodeId::new(next_id);
        next_id += 1;
        graph.insert_node(PigNode {
            id,
            guid: ElementGuid::from_seed(format!("saf:load_case:{}", lc.name).as_bytes()),
            name: lc.name.clone(),
            kind: NodeKind::Parameter,
            inputs,
            anchors: Vec::new(),
            payload: spec.to_payload()?,
            content_hash: ContentHash::ZERO,
        })?;
    }

    if let Some((unknown_lc, _)) = loads_by_case.into_iter().next() {
        return Err(AnalyticalError::InvalidModel(format!(
            "SAF line load references unknown load case '{unknown_lc}'"
        )));
    }

    Ok(graph)
}

/// Exports structural elements in a [`PigSnapshot`] as pretty-printed SAF JSON.
pub fn export_saf_json(
    snapshot: &PigSnapshot,
    project_name: &str,
) -> Result<String, AnalyticalError> {
    let model = export_pig_to_saf(snapshot, project_name)?;
    Ok(serde_json::to_string_pretty(&model)?)
}

/// Imports a SAF JSON string into a deterministic [`PigGraph`].
pub fn import_saf_json(json: &str) -> Result<PigGraph, AnalyticalError> {
    let model: SafModel = serde_json::from_str(json)?;
    import_saf_to_pig(&model)
}

/// Renders a [`SafModel`] into standard SAF CSV tables for spreadsheet/ETABS exchange.
#[must_use]
pub fn export_saf_csv_tables(model: &SafModel) -> SafCsvTables {
    let mut nodes_csv = String::from("Name,Coordinate X [m],Coordinate Y [m],Coordinate Z [m]\n");
    for pt in &model.nodes {
        let _ = writeln!(nodes_csv, "{},{},{},{}", pt.name, pt.x_m, pt.y_m, pt.z_m);
    }

    let mut members_1d_csv =
        String::from("Name,Type,Begin node,End node,Cross-section,Material,Timoshenko\n");
    for m in &model.members_1d {
        let kind = match m.member_type {
            SafMember1DType::Column => "Column",
            SafMember1DType::Beam => "Beam",
            SafMember1DType::General => "General",
        };
        let _ = writeln!(
            members_1d_csv,
            "{},{},{},{},{},{},{}",
            m.name, kind, m.start_node, m.end_node, m.cross_section, m.material, m.timoshenko
        );
    }

    let mut cross_sections_csv = String::from("Name,Material,A [m2],Iy [m4],Iz [m4],It [m4]\n");
    for cs in &model.cross_sections {
        let _ = writeln!(
            cross_sections_csv,
            "{},{},{},{},{},{}",
            cs.name, cs.material, cs.area_m2, cs.iy_m4, cs.iz_m4, cs.j_torsion_m4
        );
    }

    let mut materials_csv =
        String::from("Name,Type,E [Pa],Nu [-],Unit mass [kg/m3],Thermal expansion [1/K]\n");
    for mat in &model.materials {
        let _ = writeln!(
            materials_csv,
            "{},{},{},{},{},{}",
            mat.name,
            mat.material_type,
            mat.elastic_modulus_pa,
            mat.poisson_ratio,
            mat.density_kg_m3,
            mat.thermal_coeff_per_k
        );
    }

    let mut point_supports_csv = String::from("Name,Node,Ux,Uy,Uz,Rx,Ry,Rz\n");
    for sup in &model.point_supports {
        let _ = writeln!(
            point_supports_csv,
            "{},{},{},{},{},{},{},{}",
            sup.name,
            sup.node,
            sup.ux.as_str(),
            sup.uy.as_str(),
            sup.uz.as_str(),
            sup.rx.as_str(),
            sup.ry.as_str(),
            sup.rz.as_str()
        );
    }

    let mut load_cases_csv = String::from("Name,Load factor,PDelta\n");
    for lc in &model.load_cases {
        let _ = writeln!(
            load_cases_csv,
            "{},{},{}",
            lc.name, lc.load_factor, lc.pdelta
        );
    }

    let mut line_loads_csv = String::from("Name,Load case,Member,qx [N/m],qy [N/m],qz [N/m]\n");
    for ll in &model.line_loads {
        let _ = writeln!(
            line_loads_csv,
            "{},{},{},{},{},{}",
            ll.name, ll.load_case, ll.member, ll.qx_n_per_m, ll.qy_n_per_m, ll.qz_n_per_m
        );
    }

    SafCsvTables {
        nodes_csv,
        members_1d_csv,
        cross_sections_csv,
        materials_csv,
        point_supports_csv,
        load_cases_csv,
        line_loads_csv,
    }
}

fn unique_label(raw_name: &str, prefix: &str, id: NodeId, used: &mut BTreeSet<String>) -> String {
    let trimmed = raw_name.trim();
    let base = if trimmed.is_empty() {
        format!("{prefix}{}", id.get())
    } else {
        trimmed.to_owned()
    };
    if used.insert(base.clone()) {
        return base;
    }
    let fallback = format!("{base}_{}", id.get());
    used.insert(fallback.clone());
    fallback
}

fn material_spec_to_saf(spec: &StructuralMaterialSpec) -> SafMaterial {
    match spec {
        StructuralMaterialSpec::SteelS355 => SafMaterial {
            name: "S355".to_owned(),
            material_type: "Steel".to_owned(),
            elastic_modulus_pa: STEEL_S355_E_PA,
            poisson_ratio: STEEL_S355_NU,
            density_kg_m3: STEEL_S355_RHO,
            thermal_coeff_per_k: STEEL_S355_ALPHA,
        },
        StructuralMaterialSpec::ConcreteC30 => SafMaterial {
            name: "C30".to_owned(),
            material_type: "Concrete".to_owned(),
            elastic_modulus_pa: CONCRETE_C30_E_PA,
            poisson_ratio: CONCRETE_C30_NU,
            density_kg_m3: CONCRETE_C30_RHO,
            thermal_coeff_per_k: CONCRETE_C30_ALPHA,
        },
        StructuralMaterialSpec::Custom { name, material } => match *material {
            MaterialKind::Isotropic {
                elastic_modulus_pa,
                poisson_ratio,
                density_kg_m3,
                thermal_coeff_per_k,
            } => SafMaterial {
                name: name.clone(),
                material_type: "Custom".to_owned(),
                elastic_modulus_pa,
                poisson_ratio,
                density_kg_m3,
                thermal_coeff_per_k,
            },
            MaterialKind::Orthotropic {
                ex_pa,
                nu_xy,
                density_kg_m3,
                ..
            } => SafMaterial {
                name: name.clone(),
                material_type: "Orthotropic".to_owned(),
                elastic_modulus_pa: ex_pa,
                poisson_ratio: nu_xy,
                density_kg_m3,
                thermal_coeff_per_k: 0.0,
            },
        },
    }
}

fn saf_to_material_spec(mat: &SafMaterial) -> Result<StructuralMaterialSpec, AnalyticalError> {
    if !(mat.elastic_modulus_pa.is_finite() && mat.elastic_modulus_pa > 0.0) {
        return Err(AnalyticalError::InvalidModel(format!(
            "SAF material '{}' must have positive elastic_modulus_pa",
            mat.name
        )));
    }
    if !(mat.poisson_ratio.is_finite() && mat.poisson_ratio > -1.0 && mat.poisson_ratio < 0.5) {
        return Err(AnalyticalError::InvalidModel(format!(
            "SAF material '{}' has out-of-range poisson_ratio {}",
            mat.name, mat.poisson_ratio
        )));
    }
    if !(mat.density_kg_m3.is_finite() && mat.density_kg_m3 >= 0.0) {
        return Err(AnalyticalError::InvalidModel(format!(
            "SAF material '{}' has negative density_kg_m3",
            mat.name
        )));
    }

    if mat.name == "S355"
        && (mat.elastic_modulus_pa - STEEL_S355_E_PA).abs() <= 1.0
        && (mat.poisson_ratio - STEEL_S355_NU).abs() <= 1e-9
    {
        return Ok(StructuralMaterialSpec::SteelS355);
    }
    if mat.name == "C30"
        && (mat.elastic_modulus_pa - CONCRETE_C30_E_PA).abs() <= 1.0
        && (mat.poisson_ratio - CONCRETE_C30_NU).abs() <= 1e-9
    {
        return Ok(StructuralMaterialSpec::ConcreteC30);
    }

    Ok(StructuralMaterialSpec::Custom {
        name: mat.name.clone(),
        material: MaterialKind::Isotropic {
            elastic_modulus_pa: mat.elastic_modulus_pa,
            poisson_ratio: mat.poisson_ratio,
            density_kg_m3: mat.density_kg_m3,
            thermal_coeff_per_k: mat.thermal_coeff_per_k,
        },
    })
}

fn section_spec_to_saf(
    spec: &StructuralSectionSpec,
    material_name: &str,
) -> Result<SafCrossSection, AnalyticalError> {
    let beam = spec.to_beam_section()?;
    let (name, shape) = match *spec {
        StructuralSectionSpec::Rectangular { width_m, depth_m } => (
            format!(
                "RECT_{:.0}x{:.0}_{material_name}",
                width_m * 1000.0,
                depth_m * 1000.0
            ),
            SafSectionShape::Rectangular { width_m, depth_m },
        ),
        StructuralSectionSpec::Circular { diameter_m } => (
            format!("CIRC_{:.0}_{material_name}", diameter_m * 1000.0),
            SafSectionShape::Circular { diameter_m },
        ),
        StructuralSectionSpec::ISection {
            depth_m,
            flange_width_m,
            flange_thick_m,
            web_thick_m,
        } => (
            format!(
                "I_{:.0}x{:.0}x{:.0}x{:.0}_{material_name}",
                depth_m * 1000.0,
                flange_width_m * 1000.0,
                flange_thick_m * 1000.0,
                web_thick_m * 1000.0
            ),
            SafSectionShape::ISection {
                depth_m,
                flange_width_m,
                flange_thick_m,
                web_thick_m,
            },
        ),
        StructuralSectionSpec::Beam { section } => (
            format!(
                "BEAM_A{:.6}_IY{:.6}_{material_name}",
                section.area_m2, section.iy_m4
            ),
            SafSectionShape::General {
                ky_shear: section.ky_shear,
                kz_shear: section.kz_shear,
                zy_m3: section.zy_m3,
                zz_m3: section.zz_m3,
            },
        ),
    };

    Ok(SafCrossSection {
        name,
        material: material_name.to_owned(),
        shape,
        area_m2: beam.area_m2,
        iy_m4: beam.iy_m4,
        iz_m4: beam.iz_m4,
        j_torsion_m4: beam.j_torsion_m4,
    })
}

fn saf_to_section_spec(sec: &SafCrossSection) -> Result<StructuralSectionSpec, AnalyticalError> {
    let spec = match sec.shape {
        SafSectionShape::Rectangular { width_m, depth_m } => {
            StructuralSectionSpec::Rectangular { width_m, depth_m }
        }
        SafSectionShape::Circular { diameter_m } => StructuralSectionSpec::Circular { diameter_m },
        SafSectionShape::ISection {
            depth_m,
            flange_width_m,
            flange_thick_m,
            web_thick_m,
        } => StructuralSectionSpec::ISection {
            depth_m,
            flange_width_m,
            flange_thick_m,
            web_thick_m,
        },
        SafSectionShape::General {
            ky_shear,
            kz_shear,
            zy_m3,
            zz_m3,
        } => StructuralSectionSpec::Beam {
            section: BeamSection {
                area_m2: sec.area_m2,
                iy_m4: sec.iy_m4,
                iz_m4: sec.iz_m4,
                j_torsion_m4: sec.j_torsion_m4,
                ky_shear,
                kz_shear,
                zy_m3,
                zz_m3,
            },
        },
    };
    let _ = spec.to_beam_section()?;
    Ok(spec)
}

#[cfg(test)]
mod tests {
    use aecr_pig::physics::{
        PigBeamDistributedLoad, PigPhysicsSpec, StructuralMaterialSpec, StructuralSectionSpec,
        parse_physics_spec,
    };
    use aecr_pig::{ContentHash, ElementGuid, NodeId, NodeKind, PigGraph, PigNode};
    use femr::core::{BeamSection, DofMask, MaterialKind};

    use super::{
        SafDofCondition, SafMember1DType, export_pig_to_saf, export_saf_csv_tables,
        export_saf_json, import_saf_json, import_saf_to_pig,
    };
    use crate::analytical::error::AnalyticalError;

    fn make_node(
        id: u64,
        name: &str,
        kind: NodeKind,
        inputs: Vec<NodeId>,
        spec: &PigPhysicsSpec,
    ) -> Result<PigNode, AnalyticalError> {
        Ok(PigNode {
            id: NodeId::new(id),
            guid: ElementGuid::from_seed(format!("test:saf:{id}:{name}").as_bytes()),
            name: name.to_owned(),
            kind,
            inputs,
            anchors: Vec::new(),
            payload: spec.to_payload()?,
            content_hash: ContentHash::ZERO,
        })
    }

    fn build_portal_frame_graph() -> Result<PigGraph, AnalyticalError> {
        let mut graph = PigGraph::new();

        graph.insert_node(make_node(
            1,
            "N1",
            NodeKind::Datum,
            Vec::new(),
            &PigPhysicsSpec::StructuralNode {
                coords_m: Some([0.0, 0.0, 0.0]),
                restraint: DofMask::fixed(),
                lumped_mass_kg: [0.0; 6],
            },
        )?)?;
        graph.insert_node(make_node(
            2,
            "N2",
            NodeKind::Datum,
            Vec::new(),
            &PigPhysicsSpec::StructuralNode {
                coords_m: Some([6.0, 0.0, 0.0]),
                restraint: DofMask::fixed(),
                lumped_mass_kg: [0.0; 6],
            },
        )?)?;
        graph.insert_node(make_node(
            3,
            "N3",
            NodeKind::Datum,
            Vec::new(),
            &PigPhysicsSpec::StructuralNode {
                coords_m: Some([0.0, 0.0, 4.0]),
                restraint: DofMask::free(),
                lumped_mass_kg: [100.0, 100.0, 100.0, 0.0, 0.0, 0.0],
            },
        )?)?;
        graph.insert_node(make_node(
            4,
            "N4",
            NodeKind::Datum,
            Vec::new(),
            &PigPhysicsSpec::StructuralNode {
                coords_m: Some([6.0, 0.0, 4.0]),
                restraint: DofMask::free(),
                lumped_mass_kg: [100.0, 100.0, 100.0, 0.0, 0.0, 0.0],
            },
        )?)?;

        let col_section = StructuralSectionSpec::ISection {
            depth_m: 0.30,
            flange_width_m: 0.30,
            flange_thick_m: 0.015,
            web_thick_m: 0.010,
        };
        let beam_section = StructuralSectionSpec::Rectangular {
            width_m: 0.30,
            depth_m: 0.50,
        };

        graph.insert_node(make_node(
            5,
            "C1",
            NodeKind::SolidFeature,
            vec![NodeId::new(1), NodeId::new(3)],
            &PigPhysicsSpec::StructuralColumn {
                start_node: NodeId::new(1),
                end_node: NodeId::new(3),
                material: StructuralMaterialSpec::SteelS355,
                section: col_section.clone(),
                member_design: None,
                ref_vector: None,
                timoshenko: false,
                story_drift_limit_ratio: None,
            },
        )?)?;
        graph.insert_node(make_node(
            6,
            "C2",
            NodeKind::SolidFeature,
            vec![NodeId::new(2), NodeId::new(4)],
            &PigPhysicsSpec::StructuralColumn {
                start_node: NodeId::new(2),
                end_node: NodeId::new(4),
                material: StructuralMaterialSpec::SteelS355,
                section: col_section,
                member_design: None,
                ref_vector: None,
                timoshenko: false,
                story_drift_limit_ratio: None,
            },
        )?)?;
        graph.insert_node(make_node(
            7,
            "B1",
            NodeKind::SolidFeature,
            vec![NodeId::new(3), NodeId::new(4)],
            &PigPhysicsSpec::StructuralBeam {
                start_node: NodeId::new(3),
                end_node: NodeId::new(4),
                material: StructuralMaterialSpec::ConcreteC30,
                section: beam_section,
                member_design: None,
                ref_vector: Some([0.0, 0.0, 1.0]),
                timoshenko: true,
            },
        )?)?;
        graph.insert_node(make_node(
            8,
            "ULS_Gravity",
            NodeKind::Parameter,
            vec![NodeId::new(7)],
            &PigPhysicsSpec::StructuralLoadCase {
                name: "ULS_Gravity".to_owned(),
                nodal_loads: Vec::new(),
                beam_loads: vec![PigBeamDistributedLoad {
                    member: NodeId::new(7),
                    local_force_n_per_m: [0.0, 0.0, -25_000.0],
                }],
                gravity_m_s2: Some([0.0, 0.0, -9.81]),
                load_factor: 1.35,
                pdelta: true,
            },
        )?)?;

        Ok(graph)
    }

    #[test]
    fn portal_frame_saf_json_roundtrip_preserves_geometry_sections_materials_and_loads()
    -> Result<(), AnalyticalError> {
        let graph = build_portal_frame_graph()?;
        let snapshot = graph.snapshot();

        let saf = export_pig_to_saf(&snapshot, "Portal Frame Demo")?;
        assert_eq!(saf.project.name, "Portal Frame Demo");
        assert_eq!(saf.nodes.len(), 4);
        assert_eq!(saf.members_1d.len(), 3);
        assert_eq!(saf.point_supports.len(), 2);
        assert_eq!(saf.materials.len(), 2);
        assert_eq!(saf.cross_sections.len(), 2);
        assert_eq!(saf.load_cases.len(), 1);
        assert_eq!(saf.line_loads.len(), 1);
        assert_eq!(
            saf.point_supports.first().map(|s| s.ux),
            Some(SafDofCondition::Rigid)
        );

        let json = export_saf_json(&snapshot, "Portal Frame Demo")?;
        let imported = import_saf_json(&json)?;
        assert_eq!(imported.nodes().len(), 8);

        let mut node_coords = Vec::new();
        let mut column_count = 0_usize;
        let mut beam_count = 0_usize;
        let mut load_case_count = 0_usize;

        for node in imported.nodes().values() {
            let Some(spec) = parse_physics_spec(node)? else {
                continue;
            };
            match spec {
                PigPhysicsSpec::StructuralNode {
                    coords_m: Some(xyz),
                    restraint,
                    ..
                } => {
                    node_coords.push((node.name.clone(), xyz, restraint));
                }
                PigPhysicsSpec::StructuralColumn {
                    material, section, ..
                } => {
                    column_count += 1;
                    assert_eq!(material, StructuralMaterialSpec::SteelS355);
                    assert!(matches!(section, StructuralSectionSpec::ISection { .. }));
                }
                PigPhysicsSpec::StructuralBeam {
                    material,
                    section,
                    timoshenko,
                    ref_vector,
                    ..
                } => {
                    beam_count += 1;
                    assert_eq!(material, StructuralMaterialSpec::ConcreteC30);
                    assert_eq!(
                        section,
                        StructuralSectionSpec::Rectangular {
                            width_m: 0.30,
                            depth_m: 0.50,
                        }
                    );
                    assert!(timoshenko);
                    assert_eq!(ref_vector, Some([0.0, 0.0, 1.0]));
                }
                PigPhysicsSpec::StructuralLoadCase {
                    name,
                    beam_loads,
                    load_factor,
                    gravity_m_s2,
                    ..
                } => {
                    load_case_count += 1;
                    assert_eq!(name, "ULS_Gravity");
                    assert!((load_factor - 1.35).abs() <= 1e-12);
                    assert_eq!(gravity_m_s2, Some([0.0, 0.0, -9.81]));
                    let [bl] = beam_loads.as_slice() else {
                        return Err(AnalyticalError::InvalidModel(
                            "expected 1 beam load".to_owned(),
                        ));
                    };
                    assert!((bl.local_force_n_per_m[2] + 25_000.0).abs() <= 1e-9);
                }
                _ => {}
            }
        }

        assert_eq!(node_coords.len(), 4);
        assert_eq!(column_count, 2);
        assert_eq!(beam_count, 1);
        assert_eq!(load_case_count, 1);
        let [first_coord, _, _, fourth_coord] = node_coords.as_slice() else {
            return Err(AnalyticalError::InvalidModel(
                "expected 4 structural nodes".to_owned(),
            ));
        };
        assert_eq!(
            *first_coord,
            ("N1".to_owned(), [0.0, 0.0, 0.0], DofMask::fixed())
        );
        assert_eq!(
            *fourth_coord,
            ("N4".to_owned(), [6.0, 0.0, 4.0], DofMask::free())
        );

        let csv = export_saf_csv_tables(&saf);
        assert!(csv.nodes_csv.contains("N1,0,0,0"));
        assert!(csv.members_1d_csv.contains("C1,Column,N1,N3"));
        assert!(csv.line_loads_csv.contains("-25000"));
        Ok(())
    }

    #[test]
    fn saf_roundtrip_handles_circular_general_sections_and_custom_material()
    -> Result<(), AnalyticalError> {
        let mut graph = PigGraph::new();
        graph.insert_node(make_node(
            1,
            "P1",
            NodeKind::Datum,
            Vec::new(),
            &PigPhysicsSpec::StructuralNode {
                coords_m: Some([0.0, 0.0, 0.0]),
                restraint: DofMask::pinned(),
                lumped_mass_kg: [0.0; 6],
            },
        )?)?;
        graph.insert_node(make_node(
            2,
            "P2",
            NodeKind::Datum,
            Vec::new(),
            &PigPhysicsSpec::StructuralNode {
                coords_m: Some([0.0, 0.0, 3.5]),
                restraint: DofMask::free(),
                lumped_mass_kg: [0.0; 6],
            },
        )?)?;
        graph.insert_node(make_node(
            3,
            "P3",
            NodeKind::Datum,
            Vec::new(),
            &PigPhysicsSpec::StructuralNode {
                coords_m: Some([5.0, 0.0, 3.5]),
                restraint: DofMask::roller_z(),
                lumped_mass_kg: [0.0; 6],
            },
        )?)?;

        let timber = StructuralMaterialSpec::Custom {
            name: "GL28h".to_owned(),
            material: MaterialKind::Isotropic {
                elastic_modulus_pa: 12.6e9,
                poisson_ratio: 0.25,
                density_kg_m3: 425.0,
                thermal_coeff_per_k: 5.0e-6,
            },
        };
        let general_sec = BeamSection::rectangular(0.20, 0.40)
            .map_err(|err| AnalyticalError::InvalidModel(err.to_string()))?;

        graph.insert_node(make_node(
            4,
            "COL_CIRC",
            NodeKind::SolidFeature,
            vec![NodeId::new(1), NodeId::new(2)],
            &PigPhysicsSpec::StructuralColumn {
                start_node: NodeId::new(1),
                end_node: NodeId::new(2),
                material: timber.clone(),
                section: StructuralSectionSpec::Circular { diameter_m: 0.35 },
                member_design: None,
                ref_vector: None,
                timoshenko: false,
                story_drift_limit_ratio: None,
            },
        )?)?;
        graph.insert_node(make_node(
            5,
            "BEAM_GEN",
            NodeKind::SolidFeature,
            vec![NodeId::new(2), NodeId::new(3)],
            &PigPhysicsSpec::StructuralBeam {
                start_node: NodeId::new(2),
                end_node: NodeId::new(3),
                material: timber,
                section: StructuralSectionSpec::Beam {
                    section: general_sec,
                },
                member_design: None,
                ref_vector: None,
                timoshenko: false,
            },
        )?)?;

        let mut saf = export_pig_to_saf(&graph.snapshot(), "Timber Frame")?;
        let [m0, m1] = saf.members_1d.as_mut_slice() else {
            return Err(AnalyticalError::InvalidModel(
                "expected 2 SAF members".to_owned(),
            ));
        };
        m0.member_type = SafMember1DType::General;
        m1.member_type = SafMember1DType::General;

        let reimported = import_saf_to_pig(&saf)?;
        let mut saw_col = false;
        let mut saw_beam = false;
        for node in reimported.nodes().values() {
            let Some(spec) = parse_physics_spec(node)? else {
                continue;
            };
            match spec {
                PigPhysicsSpec::StructuralColumn { section, .. } => {
                    saw_col = true;
                    assert_eq!(
                        section,
                        StructuralSectionSpec::Circular { diameter_m: 0.35 }
                    );
                }
                PigPhysicsSpec::StructuralBeam { section, .. } => {
                    saw_beam = true;
                    assert!(matches!(section, StructuralSectionSpec::Beam { .. }));
                }
                _ => {}
            }
        }
        assert!(saw_col && saw_beam);
        Ok(())
    }

    #[test]
    fn saf_import_rejects_missing_node_reference() -> Result<(), AnalyticalError> {
        let mut saf = export_pig_to_saf(&build_portal_frame_graph()?.snapshot(), "Bad")?;
        let Some(first_member) = saf.members_1d.first_mut() else {
            return Err(AnalyticalError::InvalidModel(
                "expected at least 1 SAF member".to_owned(),
            ));
        };
        first_member.end_node = "MISSING_NODE".to_owned();
        let err = import_saf_to_pig(&saf);
        assert!(matches!(err, Err(AnalyticalError::InvalidModel(_))));
        Ok(())
    }
}
