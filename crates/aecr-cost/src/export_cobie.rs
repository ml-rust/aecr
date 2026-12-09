//! Pure-Rust COBie 2.4 (Construction Operations Building Information Exchange) `.xlsx` handover
//! workbook exporter built directly over [`aecr_pig::PigGraph`].
//!
//! Emits all 10 official COBie 2.4 worksheets in canonical order (`Instruction`, `Contact`,
//! `Facility`, `Floor`, `Space`, `Zone`, `Type`, `Component`, `System`, `Attribute`) with
//! official color-coded column styles, frozen header rows, and deterministic ZIP/OOXML output.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use aecr_pig::{NodeId, NodeKind, NodePayload, PigGraph, PigNode};
use serde::{Deserialize, Serialize};

use crate::error::CostError;
use crate::export_xlsx::{
    CellRef, ROOT_RELS_XML, build_content_types_xml, build_workbook_rels_xml, build_workbook_xml,
    pack_zip_stored, push_inline_str_cell, push_number_cell,
};
use crate::units::round_qty;

/// Canonical ordered names of the 10 COBie 2.4 handover worksheets.
pub const COBIE_SHEET_NAMES: [&str; 10] = [
    "Instruction",
    "Contact",
    "Facility",
    "Floor",
    "Space",
    "Zone",
    "Type",
    "Component",
    "System",
    "Attribute",
];

/// Dedicated COBie 2.4 OOXML stylesheet with official color-coded column fills:
/// - Navy (`#1E3A5F`): Instruction banner
/// - Yellow (`#FFFF99`): Required columns
/// - Purple/Salmon (`#FFCCFF`): Reference / foreign-key columns
/// - Orange/Peach (`#FFCC99`): External system / object / identifier columns
/// - Green (`#CCFFCC`): Optional / regional columns
const COBIE_STYLES_XML: &str = r###"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <numFmts count="1">
    <numFmt numFmtId="164" formatCode="0.000"/>
  </numFmts>
  <fonts count="3">
    <font><sz val="11"/><color rgb="FF1E293B"/><name val="Calibri"/></font>
    <font><b/><sz val="11"/><color rgb="FFFFFFFF"/><name val="Calibri"/></font>
    <font><b/><sz val="11"/><color rgb="FF0F172A"/><name val="Calibri"/></font>
  </fonts>
  <fills count="7">
    <fill><patternFill patternType="none"/></fill>
    <fill><patternFill patternType="gray125"/></fill>
    <fill><patternFill patternType="solid"><fgColor rgb="FF1E3A5F"/><bgColor indexed="64"/></patternFill></fill>
    <fill><patternFill patternType="solid"><fgColor rgb="FFFFFF99"/><bgColor indexed="64"/></patternFill></fill>
    <fill><patternFill patternType="solid"><fgColor rgb="FFFFCCFF"/><bgColor indexed="64"/></patternFill></fill>
    <fill><patternFill patternType="solid"><fgColor rgb="FFFFCC99"/><bgColor indexed="64"/></patternFill></fill>
    <fill><patternFill patternType="solid"><fgColor rgb="FFCCFFCC"/><bgColor indexed="64"/></patternFill></fill>
  </fills>
  <borders count="2">
    <border><left/><right/><top/><bottom/><diagonal/></border>
    <border>
      <left style="thin"><color rgb="FF94A3B8"/></left>
      <right style="thin"><color rgb="FF94A3B8"/></right>
      <top style="thin"><color rgb="FF94A3B8"/></top>
      <bottom style="thin"><color rgb="FF94A3B8"/></bottom>
      <diagonal/>
    </border>
  </borders>
  <cellStyleXfs count="1">
    <xf numFmtId="0" fontId="0" fillId="0" borderId="0"/>
  </cellStyleXfs>
  <cellXfs count="12">
    <xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>
    <xf numFmtId="0" fontId="1" fillId="2" borderId="1" xfId="0" applyFont="1" applyFill="1" applyBorder="1"/>
    <xf numFmtId="0" fontId="2" fillId="3" borderId="1" xfId="0" applyFont="1" applyFill="1" applyBorder="1"/>
    <xf numFmtId="0" fontId="2" fillId="4" borderId="1" xfId="0" applyFont="1" applyFill="1" applyBorder="1"/>
    <xf numFmtId="0" fontId="2" fillId="5" borderId="1" xfId="0" applyFont="1" applyFill="1" applyBorder="1"/>
    <xf numFmtId="0" fontId="2" fillId="6" borderId="1" xfId="0" applyFont="1" applyFill="1" applyBorder="1"/>
    <xf numFmtId="0" fontId="0" fillId="3" borderId="1" xfId="0" applyFill="1" applyBorder="1"/>
    <xf numFmtId="0" fontId="0" fillId="4" borderId="1" xfId="0" applyFill="1" applyBorder="1"/>
    <xf numFmtId="0" fontId="0" fillId="5" borderId="1" xfId="0" applyFill="1" applyBorder="1"/>
    <xf numFmtId="0" fontId="0" fillId="6" borderId="1" xfId="0" applyFill="1" applyBorder="1"/>
    <xf numFmtId="164" fontId="0" fillId="6" borderId="1" xfId="0" applyNumberFormat="1" applyFill="1" applyBorder="1"/>
    <xf numFmtId="0" fontId="2" fillId="0" borderId="1" xfId="0" applyFont="1" applyBorder="1"/>
  </cellXfs>
</styleSheet>"###;

const STYLE_DEFAULT: u8 = 0;
const STYLE_BANNER: u8 = 1;
const STYLE_HDR_REQUIRED: u8 = 2;
const STYLE_HDR_REFERENCE: u8 = 3;
const STYLE_HDR_EXTERNAL: u8 = 4;
const STYLE_HDR_OPTIONAL: u8 = 5;
const STYLE_DATA_REQUIRED: u8 = 6;
const STYLE_DATA_REFERENCE: u8 = 7;
const STYLE_DATA_EXTERNAL: u8 = 8;
const STYLE_DATA_OPTIONAL: u8 = 9;
const STYLE_DATA_NUMBER: u8 = 10;
const STYLE_BOLD_LABEL: u8 = 11;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColKind {
    Required,
    Reference,
    External,
    Optional,
}

impl ColKind {
    const fn header_style(self) -> u8 {
        match self {
            Self::Required => STYLE_HDR_REQUIRED,
            Self::Reference => STYLE_HDR_REFERENCE,
            Self::External => STYLE_HDR_EXTERNAL,
            Self::Optional => STYLE_HDR_OPTIONAL,
        }
    }

    const fn data_style(self) -> u8 {
        match self {
            Self::Required => STYLE_DATA_REQUIRED,
            Self::Reference => STYLE_DATA_REFERENCE,
            Self::External => STYLE_DATA_EXTERNAL,
            Self::Optional => STYLE_DATA_OPTIONAL,
        }
    }
}

/// Contact directory row for the COBie 2.4 `Contact` worksheet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CobieContact {
    /// Contact email address (primary key on `Contact` sheet).
    pub email: String,
    /// OmniClass / Uniclass role category (for example `"Architect"` or `"BIM Manager"`).
    pub category: String,
    /// Organization or company name.
    pub company: String,
    /// Contact telephone number.
    pub phone: String,
    /// Optional department name.
    pub department: String,
    /// Optional given (first) name.
    pub given_name: String,
    /// Optional family (last) name.
    pub family_name: String,
    /// Optional country name.
    pub country: String,
}

impl Default for CobieContact {
    fn default() -> Self {
        Self {
            email: "bim@aecr.local".to_owned(),
            category: "BIM Manager".to_owned(),
            company: "AECR".to_owned(),
            phone: "n/a".to_owned(),
            department: "Design".to_owned(),
            given_name: String::new(),
            family_name: String::new(),
            country: String::new(),
        }
    }
}

/// Spatial zone grouping row for the COBie 2.4 `Zone` worksheet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CobieZone {
    /// Zone name (for example `"Fire Compartment A"` or `"HVAC Zone 1"`).
    pub name: String,
    /// Zone classification category (for example `"Fire"`, `"Circulation"`, `"HVAC"`).
    pub category: String,
    /// Names of [`CobieSpace`] rows belonging to this zone.
    pub space_names: Vec<String>,
    /// Human-readable description of the zone.
    pub description: String,
}

/// Functional building system row for the COBie 2.4 `System` worksheet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CobieSystem {
    /// System name (for example `"Structural Frame"` or `"Chilled Water"`).
    pub name: String,
    /// System classification category.
    pub category: String,
    /// Names of [`CobieComponent`] rows belonging to this system.
    pub component_names: Vec<String>,
    /// Human-readable description of the system.
    pub description: String,
}

/// Project- and facility-level metadata governing COBie 2.4 handover extraction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CobieMetadata {
    /// Project name written to `Facility.ProjectName`.
    pub project_name: String,
    /// Site name written to `Facility.SiteName`.
    pub site_name: String,
    /// Facility name written to `Facility.Name`.
    pub facility_name: String,
    /// Facility classification category (for example `"11-17 00 00: Office Facilities"`).
    pub facility_category: String,
    /// Author email address written to `CreatedBy` columns.
    pub created_by: String,
    /// ISO-8601 creation timestamp written to `CreatedOn` columns.
    pub created_on: String,
    /// Authoring software identifier written to `ExtSystem` columns.
    pub external_system: String,
    /// Linear unit name (for example `"meters"`).
    pub linear_units: String,
    /// Area unit name (for example `"square meters"`).
    pub area_units: String,
    /// Volume unit name (for example `"cubic meters"`).
    pub volume_units: String,
    /// ISO-4217 currency code (for example `"USD"`).
    pub currency_unit: String,
    /// Area measurement standard (for example `"Gross"`).
    pub area_measurement: String,
    /// Project delivery phase (for example `"Handover"`).
    pub phase: String,
    /// Facility description.
    pub description: String,
    /// Explicit contacts to include on the `Contact` worksheet.
    pub contacts: Vec<CobieContact>,
    /// Explicit zones to include on the `Zone` worksheet.
    pub zones: Vec<CobieZone>,
    /// Explicit systems to include on the `System` worksheet.
    pub systems: Vec<CobieSystem>,
}

impl Default for CobieMetadata {
    fn default() -> Self {
        Self {
            project_name: "AECR Project".to_owned(),
            site_name: "Default Site".to_owned(),
            facility_name: "Default Facility".to_owned(),
            facility_category: "Building".to_owned(),
            created_by: "bim@aecr.local".to_owned(),
            created_on: "2026-01-01T00:00:00".to_owned(),
            external_system: "AECR".to_owned(),
            linear_units: "meters".to_owned(),
            area_units: "square meters".to_owned(),
            volume_units: "cubic meters".to_owned(),
            currency_unit: "USD".to_owned(),
            area_measurement: "Gross".to_owned(),
            phase: "Handover".to_owned(),
            description: "COBie 2.4 handover dataset exported by AECR".to_owned(),
            contacts: Vec::new(),
            zones: Vec::new(),
            systems: Vec::new(),
        }
    }
}

/// Extracted building storey row for the COBie 2.4 `Floor` worksheet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CobieFloor {
    /// Storey name (primary key on `Floor`).
    pub name: String,
    /// Storey category (for example `"Floor"` or `"Roof"`).
    pub category: String,
    /// IFC entity class (`"IfcBuildingStorey"`).
    pub ext_object: String,
    /// 22-character IFC GlobalId.
    pub ext_identifier: String,
    /// Human-readable description.
    pub description: String,
    /// Elevation above project datum in linear units.
    pub elevation: f64,
    /// Storey-to-storey height in linear units.
    pub height: f64,
}

/// Extracted room or space row for the COBie 2.4 `Space` worksheet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CobieSpace {
    /// Space name (primary key on `Space`).
    pub name: String,
    /// Space classification category.
    pub category: String,
    /// Hosting [`CobieFloor::name`].
    pub floor_name: String,
    /// Human-readable room description.
    pub description: String,
    /// IFC entity class (`"IfcSpace"`).
    pub ext_object: String,
    /// 22-character IFC GlobalId.
    pub ext_identifier: String,
    /// Optional room number or tag.
    pub room_tag: String,
    /// Usable clear height in linear units.
    pub usable_height: f64,
    /// Gross floor area in area units.
    pub gross_area: f64,
    /// Net floor area in area units.
    pub net_area: f64,
}

/// Extracted asset type row for the COBie 2.4 `Type` worksheet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CobieType {
    /// Type name (primary key on `Type`).
    pub name: String,
    /// Type classification category.
    pub category: String,
    /// Type description.
    pub description: String,
    /// Asset type (`"Fixed"` or `"Moveable"`).
    pub asset_type: String,
    /// Manufacturer contact email or identifier.
    pub manufacturer: String,
    /// Model number or type mark.
    pub model_number: String,
    /// IFC type entity class (for example `"IfcWallType"`).
    pub ext_object: String,
    /// External type identifier.
    pub ext_identifier: String,
    /// Nominal length in linear units.
    pub nominal_length: Option<f64>,
    /// Nominal width in linear units.
    pub nominal_width: Option<f64>,
    /// Nominal height in linear units.
    pub nominal_height: Option<f64>,
    /// Material designation, if known.
    pub material: String,
}

/// Extracted asset component instance row for the COBie 2.4 `Component` worksheet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CobieComponent {
    /// Component instance name (primary key on `Component`).
    pub name: String,
    /// Referenced [`CobieType::name`].
    pub type_name: String,
    /// Hosting [`CobieSpace::name`] or floor fallback.
    pub space: String,
    /// Instance description.
    pub description: String,
    /// IFC entity class (for example `"IfcWall"`, `"IfcDoor"`).
    pub ext_object: String,
    /// 22-character IFC GlobalId.
    pub ext_identifier: String,
    /// Optional serial number.
    pub serial_number: String,
    /// Optional tag number.
    pub tag_number: String,
    /// Optional asset identifier.
    pub asset_identifier: String,
}

/// Extracted property/parameter row for the COBie 2.4 `Attribute` worksheet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CobieAttribute {
    /// Attribute name.
    pub name: String,
    /// Attribute category (for example `"Pset_AecrPig"` or `"Geometry"`).
    pub category: String,
    /// Target COBie worksheet name (for example `"Component"`, `"Space"`, `"Facility"`).
    pub sheet_name: String,
    /// Target row primary key on `sheet_name`.
    pub row_name: String,
    /// Stringified attribute value.
    pub value: String,
    /// Engineering unit (or `"n/a"`).
    pub unit: String,
    /// IFC property class (`"IfcPropertySingleValue"`).
    pub ext_object: String,
    /// External identifier linking back to the source node GUID.
    pub ext_identifier: String,
    /// Optional attribute description.
    pub description: String,
}

/// Complete structured COBie 2.4 handover dataset ready for `.xlsx` serialization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CobieWorkbook {
    /// Facility and project handover metadata.
    pub metadata: CobieMetadata,
    /// Contact directory rows (`Contact` sheet).
    pub contacts: Vec<CobieContact>,
    /// Building storey rows (`Floor` sheet).
    pub floors: Vec<CobieFloor>,
    /// Space / room rows (`Space` sheet).
    pub spaces: Vec<CobieSpace>,
    /// Spatial zone rows (`Zone` sheet).
    pub zones: Vec<CobieZone>,
    /// Asset type rows (`Type` sheet).
    pub types: Vec<CobieType>,
    /// Asset component instance rows (`Component` sheet).
    pub components: Vec<CobieComponent>,
    /// Building system rows (`System` sheet).
    pub systems: Vec<CobieSystem>,
    /// Extended attribute rows (`Attribute` sheet).
    pub attributes: Vec<CobieAttribute>,
}

fn col_letters(mut index: usize) -> String {
    let mut chars = Vec::with_capacity(4);
    loop {
        let rem = (index % 26) as u8;
        chars.push((b'A' + rem) as char);
        if index < 26 {
            break;
        }
        index = index / 26 - 1;
    }
    chars.into_iter().rev().collect()
}

fn infer_ifc_class(node: &PigNode) -> (&'static str, &'static str) {
    let lower = node.name.to_ascii_lowercase();
    match node.kind {
        NodeKind::Opening => {
            if lower.contains("door") {
                ("IfcDoor", "IfcDoorType")
            } else if lower.contains("window") {
                ("IfcWindow", "IfcWindowType")
            } else {
                ("IfcOpeningElement", "IfcOpeningElementType")
            }
        }
        NodeKind::Assembly => ("IfcElementAssembly", "IfcElementAssemblyType"),
        NodeKind::Space => ("IfcSpace", "IfcSpaceType"),
        NodeKind::SolidFeature => {
            if lower.contains("wall") || lower.contains("partition") {
                ("IfcWall", "IfcWallType")
            } else if lower.contains("slab") || lower.contains("floor") {
                ("IfcSlab", "IfcSlabType")
            } else if lower.contains("roof") {
                ("IfcRoof", "IfcRoofType")
            } else if lower.contains("column") || lower.contains("pillar") {
                ("IfcColumn", "IfcColumnType")
            } else if lower.contains("beam") || lower.contains("girder") {
                ("IfcBeam", "IfcBeamType")
            } else if lower.contains("stair") {
                ("IfcStair", "IfcStairType")
            } else if lower.contains("pipe")
                || lower.contains("duct")
                || lower.contains("pump")
                || lower.contains("ahu")
                || lower.contains("chiller")
                || lower.contains("equipment")
                || lower.contains("mep")
            {
                ("IfcDistributionElement", "IfcDistributionElementType")
            } else {
                ("IfcBuildingElementProxy", "IfcBuildingElementProxyType")
            }
        }
        NodeKind::Datum | NodeKind::Parameter | NodeKind::SketchConstraint => {
            ("IfcBuildingElementProxy", "IfcBuildingElementProxyType")
        }
    }
}

fn node_center_m(payload: &NodePayload) -> Option<[f64; 3]> {
    match payload {
        NodePayload::BoxSolid { origin, size } => Some([
            origin[0] + 0.5 * size[0],
            origin[1] + 0.5 * size[1],
            origin[2] + 0.5 * size[2],
        ]),
        NodePayload::CylinderSolid {
            origin,
            axis,
            height,
            ..
        } => Some([
            origin[0] + 0.5 * axis[0] * height,
            origin[1] + 0.5 * axis[1] * height,
            origin[2] + 0.5 * axis[2] * height,
        ]),
        _ => None,
    }
}

fn point_in_box(pt: [f64; 3], origin: [f64; 3], size: [f64; 3]) -> bool {
    let x_min = origin[0].min(origin[0] + size[0]);
    let x_max = origin[0].max(origin[0] + size[0]);
    let y_min = origin[1].min(origin[1] + size[1]);
    let y_max = origin[1].max(origin[1] + size[1]);
    let z_min = origin[2].min(origin[2] + size[2]);
    let z_max = origin[2].max(origin[2] + size[2]);
    pt[0] >= x_min
        && pt[0] <= x_max
        && pt[1] >= y_min
        && pt[1] <= y_max
        && pt[2] >= z_min
        && pt[2] <= z_max
}

fn json_str_field<'a>(val: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    val.get(key)
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

fn json_f64_field(val: &serde_json::Value, key: &str) -> Option<f64> {
    val.get(key)
        .and_then(serde_json::Value::as_f64)
        .filter(|v| v.is_finite())
}

fn validate_metadata(meta: &CobieMetadata) -> Result<(), CostError> {
    if meta.facility_name.trim().is_empty() {
        return Err(CostError::ExportError {
            reason: "COBie metadata facility_name must not be empty".to_owned(),
        });
    }
    if meta.created_by.trim().is_empty() {
        return Err(CostError::ExportError {
            reason: "COBie metadata created_by must not be empty".to_owned(),
        });
    }
    Ok(())
}

/// Extracts a structured COBie 2.4 [`CobieWorkbook`] from a Parametric Intent Graph.
///
/// Maps `NodePayload::Level` nodes to `Floor`, `NodeKind::Space` nodes to `Space`,
/// `SolidFeature`/`Opening`/`Assembly` nodes to `Type` and `Component`, and
/// `NodePayload::ScalarParam` / geometry / `CustomJson` metadata to `Attribute`.
pub fn extract_cobie_from_pig(
    graph: &PigGraph,
    meta: &CobieMetadata,
) -> Result<CobieWorkbook, CostError> {
    validate_metadata(meta)?;

    let mut contacts = meta.contacts.clone();
    if contacts.is_empty() {
        contacts.push(CobieContact {
            email: meta.created_by.clone(),
            company: meta.external_system.clone(),
            ..CobieContact::default()
        });
    }

    // 1. Collect floors from NodePayload::Level.
    let mut level_by_id: BTreeMap<NodeId, (String, f64)> = BTreeMap::new();
    let mut raw_floors: Vec<(f64, CobieFloor)> = Vec::new();
    for node in graph.nodes().values() {
        if let NodePayload::Level { elevation_m, name } = &node.payload {
            if !elevation_m.is_finite() {
                return Err(CostError::ExportError {
                    reason: format!("non-finite elevation on level '{}'", node.name),
                });
            }
            let floor_name = if name.trim().is_empty() {
                node.name.clone()
            } else {
                name.clone()
            };
            level_by_id.insert(node.id, (floor_name.clone(), *elevation_m));
            raw_floors.push((
                *elevation_m,
                CobieFloor {
                    name: floor_name.clone(),
                    category: "Floor".to_owned(),
                    ext_object: "IfcBuildingStorey".to_owned(),
                    ext_identifier: node.guid.as_str().to_owned(),
                    description: format!("Building storey {floor_name}"),
                    elevation: round_qty(*elevation_m, 3),
                    height: 0.0,
                },
            ));
        }
    }
    raw_floors.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.name.cmp(&b.1.name)));
    let mut floors: Vec<CobieFloor> = raw_floors.into_iter().map(|(_, f)| f).collect();
    for idx in 0..floors.len() {
        if let Some(next_floor) = floors.get(idx + 1) {
            let delta = (next_floor.elevation - floors[idx].elevation).max(0.0);
            floors[idx].height = round_qty(delta, 3);
        }
    }

    // 2. Collect spaces from NodeKind::Space.
    let mut spaces: Vec<CobieSpace> = Vec::new();
    let mut space_by_id: BTreeMap<NodeId, String> = BTreeMap::new();
    let mut space_boxes: Vec<(String, [f64; 3], [f64; 3])> = Vec::new();
    let mut derived_zones: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut attributes: Vec<CobieAttribute> = Vec::new();

    for node in graph.nodes().values() {
        if node.kind != NodeKind::Space {
            continue;
        }
        let mut floor_name = node
            .inputs
            .iter()
            .find_map(|id| level_by_id.get(id).map(|(n, _)| n.clone()));
        let (mut usable_height, mut gross_area, mut net_area) = (0.0_f64, 0.0_f64, 0.0_f64);
        let mut room_tag = format!("RM-{}", node.id.0);
        let mut category = "Space".to_owned();
        let mut description = node.name.clone();

        match &node.payload {
            NodePayload::BoxSolid { origin, size } => {
                usable_height = round_qty(size[2].abs(), 3);
                gross_area = round_qty((size[0] * size[1]).abs(), 3);
                net_area = gross_area;
                space_boxes.push((node.name.clone(), *origin, *size));
                if floor_name.is_none() {
                    floor_name = nearest_floor_name(&floors, origin[2]);
                }
            }
            NodePayload::CustomJson(val) => {
                if let Some(h) = json_f64_field(val, "usable_height") {
                    usable_height = round_qty(h, 3);
                }
                if let Some(a) = json_f64_field(val, "gross_area") {
                    gross_area = round_qty(a, 3);
                }
                if let Some(a) = json_f64_field(val, "net_area") {
                    net_area = round_qty(a, 3);
                } else {
                    net_area = gross_area;
                }
                if let Some(tag) = json_str_field(val, "room_tag") {
                    room_tag = tag.to_owned();
                }
                if let Some(cat) = json_str_field(val, "category") {
                    category = cat.to_owned();
                }
                if let Some(desc) = json_str_field(val, "description") {
                    description = desc.to_owned();
                }
                if let Some(zone_name) = json_str_field(val, "zone") {
                    derived_zones
                        .entry(zone_name.to_owned())
                        .or_default()
                        .push(node.name.clone());
                }
                collect_custom_json_attributes(val, "Space", &node.name, node, &mut attributes);
            }
            _ => {}
        }

        let resolved_floor = floor_name
            .or_else(|| floors.first().map(|f| f.name.clone()))
            .unwrap_or_else(|| "Unassigned".to_owned());

        space_by_id.insert(node.id, node.name.clone());
        spaces.push(CobieSpace {
            name: node.name.clone(),
            category,
            floor_name: resolved_floor,
            description,
            ext_object: "IfcSpace".to_owned(),
            ext_identifier: node.guid.as_str().to_owned(),
            room_tag,
            usable_height,
            gross_area,
            net_area,
        });
    }

    // 3. Merge explicit and derived zones.
    let mut zones = meta.zones.clone();
    for (zone_name, mut space_names) in derived_zones {
        space_names.sort();
        space_names.dedup();
        if !zones.iter().any(|z| z.name == zone_name) {
            zones.push(CobieZone {
                name: zone_name.clone(),
                category: "Zone".to_owned(),
                space_names,
                description: format!("Derived zone {zone_name}"),
            });
        }
    }

    // 4. Collect types and components from SolidFeature, Opening, Assembly.
    let mut types_map: BTreeMap<String, CobieType> = BTreeMap::new();
    let mut components: Vec<CobieComponent> = Vec::new();
    let mut component_by_id: BTreeMap<NodeId, String> = BTreeMap::new();
    let mut derived_systems: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for node in graph.nodes().values() {
        if !matches!(
            node.kind,
            NodeKind::SolidFeature | NodeKind::Opening | NodeKind::Assembly
        ) {
            continue;
        }
        let (ifc_obj, ifc_type) = infer_ifc_class(node);
        let (nom_len, nom_wid, nom_hgt, volume_m3) = match &node.payload {
            NodePayload::BoxSolid { size, .. } => {
                let l = round_qty(size[0].abs(), 3);
                let w = round_qty(size[1].abs(), 3);
                let h = round_qty(size[2].abs(), 3);
                let vol = round_qty((size[0] * size[1] * size[2]).abs(), 3);
                (Some(l), Some(w), Some(h), Some(vol))
            }
            NodePayload::CylinderSolid { radius, height, .. } => {
                let d = round_qty((radius * 2.0).abs(), 3);
                let h = round_qty(height.abs(), 3);
                let vol = round_qty((std::f64::consts::PI * radius * radius * height).abs(), 3);
                (Some(d), Some(d), Some(h), Some(vol))
            }
            _ => (None, None, None, None),
        };

        let mut custom_type_name: Option<String> = None;
        let mut material = String::new();
        if let NodePayload::CustomJson(val) = &node.payload {
            if let Some(tn) = json_str_field(val, "type_name") {
                custom_type_name = Some(tn.to_owned());
            }
            if let Some(mat) = json_str_field(val, "material") {
                material = mat.to_owned();
            }
            if let Some(sys_name) = json_str_field(val, "system") {
                derived_systems
                    .entry(sys_name.to_owned())
                    .or_default()
                    .push(node.name.clone());
            }
            collect_custom_json_attributes(val, "Component", &node.name, node, &mut attributes);
        }

        let type_name = custom_type_name.unwrap_or_else(|| match (nom_len, nom_wid, nom_hgt) {
            (Some(l), Some(w), Some(h)) => format!("{ifc_type}-{l:.2}x{w:.2}x{h:.2}"),
            _ => ifc_type.to_owned(),
        });

        types_map
            .entry(type_name.clone())
            .or_insert_with(|| CobieType {
                name: type_name.clone(),
                category: ifc_obj.to_owned(),
                description: format!("{ifc_obj} type ({type_name})"),
                asset_type: "Fixed".to_owned(),
                manufacturer: meta.created_by.clone(),
                model_number: type_name.clone(),
                ext_object: ifc_type.to_owned(),
                ext_identifier: node.guid.as_str().to_owned(),
                nominal_length: nom_len,
                nominal_width: nom_wid,
                nominal_height: nom_hgt,
                material,
            });

        // Resolve hosting space: explicit Space input -> containing Space box -> Level input -> fallback.
        let space = node
            .inputs
            .iter()
            .find_map(|id| space_by_id.get(id).cloned())
            .or_else(|| {
                let pt = node_center_m(&node.payload)?;
                space_boxes
                    .iter()
                    .find(|(_, orig, sz)| point_in_box(pt, *orig, *sz))
                    .map(|(sname, _, _)| sname.clone())
            })
            .or_else(|| {
                node.inputs
                    .iter()
                    .find_map(|id| level_by_id.get(id).map(|(n, _)| n.clone()))
            })
            .or_else(|| spaces.first().map(|s| s.name.clone()))
            .or_else(|| floors.first().map(|f| f.name.clone()))
            .unwrap_or_else(|| "Unassigned".to_owned());

        component_by_id.insert(node.id, node.name.clone());
        components.push(CobieComponent {
            name: node.name.clone(),
            type_name,
            space,
            description: format!("{ifc_obj}: {}", node.name),
            ext_object: ifc_obj.to_owned(),
            ext_identifier: node.guid.as_str().to_owned(),
            serial_number: String::new(),
            tag_number: format!("TAG-{}", node.id.0),
            asset_identifier: format!("NODE-{}", node.id.0),
        });

        // Emit deterministic geometric attributes for solid components.
        if let (Some(l), Some(w), Some(h)) = (nom_len, nom_wid, nom_hgt) {
            for (attr_name, val_str, unit) in [
                (
                    "NominalLength",
                    format!("{l:.3}"),
                    meta.linear_units.as_str(),
                ),
                (
                    "NominalWidth",
                    format!("{w:.3}"),
                    meta.linear_units.as_str(),
                ),
                (
                    "NominalHeight",
                    format!("{h:.3}"),
                    meta.linear_units.as_str(),
                ),
            ] {
                attributes.push(CobieAttribute {
                    name: attr_name.to_owned(),
                    category: "Geometry".to_owned(),
                    sheet_name: "Component".to_owned(),
                    row_name: node.name.clone(),
                    value: val_str,
                    unit: unit.to_owned(),
                    ext_object: "IfcPropertySingleValue".to_owned(),
                    ext_identifier: node.guid.as_str().to_owned(),
                    description: format!("{attr_name} extracted from PIG geometry"),
                });
            }
        }
        if let Some(vol) = volume_m3 {
            attributes.push(CobieAttribute {
                name: "Volume".to_owned(),
                category: "Geometry".to_owned(),
                sheet_name: "Component".to_owned(),
                row_name: node.name.clone(),
                value: format!("{vol:.3}"),
                unit: meta.volume_units.clone(),
                ext_object: "IfcQuantityVolume".to_owned(),
                ext_identifier: node.guid.as_str().to_owned(),
                description: "Gross solid volume extracted from PIG geometry".to_owned(),
            });
        }
    }

    // 5. Merge explicit and derived systems.
    let mut systems = meta.systems.clone();
    for (sys_name, mut comp_names) in derived_systems {
        comp_names.sort();
        comp_names.dedup();
        if !systems.iter().any(|s| s.name == sys_name) {
            systems.push(CobieSystem {
                name: sys_name.clone(),
                category: "System".to_owned(),
                component_names: comp_names,
                description: format!("Derived system {sys_name}"),
            });
        }
    }

    // 6. Extract NodeKind::Parameter / NodePayload::ScalarParam as COBie Attributes.
    for node in graph.nodes().values() {
        if let NodePayload::ScalarParam { value, unit } = &node.payload {
            if !value.is_finite() {
                return Err(CostError::ExportError {
                    reason: format!("non-finite scalar parameter on '{}'", node.name),
                });
            }
            let (sheet_name, row_name) = node
                .inputs
                .iter()
                .find_map(|id| {
                    component_by_id
                        .get(id)
                        .map(|n| ("Component".to_owned(), n.clone()))
                        .or_else(|| space_by_id.get(id).map(|n| ("Space".to_owned(), n.clone())))
                        .or_else(|| {
                            level_by_id
                                .get(id)
                                .map(|(n, _)| ("Floor".to_owned(), n.clone()))
                        })
                })
                .unwrap_or_else(|| ("Facility".to_owned(), meta.facility_name.clone()));

            attributes.push(CobieAttribute {
                name: node.name.clone(),
                category: "Parameter".to_owned(),
                sheet_name,
                row_name,
                value: format!("{:.3}", round_qty(*value, 3)),
                unit: if unit.trim().is_empty() {
                    "n/a".to_owned()
                } else {
                    unit.clone()
                },
                ext_object: "IfcPropertySingleValue".to_owned(),
                ext_identifier: node.guid.as_str().to_owned(),
                description: format!("Parametric scalar node {}", node.id.0),
            });
        }
    }

    let types: Vec<CobieType> = types_map.into_values().collect();

    Ok(CobieWorkbook {
        metadata: meta.clone(),
        contacts,
        floors,
        spaces,
        zones,
        types,
        components,
        systems,
        attributes,
    })
}

fn nearest_floor_name(floors: &[CobieFloor], z_m: f64) -> Option<String> {
    floors
        .iter()
        .min_by(|a, b| {
            (a.elevation - z_m)
                .abs()
                .total_cmp(&(b.elevation - z_m).abs())
        })
        .map(|f| f.name.clone())
}

fn collect_custom_json_attributes(
    val: &serde_json::Value,
    sheet_name: &str,
    row_name: &str,
    node: &PigNode,
    out: &mut Vec<CobieAttribute>,
) {
    let Some(obj) = val.as_object() else {
        return;
    };
    for (key, item) in obj {
        let scalar = match item {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Number(n) => n.to_string(),
            serde_json::Value::Bool(b) => b.to_string(),
            _ => continue,
        };
        out.push(CobieAttribute {
            name: key.clone(),
            category: "CustomJson".to_owned(),
            sheet_name: sheet_name.to_owned(),
            row_name: row_name.to_owned(),
            value: scalar,
            unit: "n/a".to_owned(),
            ext_object: "IfcPropertySingleValue".to_owned(),
            ext_identifier: node.guid.as_str().to_owned(),
            description: format!("Custom JSON attribute '{key}'"),
        });
    }
}

fn start_worksheet_xml(
    xml: &mut String,
    tab_selected: bool,
    col_widths: impl IntoIterator<Item = u16>,
) {
    xml.push_str(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\n\
  <sheetViews>\n",
    );
    if tab_selected {
        xml.push_str(
            "    <sheetView tabSelected=\"1\" workbookViewId=\"0\">\n\
      <pane ySplit=\"1\" topLeftCell=\"A2\" activePane=\"bottomLeft\" state=\"frozen\"/>\n\
    </sheetView>\n",
        );
    } else {
        xml.push_str(
            "    <sheetView workbookViewId=\"0\">\n\
      <pane ySplit=\"1\" topLeftCell=\"A2\" activePane=\"bottomLeft\" state=\"frozen\"/>\n\
    </sheetView>\n",
        );
    }
    xml.push_str("  </sheetViews>\n  <cols>\n");
    for (idx, width) in col_widths.into_iter().enumerate() {
        let col_num = idx + 1;
        let _ = writeln!(
            xml,
            "    <col min=\"{col_num}\" max=\"{col_num}\" width=\"{width}\" customWidth=\"1\"/>"
        );
    }
    xml.push_str("  </cols>\n  <sheetData>\n");
}

fn finish_worksheet_xml(xml: &mut String) {
    xml.push_str("  </sheetData>\n</worksheet>\n");
}

fn push_header_row(xml: &mut String, cols: &[(&str, ColKind, u16)]) {
    xml.push_str("    <row r=\"1\">");
    for (idx, &(title, kind, _)) in cols.iter().enumerate() {
        let col = col_letters(idx);
        push_inline_str_cell(xml, CellRef(&col, 1), kind.header_style(), title);
    }
    xml.push_str("</row>\n");
}

enum CellVal<'a> {
    Text(&'a str),
    Num(f64),
    OptNum(Option<f64>),
}

fn push_data_row(
    xml: &mut String,
    row_idx: usize,
    cols: &[(&str, ColKind, u16)],
    values: &[CellVal<'_>],
) {
    let _ = write!(xml, "    <row r=\"{row_idx}\">");
    for (idx, (&(_, kind, _), val)) in cols.iter().zip(values.iter()).enumerate() {
        let col = col_letters(idx);
        let cell_ref = CellRef(&col, row_idx);
        match *val {
            CellVal::Text(text) => push_inline_str_cell(xml, cell_ref, kind.data_style(), text),
            CellVal::Num(num) => {
                push_number_cell(
                    xml,
                    cell_ref,
                    STYLE_DATA_NUMBER,
                    format_args!("{:.3}", round_qty(num, 3)),
                );
            }
            CellVal::OptNum(Some(num)) => {
                push_number_cell(
                    xml,
                    cell_ref,
                    STYLE_DATA_NUMBER,
                    format_args!("{:.3}", round_qty(num, 3)),
                );
            }
            CellVal::OptNum(None) => push_inline_str_cell(xml, cell_ref, kind.data_style(), "n/a"),
        }
    }
    xml.push_str("</row>\n");
}

fn build_instruction_sheet(wb: &CobieWorkbook) -> String {
    let mut xml = String::with_capacity(2048);
    start_worksheet_xml(&mut xml, true, [24, 22, 46, 18, 18]);

    // Row 1: Navy banner
    xml.push_str("    <row r=\"1\">");
    for (idx, title) in ["Title", "Version", "Release", "Status", "Region"]
        .iter()
        .enumerate()
    {
        let col = col_letters(idx);
        push_inline_str_cell(&mut xml, CellRef(&col, 1), STYLE_BANNER, title);
    }
    xml.push_str("</row>\n");

    // Row 2: COBie metadata
    xml.push_str("    <row r=\"2\">");
    for (idx, val) in [
        "COBie 2.4 Handover Workbook",
        "2",
        "4",
        wb.metadata.phase.as_str(),
        wb.metadata.currency_unit.as_str(),
    ]
    .iter()
    .enumerate()
    {
        let col = col_letters(idx);
        push_inline_str_cell(&mut xml, CellRef(&col, 2), STYLE_DEFAULT, val);
    }
    xml.push_str("</row>\n");

    // Color legend rows
    let legend = [
        (
            "Required",
            STYLE_HDR_REQUIRED,
            "Yellow (#FFFF99) - Required data fields",
        ),
        (
            "Reference",
            STYLE_HDR_REFERENCE,
            "Purple (#FFCCFF) - Foreign-key or picklist reference",
        ),
        (
            "External",
            STYLE_HDR_EXTERNAL,
            "Orange (#FFCC99) - External system / IFC object / GlobalId",
        ),
        (
            "Optional",
            STYLE_HDR_OPTIONAL,
            "Green (#CCFFCC) - Optional or regional data",
        ),
    ];
    for (offset, (label, style, desc)) in legend.iter().enumerate() {
        let row = 4 + offset;
        let _ = write!(xml, "    <row r=\"{row}\">");
        push_inline_str_cell(&mut xml, CellRef("A", row), STYLE_BOLD_LABEL, "Color Key");
        push_inline_str_cell(&mut xml, CellRef("B", row), *style, label);
        push_inline_str_cell(&mut xml, CellRef("C", row), STYLE_DEFAULT, desc);
        xml.push_str("</row>\n");
    }

    // Sheet summary rows
    let summary_rows = [
        ("Contact", wb.contacts.len()),
        ("Facility", 1),
        ("Floor", wb.floors.len()),
        ("Space", wb.spaces.len()),
        ("Zone", wb.zones.len()),
        ("Type", wb.types.len()),
        ("Component", wb.components.len()),
        ("System", wb.systems.len()),
        ("Attribute", wb.attributes.len()),
    ];
    for (offset, (sheet, count)) in summary_rows.iter().enumerate() {
        let row = 9 + offset;
        let _ = write!(xml, "    <row r=\"{row}\">");
        push_inline_str_cell(&mut xml, CellRef("A", row), STYLE_BOLD_LABEL, sheet);
        push_number_cell(&mut xml, CellRef("B", row), STYLE_DEFAULT, count);
        push_inline_str_cell(
            &mut xml,
            CellRef("C", row),
            STYLE_DEFAULT,
            wb.metadata.facility_name.as_str(),
        );
        xml.push_str("</row>\n");
    }

    finish_worksheet_xml(&mut xml);
    xml
}

fn build_contact_sheet(wb: &CobieWorkbook) -> String {
    let cols: [(&str, ColKind, u16); 19] = [
        ("Email", ColKind::Required, 28),
        ("CreatedBy", ColKind::Reference, 24),
        ("CreatedOn", ColKind::Required, 22),
        ("Category", ColKind::Reference, 20),
        ("Company", ColKind::Required, 22),
        ("Phone", ColKind::Required, 16),
        ("ExtSystem", ColKind::External, 16),
        ("ExtObject", ColKind::External, 20),
        ("ExtIdentifier", ColKind::External, 26),
        ("Department", ColKind::Optional, 18),
        ("OrganizationCode", ColKind::Optional, 18),
        ("GivenName", ColKind::Optional, 16),
        ("FamilyName", ColKind::Optional, 16),
        ("Street", ColKind::Optional, 18),
        ("PostalBox", ColKind::Optional, 14),
        ("Town", ColKind::Optional, 16),
        ("StateRegion", ColKind::Optional, 16),
        ("PostalCode", ColKind::Optional, 14),
        ("Country", ColKind::Optional, 16),
    ];
    let mut xml = String::with_capacity(2048);
    start_worksheet_xml(&mut xml, false, cols.iter().map(|c| c.2));
    push_header_row(&mut xml, &cols);

    for (idx, c) in wb.contacts.iter().enumerate() {
        let row = idx + 2;
        push_data_row(
            &mut xml,
            row,
            &cols,
            &[
                CellVal::Text(&c.email),
                CellVal::Text(&wb.metadata.created_by),
                CellVal::Text(&wb.metadata.created_on),
                CellVal::Text(&c.category),
                CellVal::Text(&c.company),
                CellVal::Text(&c.phone),
                CellVal::Text(&wb.metadata.external_system),
                CellVal::Text("IfcPersonAndOrganization"),
                CellVal::Text(&c.email),
                CellVal::Text(&c.department),
                CellVal::Text("n/a"),
                CellVal::Text(&c.given_name),
                CellVal::Text(&c.family_name),
                CellVal::Text("n/a"),
                CellVal::Text("n/a"),
                CellVal::Text("n/a"),
                CellVal::Text("n/a"),
                CellVal::Text("n/a"),
                CellVal::Text(&c.country),
            ],
        );
    }

    finish_worksheet_xml(&mut xml);
    xml
}

fn build_facility_sheet(wb: &CobieWorkbook) -> String {
    let cols: [(&str, ColKind, u16); 22] = [
        ("Name", ColKind::Required, 24),
        ("CreatedBy", ColKind::Reference, 24),
        ("CreatedOn", ColKind::Required, 22),
        ("Category", ColKind::Reference, 24),
        ("ProjectName", ColKind::Required, 24),
        ("SiteName", ColKind::Required, 22),
        ("LinearUnits", ColKind::Reference, 16),
        ("AreaUnits", ColKind::Reference, 18),
        ("VolumeUnits", ColKind::Reference, 18),
        ("CurrencyUnit", ColKind::Reference, 14),
        ("AreaMeasurement", ColKind::Required, 18),
        ("ExternalSystem", ColKind::External, 16),
        ("ExternalProjectObject", ColKind::External, 20),
        ("ExternalProjectIdentifier", ColKind::External, 24),
        ("ExternalSiteObject", ColKind::External, 18),
        ("ExternalSiteIdentifier", ColKind::External, 24),
        ("ExternalFacilityObject", ColKind::External, 20),
        ("ExternalFacilityIdentifier", ColKind::External, 24),
        ("Description", ColKind::Optional, 36),
        ("ProjectDescription", ColKind::Optional, 26),
        ("SiteDescription", ColKind::Optional, 24),
        ("Phase", ColKind::Optional, 16),
    ];
    let mut xml = String::with_capacity(2048);
    start_worksheet_xml(&mut xml, false, cols.iter().map(|c| c.2));
    push_header_row(&mut xml, &cols);

    let m = &wb.metadata;
    push_data_row(
        &mut xml,
        2,
        &cols,
        &[
            CellVal::Text(&m.facility_name),
            CellVal::Text(&m.created_by),
            CellVal::Text(&m.created_on),
            CellVal::Text(&m.facility_category),
            CellVal::Text(&m.project_name),
            CellVal::Text(&m.site_name),
            CellVal::Text(&m.linear_units),
            CellVal::Text(&m.area_units),
            CellVal::Text(&m.volume_units),
            CellVal::Text(&m.currency_unit),
            CellVal::Text(&m.area_measurement),
            CellVal::Text(&m.external_system),
            CellVal::Text("IfcProject"),
            CellVal::Text(&m.project_name),
            CellVal::Text("IfcSite"),
            CellVal::Text(&m.site_name),
            CellVal::Text("IfcBuilding"),
            CellVal::Text(&m.facility_name),
            CellVal::Text(&m.description),
            CellVal::Text(&m.project_name),
            CellVal::Text(&m.site_name),
            CellVal::Text(&m.phase),
        ],
    );

    finish_worksheet_xml(&mut xml);
    xml
}

fn build_floor_sheet(wb: &CobieWorkbook) -> String {
    let cols: [(&str, ColKind, u16); 10] = [
        ("Name", ColKind::Required, 22),
        ("CreatedBy", ColKind::Reference, 24),
        ("CreatedOn", ColKind::Required, 22),
        ("Category", ColKind::Reference, 16),
        ("ExtSystem", ColKind::External, 16),
        ("ExtObject", ColKind::External, 20),
        ("ExtIdentifier", ColKind::External, 26),
        ("Description", ColKind::Optional, 30),
        ("Elevation", ColKind::Optional, 14),
        ("Height", ColKind::Optional, 14),
    ];
    let mut xml = String::with_capacity(1024 + wb.floors.len() * 256);
    start_worksheet_xml(&mut xml, false, cols.iter().map(|c| c.2));
    push_header_row(&mut xml, &cols);

    for (idx, floor) in wb.floors.iter().enumerate() {
        push_data_row(
            &mut xml,
            idx + 2,
            &cols,
            &[
                CellVal::Text(&floor.name),
                CellVal::Text(&wb.metadata.created_by),
                CellVal::Text(&wb.metadata.created_on),
                CellVal::Text(&floor.category),
                CellVal::Text(&wb.metadata.external_system),
                CellVal::Text(&floor.ext_object),
                CellVal::Text(&floor.ext_identifier),
                CellVal::Text(&floor.description),
                CellVal::Num(floor.elevation),
                CellVal::Num(floor.height),
            ],
        );
    }

    finish_worksheet_xml(&mut xml);
    xml
}

fn build_space_sheet(wb: &CobieWorkbook) -> String {
    let cols: [(&str, ColKind, u16); 13] = [
        ("Name", ColKind::Required, 22),
        ("CreatedBy", ColKind::Reference, 24),
        ("CreatedOn", ColKind::Required, 22),
        ("Category", ColKind::Reference, 18),
        ("FloorName", ColKind::Reference, 20),
        ("Description", ColKind::Required, 30),
        ("ExtSystem", ColKind::External, 16),
        ("ExtObject", ColKind::External, 16),
        ("ExtIdentifier", ColKind::External, 26),
        ("RoomTag", ColKind::Optional, 14),
        ("UsableHeight", ColKind::Optional, 14),
        ("GrossArea", ColKind::Optional, 14),
        ("NetArea", ColKind::Optional, 14),
    ];
    let mut xml = String::with_capacity(1024 + wb.spaces.len() * 320);
    start_worksheet_xml(&mut xml, false, cols.iter().map(|c| c.2));
    push_header_row(&mut xml, &cols);

    for (idx, sp) in wb.spaces.iter().enumerate() {
        push_data_row(
            &mut xml,
            idx + 2,
            &cols,
            &[
                CellVal::Text(&sp.name),
                CellVal::Text(&wb.metadata.created_by),
                CellVal::Text(&wb.metadata.created_on),
                CellVal::Text(&sp.category),
                CellVal::Text(&sp.floor_name),
                CellVal::Text(&sp.description),
                CellVal::Text(&wb.metadata.external_system),
                CellVal::Text(&sp.ext_object),
                CellVal::Text(&sp.ext_identifier),
                CellVal::Text(&sp.room_tag),
                CellVal::Num(sp.usable_height),
                CellVal::Num(sp.gross_area),
                CellVal::Num(sp.net_area),
            ],
        );
    }

    finish_worksheet_xml(&mut xml);
    xml
}

fn build_zone_sheet(wb: &CobieWorkbook) -> String {
    let cols: [(&str, ColKind, u16); 9] = [
        ("Name", ColKind::Required, 22),
        ("CreatedBy", ColKind::Reference, 24),
        ("CreatedOn", ColKind::Required, 22),
        ("Category", ColKind::Reference, 18),
        ("SpaceNames", ColKind::Reference, 32),
        ("ExtSystem", ColKind::External, 16),
        ("ExtObject", ColKind::External, 16),
        ("ExtIdentifier", ColKind::External, 26),
        ("Description", ColKind::Optional, 30),
    ];
    let mut xml = String::with_capacity(1024 + wb.zones.len() * 256);
    start_worksheet_xml(&mut xml, false, cols.iter().map(|c| c.2));
    push_header_row(&mut xml, &cols);

    for (idx, zone) in wb.zones.iter().enumerate() {
        let joined_spaces = zone.space_names.join(", ");
        push_data_row(
            &mut xml,
            idx + 2,
            &cols,
            &[
                CellVal::Text(&zone.name),
                CellVal::Text(&wb.metadata.created_by),
                CellVal::Text(&wb.metadata.created_on),
                CellVal::Text(&zone.category),
                CellVal::Text(&joined_spaces),
                CellVal::Text(&wb.metadata.external_system),
                CellVal::Text("IfcZone"),
                CellVal::Text(&zone.name),
                CellVal::Text(&zone.description),
            ],
        );
    }

    finish_worksheet_xml(&mut xml);
    xml
}

fn build_type_sheet(wb: &CobieWorkbook) -> String {
    let cols: [(&str, ColKind, u16); 35] = [
        ("Name", ColKind::Required, 28),
        ("CreatedBy", ColKind::Reference, 24),
        ("CreatedOn", ColKind::Required, 22),
        ("Category", ColKind::Reference, 20),
        ("Description", ColKind::Required, 32),
        ("AssetType", ColKind::Reference, 14),
        ("Manufacturer", ColKind::Reference, 22),
        ("ModelNumber", ColKind::Required, 24),
        ("WarrantyGuarantorParts", ColKind::Reference, 22),
        ("WarrantyDurationParts", ColKind::Optional, 18),
        ("WarrantyGuarantorLabor", ColKind::Reference, 22),
        ("WarrantyDurationLabor", ColKind::Optional, 18),
        ("WarrantyDurationUnit", ColKind::Reference, 18),
        ("ExtSystem", ColKind::External, 16),
        ("ExtObject", ColKind::External, 22),
        ("ExtIdentifier", ColKind::External, 26),
        ("ReplacementCost", ColKind::Optional, 16),
        ("ExpectedLife", ColKind::Optional, 14),
        ("DurationUnit", ColKind::Reference, 14),
        ("WarrantyDescription", ColKind::Optional, 22),
        ("NominalLength", ColKind::Optional, 14),
        ("NominalWidth", ColKind::Optional, 14),
        ("NominalHeight", ColKind::Optional, 14),
        ("ModelReference", ColKind::Optional, 16),
        ("Shape", ColKind::Optional, 14),
        ("Size", ColKind::Optional, 14),
        ("Color", ColKind::Optional, 14),
        ("Finish", ColKind::Optional, 14),
        ("Grade", ColKind::Optional, 14),
        ("Material", ColKind::Optional, 18),
        ("Constituents", ColKind::Optional, 16),
        ("Features", ColKind::Optional, 16),
        ("AccessibilityPerformance", ColKind::Optional, 22),
        ("CodePerformance", ColKind::Optional, 18),
        ("SustainabilityPerformance", ColKind::Optional, 22),
    ];
    let mut xml = String::with_capacity(2048 + wb.types.len() * 512);
    start_worksheet_xml(&mut xml, false, cols.iter().map(|c| c.2));
    push_header_row(&mut xml, &cols);

    for (idx, ty) in wb.types.iter().enumerate() {
        let material = if ty.material.is_empty() {
            "n/a"
        } else {
            ty.material.as_str()
        };
        push_data_row(
            &mut xml,
            idx + 2,
            &cols,
            &[
                CellVal::Text(&ty.name),
                CellVal::Text(&wb.metadata.created_by),
                CellVal::Text(&wb.metadata.created_on),
                CellVal::Text(&ty.category),
                CellVal::Text(&ty.description),
                CellVal::Text(&ty.asset_type),
                CellVal::Text(&ty.manufacturer),
                CellVal::Text(&ty.model_number),
                CellVal::Text(&wb.metadata.created_by),
                CellVal::Text("n/a"),
                CellVal::Text(&wb.metadata.created_by),
                CellVal::Text("n/a"),
                CellVal::Text("year"),
                CellVal::Text(&wb.metadata.external_system),
                CellVal::Text(&ty.ext_object),
                CellVal::Text(&ty.ext_identifier),
                CellVal::Text("n/a"),
                CellVal::Text("n/a"),
                CellVal::Text("year"),
                CellVal::Text("n/a"),
                CellVal::OptNum(ty.nominal_length),
                CellVal::OptNum(ty.nominal_width),
                CellVal::OptNum(ty.nominal_height),
                CellVal::Text("n/a"),
                CellVal::Text("n/a"),
                CellVal::Text("n/a"),
                CellVal::Text("n/a"),
                CellVal::Text("n/a"),
                CellVal::Text("n/a"),
                CellVal::Text(material),
                CellVal::Text("n/a"),
                CellVal::Text("n/a"),
                CellVal::Text("n/a"),
                CellVal::Text("n/a"),
                CellVal::Text("n/a"),
            ],
        );
    }

    finish_worksheet_xml(&mut xml);
    xml
}

fn build_component_sheet(wb: &CobieWorkbook) -> String {
    let cols: [(&str, ColKind, u16); 15] = [
        ("Name", ColKind::Required, 24),
        ("CreatedBy", ColKind::Reference, 24),
        ("CreatedOn", ColKind::Required, 22),
        ("TypeName", ColKind::Reference, 28),
        ("Space", ColKind::Reference, 22),
        ("Description", ColKind::Required, 32),
        ("ExtSystem", ColKind::External, 16),
        ("ExtObject", ColKind::External, 22),
        ("ExtIdentifier", ColKind::External, 26),
        ("SerialNumber", ColKind::Optional, 16),
        ("InstallationDate", ColKind::Optional, 18),
        ("WarrantyStartDate", ColKind::Optional, 18),
        ("TagNumber", ColKind::Optional, 16),
        ("BarCode", ColKind::Optional, 16),
        ("AssetIdentifier", ColKind::Optional, 18),
    ];
    let mut xml = String::with_capacity(1024 + wb.components.len() * 384);
    start_worksheet_xml(&mut xml, false, cols.iter().map(|c| c.2));
    push_header_row(&mut xml, &cols);

    for (idx, comp) in wb.components.iter().enumerate() {
        let serial = if comp.serial_number.is_empty() {
            "n/a"
        } else {
            comp.serial_number.as_str()
        };
        push_data_row(
            &mut xml,
            idx + 2,
            &cols,
            &[
                CellVal::Text(&comp.name),
                CellVal::Text(&wb.metadata.created_by),
                CellVal::Text(&wb.metadata.created_on),
                CellVal::Text(&comp.type_name),
                CellVal::Text(&comp.space),
                CellVal::Text(&comp.description),
                CellVal::Text(&wb.metadata.external_system),
                CellVal::Text(&comp.ext_object),
                CellVal::Text(&comp.ext_identifier),
                CellVal::Text(serial),
                CellVal::Text("n/a"),
                CellVal::Text("n/a"),
                CellVal::Text(&comp.tag_number),
                CellVal::Text("n/a"),
                CellVal::Text(&comp.asset_identifier),
            ],
        );
    }

    finish_worksheet_xml(&mut xml);
    xml
}

fn build_system_sheet(wb: &CobieWorkbook) -> String {
    let cols: [(&str, ColKind, u16); 9] = [
        ("Name", ColKind::Required, 22),
        ("CreatedBy", ColKind::Reference, 24),
        ("CreatedOn", ColKind::Required, 22),
        ("Category", ColKind::Reference, 18),
        ("ComponentNames", ColKind::Reference, 36),
        ("ExtSystem", ColKind::External, 16),
        ("ExtObject", ColKind::External, 16),
        ("ExtIdentifier", ColKind::External, 26),
        ("Description", ColKind::Optional, 30),
    ];
    let mut xml = String::with_capacity(1024 + wb.systems.len() * 256);
    start_worksheet_xml(&mut xml, false, cols.iter().map(|c| c.2));
    push_header_row(&mut xml, &cols);

    for (idx, sys) in wb.systems.iter().enumerate() {
        let joined_comps = sys.component_names.join(", ");
        push_data_row(
            &mut xml,
            idx + 2,
            &cols,
            &[
                CellVal::Text(&sys.name),
                CellVal::Text(&wb.metadata.created_by),
                CellVal::Text(&wb.metadata.created_on),
                CellVal::Text(&sys.category),
                CellVal::Text(&joined_comps),
                CellVal::Text(&wb.metadata.external_system),
                CellVal::Text("IfcSystem"),
                CellVal::Text(&sys.name),
                CellVal::Text(&sys.description),
            ],
        );
    }

    finish_worksheet_xml(&mut xml);
    xml
}

fn build_attribute_sheet(wb: &CobieWorkbook) -> String {
    let cols: [(&str, ColKind, u16); 13] = [
        ("Name", ColKind::Required, 22),
        ("CreatedBy", ColKind::Reference, 24),
        ("CreatedOn", ColKind::Required, 22),
        ("Category", ColKind::Reference, 18),
        ("SheetName", ColKind::Reference, 16),
        ("RowName", ColKind::Reference, 24),
        ("Value", ColKind::Required, 20),
        ("Unit", ColKind::Reference, 16),
        ("ExtSystem", ColKind::External, 16),
        ("ExtObject", ColKind::External, 24),
        ("ExtIdentifier", ColKind::External, 26),
        ("Description", ColKind::Optional, 32),
        ("AllowedValues", ColKind::Optional, 18),
    ];
    let mut xml = String::with_capacity(1024 + wb.attributes.len() * 320);
    start_worksheet_xml(&mut xml, false, cols.iter().map(|c| c.2));
    push_header_row(&mut xml, &cols);

    for (idx, attr) in wb.attributes.iter().enumerate() {
        push_data_row(
            &mut xml,
            idx + 2,
            &cols,
            &[
                CellVal::Text(&attr.name),
                CellVal::Text(&wb.metadata.created_by),
                CellVal::Text(&wb.metadata.created_on),
                CellVal::Text(&attr.category),
                CellVal::Text(&attr.sheet_name),
                CellVal::Text(&attr.row_name),
                CellVal::Text(&attr.value),
                CellVal::Text(&attr.unit),
                CellVal::Text(&wb.metadata.external_system),
                CellVal::Text(&attr.ext_object),
                CellVal::Text(&attr.ext_identifier),
                CellVal::Text(&attr.description),
                CellVal::Text("n/a"),
            ],
        );
    }

    finish_worksheet_xml(&mut xml);
    xml
}

/// Serializes a [`CobieWorkbook`] into a 10-sheet OOXML `.xlsx` archive in memory.
pub fn to_cobie_xlsx_bytes(workbook: &CobieWorkbook) -> Result<Vec<u8>, CostError> {
    validate_metadata(&workbook.metadata)?;

    let content_types_xml = build_content_types_xml(COBIE_SHEET_NAMES.len());
    let workbook_xml = build_workbook_xml(&COBIE_SHEET_NAMES);
    let workbook_rels_xml = build_workbook_rels_xml(COBIE_SHEET_NAMES.len());

    let sheet1 = build_instruction_sheet(workbook);
    let sheet2 = build_contact_sheet(workbook);
    let sheet3 = build_facility_sheet(workbook);
    let sheet4 = build_floor_sheet(workbook);
    let sheet5 = build_space_sheet(workbook);
    let sheet6 = build_zone_sheet(workbook);
    let sheet7 = build_type_sheet(workbook);
    let sheet8 = build_component_sheet(workbook);
    let sheet9 = build_system_sheet(workbook);
    let sheet10 = build_attribute_sheet(workbook);

    let entries: [(&str, &[u8]); 15] = [
        ("[Content_Types].xml", content_types_xml.as_bytes()),
        ("_rels/.rels", ROOT_RELS_XML.as_bytes()),
        ("xl/workbook.xml", workbook_xml.as_bytes()),
        ("xl/_rels/workbook.xml.rels", workbook_rels_xml.as_bytes()),
        ("xl/styles.xml", COBIE_STYLES_XML.as_bytes()),
        ("xl/worksheets/sheet1.xml", sheet1.as_bytes()),
        ("xl/worksheets/sheet2.xml", sheet2.as_bytes()),
        ("xl/worksheets/sheet3.xml", sheet3.as_bytes()),
        ("xl/worksheets/sheet4.xml", sheet4.as_bytes()),
        ("xl/worksheets/sheet5.xml", sheet5.as_bytes()),
        ("xl/worksheets/sheet6.xml", sheet6.as_bytes()),
        ("xl/worksheets/sheet7.xml", sheet7.as_bytes()),
        ("xl/worksheets/sheet8.xml", sheet8.as_bytes()),
        ("xl/worksheets/sheet9.xml", sheet9.as_bytes()),
        ("xl/worksheets/sheet10.xml", sheet10.as_bytes()),
    ];

    pack_zip_stored(&entries)
}

/// Extracts COBie 2.4 handover data from `graph` and serializes it directly to `.xlsx` bytes.
pub fn export_pig_to_cobie_xlsx(
    graph: &PigGraph,
    meta: &CobieMetadata,
) -> Result<Vec<u8>, CostError> {
    let workbook = extract_cobie_from_pig(graph, meta)?;
    to_cobie_xlsx_bytes(&workbook)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use aecr_pig::{ContentHash, ElementGuid, NodeId, NodeKind, NodePayload, PigGraph, PigNode};

    use super::{
        COBIE_SHEET_NAMES, CobieContact, CobieMetadata, CobieSystem, CobieZone, col_letters,
        export_pig_to_cobie_xlsx, extract_cobie_from_pig,
    };
    use crate::error::CostError;

    const LOCAL_FILE_HEADER_SIG: u32 = 0x0403_4b50;
    const CENTRAL_DIR_HEADER_SIG: u32 = 0x0201_4b50;
    const EOCD_SIG: u32 = 0x0605_4b50;

    fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16, CostError> {
        let slice = bytes
            .get(offset..offset + 2)
            .ok_or_else(|| CostError::ExportError {
                reason: format!("truncated u16 at offset {offset}"),
            })?;
        Ok(u16::from_le_bytes([slice[0], slice[1]]))
    }

    fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, CostError> {
        let slice = bytes
            .get(offset..offset + 4)
            .ok_or_else(|| CostError::ExportError {
                reason: format!("truncated u32 at offset {offset}"),
            })?;
        Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    fn parse_stored_zip(bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, CostError> {
        if bytes.len() < 22 {
            return Err(CostError::ExportError {
                reason: "archive shorter than EOCD".to_owned(),
            });
        }
        let eocd_off = bytes.len() - 22;
        assert_eq!(read_u32_le(bytes, eocd_off)?, EOCD_SIG);
        let entry_count = usize::from(read_u16_le(bytes, eocd_off + 10)?);
        let cd_size = read_u32_le(bytes, eocd_off + 12)? as usize;
        let cd_offset = read_u32_le(bytes, eocd_off + 16)? as usize;
        assert_eq!(cd_offset + cd_size, eocd_off);

        let mut files = BTreeMap::new();
        let mut cursor = cd_offset;
        for _ in 0..entry_count {
            assert_eq!(read_u32_le(bytes, cursor)?, CENTRAL_DIR_HEADER_SIG);
            let comp_size = read_u32_le(bytes, cursor + 20)? as usize;
            let uncomp_size = read_u32_le(bytes, cursor + 24)? as usize;
            let name_len = usize::from(read_u16_le(bytes, cursor + 28)?);
            let extra_len = usize::from(read_u16_le(bytes, cursor + 30)?);
            let comment_len = usize::from(read_u16_le(bytes, cursor + 32)?);
            let local_off = read_u32_le(bytes, cursor + 42)? as usize;
            assert_eq!(comp_size, uncomp_size);

            let name_bytes = bytes
                .get(cursor + 46..cursor + 46 + name_len)
                .ok_or_else(|| CostError::ExportError {
                    reason: "truncated CD filename".to_owned(),
                })?;
            let name =
                String::from_utf8(name_bytes.to_vec()).map_err(|e| CostError::ExportError {
                    reason: e.to_string(),
                })?;

            assert_eq!(read_u32_le(bytes, local_off)?, LOCAL_FILE_HEADER_SIG);
            let local_name_len = usize::from(read_u16_le(bytes, local_off + 26)?);
            let local_extra_len = usize::from(read_u16_le(bytes, local_off + 28)?);
            let data_start = local_off + 30 + local_name_len + local_extra_len;
            let payload = bytes
                .get(data_start..data_start + uncomp_size)
                .ok_or_else(|| CostError::ExportError {
                    reason: "truncated local file payload".to_owned(),
                })?;

            files.insert(name, payload.to_vec());
            cursor += 46 + name_len + extra_len + comment_len;
        }
        assert_eq!(cursor, eocd_off);
        Ok(files)
    }

    fn make_test_node(
        id: u64,
        name: &str,
        kind: NodeKind,
        inputs: Vec<NodeId>,
        payload: NodePayload,
    ) -> PigNode {
        PigNode {
            id: NodeId(id),
            guid: ElementGuid::from_seed(format!("cobie-test-{id}-{name}").as_bytes()),
            name: name.to_owned(),
            kind,
            inputs,
            anchors: Vec::new(),
            payload,
            content_hash: ContentHash::ZERO,
        }
    }

    fn build_sample_pig_graph() -> Result<PigGraph, Box<dyn std::error::Error>> {
        let mut graph = PigGraph::new();
        graph.insert_node(make_test_node(
            1,
            "Level 01",
            NodeKind::Datum,
            Vec::new(),
            NodePayload::Level {
                elevation_m: 0.0,
                name: "Level 01".to_owned(),
            },
        ))?;
        graph.insert_node(make_test_node(
            2,
            "Level 02",
            NodeKind::Datum,
            Vec::new(),
            NodePayload::Level {
                elevation_m: 3.6,
                name: "Level 02".to_owned(),
            },
        ))?;
        graph.insert_node(make_test_node(
            10,
            "Lobby 101",
            NodeKind::Space,
            vec![NodeId(1)],
            NodePayload::BoxSolid {
                origin: [0.0, 0.0, 0.0],
                size: [8.0, 6.0, 3.4],
            },
        ))?;
        graph.insert_node(make_test_node(
            20,
            "South Exterior Wall",
            NodeKind::SolidFeature,
            vec![NodeId(1)],
            NodePayload::BoxSolid {
                origin: [0.0, 0.0, 0.0],
                size: [8.0, 0.25, 3.6],
            },
        ))?;
        graph.insert_node(make_test_node(
            21,
            "Main Entry Door",
            NodeKind::Opening,
            vec![NodeId(20), NodeId(10)],
            NodePayload::BoxSolid {
                origin: [3.4, 0.0, 0.0],
                size: [1.2, 0.25, 2.2],
            },
        ))?;
        graph.insert_node(make_test_node(
            30,
            "FireRatingHours",
            NodeKind::Parameter,
            vec![NodeId(20)],
            NodePayload::ScalarParam {
                value: 2.0,
                unit: "hr".to_owned(),
            },
        ))?;
        Ok(graph)
    }

    #[test]
    fn col_letters_handles_single_and_double_letter_columns() {
        assert_eq!(col_letters(0), "A");
        assert_eq!(col_letters(25), "Z");
        assert_eq!(col_letters(26), "AA");
        assert_eq!(col_letters(34), "AI");
    }

    #[test]
    fn cobie_extraction_and_xlsx_pack_all_ten_sheets_and_styles()
    -> Result<(), Box<dyn std::error::Error>> {
        let graph = build_sample_pig_graph()?;
        let meta = CobieMetadata {
            project_name: "Meridian Tower".to_owned(),
            site_name: "Parcel A".to_owned(),
            facility_name: "Meridian Office".to_owned(),
            created_by: "lead.bim@meridian.example".to_owned(),
            contacts: vec![CobieContact {
                email: "lead.bim@meridian.example".to_owned(),
                category: "BIM Manager".to_owned(),
                company: "Meridian Studio".to_owned(),
                phone: "+1-555-0100".to_owned(),
                department: "Digital Delivery".to_owned(),
                given_name: "Aina".to_owned(),
                family_name: "Rahman".to_owned(),
                country: "Malaysia".to_owned(),
            }],
            zones: vec![CobieZone {
                name: "Public Zone".to_owned(),
                category: "Circulation".to_owned(),
                space_names: vec!["Lobby 101".to_owned()],
                description: "Ground floor public access zone".to_owned(),
            }],
            systems: vec![CobieSystem {
                name: "Building Envelope".to_owned(),
                category: "Architectural".to_owned(),
                component_names: vec![
                    "South Exterior Wall".to_owned(),
                    "Main Entry Door".to_owned(),
                ],
                description: "Exterior wall and entry assembly".to_owned(),
            }],
            ..CobieMetadata::default()
        };

        let wb = extract_cobie_from_pig(&graph, &meta)?;
        assert_eq!(wb.floors.len(), 2);
        assert_eq!(wb.floors[0].name, "Level 01");
        assert!((wb.floors[0].height - 3.6).abs() < 1e-6);
        assert_eq!(wb.spaces.len(), 1);
        assert_eq!(wb.spaces[0].name, "Lobby 101");
        assert_eq!(wb.spaces[0].floor_name, "Level 01");
        assert!((wb.spaces[0].gross_area - 48.0).abs() < 1e-6);
        assert_eq!(wb.types.len(), 2);
        assert_eq!(wb.components.len(), 2);
        assert!(
            wb.attributes
                .iter()
                .any(|a| a.name == "FireRatingHours" && a.row_name == "South Exterior Wall")
        );

        let bytes = export_pig_to_cobie_xlsx(&graph, &meta)?;
        assert!(bytes.starts_with(b"PK\x03\x04"));
        let files = parse_stored_zip(&bytes)?;
        assert_eq!(files.len(), 15);

        let workbook_xml = String::from_utf8(
            files
                .get("xl/workbook.xml")
                .cloned()
                .ok_or("missing xl/workbook.xml")?,
        )?;
        let mut last_pos = 0_usize;
        for (idx, sheet_name) in COBIE_SHEET_NAMES.iter().enumerate() {
            let needle = format!("name=\"{sheet_name}\"");
            let pos = workbook_xml
                .find(&needle)
                .ok_or_else(|| format!("missing sheet {sheet_name}"))?;
            assert!(pos >= last_pos, "sheet {sheet_name} out of order");
            last_pos = pos;

            let sheet_path = format!("xl/worksheets/sheet{}.xml", idx + 1);
            let sheet_xml = String::from_utf8(
                files
                    .get(&sheet_path)
                    .cloned()
                    .ok_or_else(|| format!("missing {sheet_path}"))?,
            )?;
            assert!(
                sheet_xml.contains("<pane ySplit=\"1\" topLeftCell=\"A2\" activePane=\"bottomLeft\" state=\"frozen\"/>"),
                "missing frozen header pane in {sheet_path}"
            );
        }

        let styles_xml = String::from_utf8(
            files
                .get("xl/styles.xml")
                .cloned()
                .ok_or("missing xl/styles.xml")?,
        )?;
        for hex in ["FF1E3A5F", "FFFFFF99", "FFFFCCFF", "FFFFCC99", "FFCCFFCC"] {
            assert!(
                styles_xml.contains(hex),
                "COBie styles.xml missing official color {hex}"
            );
        }

        let floor_xml = String::from_utf8(
            files
                .get("xl/worksheets/sheet4.xml")
                .cloned()
                .ok_or("missing sheet4.xml")?,
        )?;
        assert!(floor_xml.contains("Level 01"));
        assert!(floor_xml.contains("IfcBuildingStorey"));

        let comp_xml = String::from_utf8(
            files
                .get("xl/worksheets/sheet8.xml")
                .cloned()
                .ok_or("missing sheet8.xml")?,
        )?;
        assert!(comp_xml.contains("South Exterior Wall"));
        assert!(comp_xml.contains("Main Entry Door"));

        let attr_xml = String::from_utf8(
            files
                .get("xl/worksheets/sheet10.xml")
                .cloned()
                .ok_or("missing sheet10.xml")?,
        )?;
        assert!(attr_xml.contains("FireRatingHours"));

        Ok(())
    }
}
