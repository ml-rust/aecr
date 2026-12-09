//! IFC4 / IFC4.3 ADD2 STEP Part 21 import into [`aecr_pig::PigGraph`] and [`aecr_pig::CommandBus`].

use std::collections::{BTreeMap, BTreeSet};

use aecr_pig::{
    ActorId, Command, CommandBus, CommandRecord, ContentHash, DatumAnchor, ElementGuid, NodeId,
    NodeKind, NodePayload, PigGraph, PigNode, SharedCoordinates,
};
use ifcr::schema::{
    ElementProperties, Georeferencing, IfcSchemaVersion, PlacementTable, SpatialNodeKind,
    SpatialTree, UnitContext, build_placement_table_with_scale_bytes, build_spatial_tree_bytes,
    extract_elements_properties_bytes, extract_georeferencing_with_units_bytes,
};
use ifcr::step::{EntityIndex, ScanLimits, build_inverse_graph, index_bytes, parse_header};

use super::config::{IfcImportConfig, IfcImportReport};
use super::error::AecrIfcError;
use super::geom_read::read_product_extrusion;
use super::import_pig::{import_via_pig_pset, record_old_id};
use super::pset::{DecodedPigPset, ExportAnchorRecord, extract_pig_pset, remap_anchor};
use super::step_read::{
    IDENTITY_MAT4, StepReadCtx, opt_real, req_entity_ref, req_guid, transform_point3,
};
use super::third_party::{extrusion_to_box, import_third_party_product};

pub(crate) struct ParsedIfcEnv<'a> {
    pub step: StepReadCtx<'a>,
    pub spatial: SpatialTree,
    pub placements: PlacementTable,
    pub world_mats: Vec<[f64; 16]>,
    pub georef: Option<Georeferencing>,
    pub props_by_id: BTreeMap<u64, ElementProperties>,
    pub opening_to_fill: BTreeMap<u64, u64>,
    pub filled_element_ids: BTreeSet<u64>,
    pub product_to_storey: BTreeMap<u64, u64>,
    pub cfg: &'a IfcImportConfig,
}

impl<'a> ParsedIfcEnv<'a> {
    pub(crate) fn world_mat_of(&self, entity_id: u64) -> [f64; 16] {
        self.placements
            .product_placement_slot(entity_id)
            .and_then(|slot| self.world_mats.get(slot as usize).copied())
            .unwrap_or(IDENTITY_MAT4)
    }

    pub(crate) fn apply_georef_m(&self, pt_m: [f64; 3]) -> [f64; 3] {
        let Some(geo) = &self.georef else {
            return pt_m;
        };
        let inv = 1.0 / self.step.length_to_meters;
        let mapped = geo.local_to_map([pt_m[0] * inv, pt_m[1] * inv, pt_m[2] * inv]);
        let m_scale = geo.projected_crs.map_unit_to_meters;
        [
            mapped[0] * m_scale,
            mapped[1] * m_scale,
            mapped[2] * m_scale,
        ]
    }

    pub(crate) fn pig_pset_of(
        &self,
        entity_id: u64,
    ) -> Result<Option<DecodedPigPset>, AecrIfcError> {
        Ok(self
            .props_by_id
            .get(&entity_id)
            .map(extract_pig_pset)
            .transpose()?
            .flatten())
    }
}

pub(crate) struct ImportBuilder {
    next_id: u64,
    pub ordered_nodes: Vec<PigNode>,
    pub guid_to_new: BTreeMap<ElementGuid, NodeId>,
    pub old_to_new: BTreeMap<NodeId, NodeId>,
    pub storey_entity_to_level: BTreeMap<u64, (NodeId, f64)>,
    pub levels_elev: Vec<(NodeId, f64)>,
    pub struct_by_guid: BTreeMap<ElementGuid, NodeId>,
    pub struct_by_pos: BTreeMap<[i64; 3], NodeId>,
    pub report: IfcImportReport,
}

impl ImportBuilder {
    fn new(start_id: u64) -> Self {
        Self {
            next_id: start_id.max(1),
            ordered_nodes: Vec::new(),
            guid_to_new: BTreeMap::new(),
            old_to_new: BTreeMap::new(),
            storey_entity_to_level: BTreeMap::new(),
            levels_elev: Vec::new(),
            struct_by_guid: BTreeMap::new(),
            struct_by_pos: BTreeMap::new(),
            report: IfcImportReport::default(),
        }
    }

    pub(crate) fn alloc_id(&mut self) -> NodeId {
        let id = NodeId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    pub(crate) fn push_node(&mut self, node: PigNode) {
        self.guid_to_new.insert(node.guid.clone(), node.id);
        self.ordered_nodes.push(node);
    }

    pub(crate) fn match_storey(
        &self,
        env: &ParsedIfcEnv<'_>,
        product_id: u64,
        z_m: f64,
    ) -> Option<(NodeId, f64)> {
        if let Some(&storey_id) = env.product_to_storey.get(&product_id)
            && let Some(&pair) = self.storey_entity_to_level.get(&storey_id)
        {
            return Some(pair);
        }
        let tol = env.cfg.elevation_tolerance_m;
        let mut best: Option<(f64, NodeId, f64)> = None;
        for &(id, elev) in &self.levels_elev {
            let diff = (z_m - elev).abs();
            if diff <= tol && best.is_none_or(|(bd, _, _)| diff < bd) {
                best = Some((diff, id, elev));
            }
        }
        best.map(|(_, id, elev)| (id, elev))
    }

    pub(crate) fn remap_anchors(&self, records: &[ExportAnchorRecord]) -> Vec<DatumAnchor> {
        records
            .iter()
            .filter_map(|rec| remap_anchor(rec, &self.guid_to_new, &self.old_to_new))
            .collect()
    }

    pub(crate) fn remap_inputs(&self, old_inputs: &[NodeId]) -> Vec<NodeId> {
        old_inputs
            .iter()
            .filter_map(|old| self.old_to_new.get(old).copied())
            .collect()
    }
}

/// Parses an IFC4 / IFC4.3 ADD2 STEP byte slice into a standalone [`PigGraph`] and summary report.
pub fn import_ifc_bytes(
    bytes: &[u8],
    cfg: &IfcImportConfig,
) -> Result<(PigGraph, IfcImportReport), AecrIfcError> {
    let (nodes, shared_coords, report) = extract_pig_nodes(bytes, 1, cfg)?;
    let mut graph = PigGraph::new();
    if let Some(coords) = shared_coords {
        graph.set_shared_coords(coords)?;
    }
    for node in nodes {
        graph.insert_node(node)?;
    }
    Ok((graph, report))
}

/// Atomically imports an IFC4 / IFC4.3 ADD2 STEP byte slice into an existing [`CommandBus`].
///
/// Inserts all levels, spaces, structural nodes, and elements in topological order via one
/// [`CommandBus::apply_batch`] transaction so the full import can be undone in a single step.
pub fn import_ifc_into_bus(
    bytes: &[u8],
    bus: &mut CommandBus,
    actor: ActorId,
    timestamp_utc_ns: u64,
    cfg: &IfcImportConfig,
) -> Result<(CommandRecord, IfcImportReport), AecrIfcError> {
    let start_id = bus
        .graph()
        .nodes()
        .keys()
        .next_back()
        .map_or(1, |id| id.0.saturating_add(1));
    let (nodes, shared_coords, report) = extract_pig_nodes(bytes, start_id, cfg)?;
    if nodes.is_empty() {
        return Err(AecrIfcError::InvalidModel(
            "IFC file contains no importable storeys, spaces, or elements".to_owned(),
        ));
    }
    let mut commands = Vec::with_capacity(nodes.len() + usize::from(shared_coords.is_some()));
    if let Some(coords) = shared_coords {
        commands.push(Command::SetSharedCoordinates { coords });
    }
    commands.extend(nodes.into_iter().map(|node| Command::UpsertNode { node }));
    let record = bus.apply_batch(actor, timestamp_utc_ns, commands)?;
    Ok((record, report))
}

fn extract_pig_nodes(
    bytes: &[u8],
    start_id: u64,
    cfg: &IfcImportConfig,
) -> Result<(Vec<PigNode>, Option<SharedCoordinates>, IfcImportReport), AecrIfcError> {
    cfg.validate()?;
    let limits = ScanLimits::default();
    let header = parse_header(bytes, &limits)?;
    let _schema = IfcSchemaVersion::from_header(&header)?;
    let index = index_bytes(bytes, &limits)?;
    let inverse = build_inverse_graph(bytes, &index, &limits)?;
    let units = UnitContext::from_bytes(bytes, &index, &limits)?;
    let spatial = build_spatial_tree_bytes(bytes, &index, &limits)?;
    let placements = build_placement_table_with_scale_bytes(
        bytes,
        &index,
        &inverse,
        units.length_to_meters,
        &limits,
    )?;
    let world_mats = placements.eval_world_matrices_cpu();
    let georef = extract_georeferencing_with_units_bytes(bytes, &index, &units, &limits)?;

    let step = StepReadCtx {
        bytes,
        index: &index,
        limits: &limits,
        length_to_meters: units.length_to_meters,
    };

    let product_ids = collect_query_entity_ids(&index, &spatial);
    let props_vec =
        extract_elements_properties_bytes(bytes, &index, &inverse, &product_ids, &limits)?;
    let mut props_by_id = BTreeMap::new();
    for p in props_vec {
        props_by_id.insert(p.element_id, p);
    }

    let (opening_to_fill, filled_element_ids) = collect_fill_relations(&step)?;
    let product_to_storey = collect_product_storeys(&index, &spatial);

    let env = ParsedIfcEnv {
        step,
        spatial,
        placements,
        world_mats,
        georef,
        props_by_id,
        opening_to_fill,
        filled_element_ids,
        product_to_storey,
        cfg,
    };

    let mut ib = ImportBuilder::new(start_id);
    import_storeys(&env, &mut ib)?;
    import_spaces(&env, &mut ib)?;
    import_products(&env, &mut ib)?;

    let shared_coords = env.georef.as_ref().map(georef_to_shared_coords);
    Ok((ib.ordered_nodes, shared_coords, ib.report))
}

fn georef_to_shared_coords(geo: &Georeferencing) -> SharedCoordinates {
    let crs_epsg = geo.projected_crs.name.as_deref().and_then(parse_epsg_code);
    let m_scale = geo.projected_crs.map_unit_to_meters;
    let mc = &geo.map_conversion;
    let survey_point_m = [
        mc.eastings * m_scale,
        mc.northings * m_scale,
        mc.orthogonal_height * m_scale,
    ];
    let true_north_rad = mc.x_axis_ordinate.atan2(mc.x_axis_abscissa);
    SharedCoordinates {
        crs_epsg,
        project_base_point_m: [0.0; 3],
        survey_point_m,
        true_north_rad,
    }
}

fn parse_epsg_code(name: &str) -> Option<u32> {
    let trimmed = name.trim();
    let (prefix, code) = trimmed.split_once(':')?;
    if prefix.trim().eq_ignore_ascii_case("EPSG") {
        code.trim().parse::<u32>().ok()
    } else {
        None
    }
}

fn collect_query_entity_ids(index: &EntityIndex, spatial: &SpatialTree) -> Vec<u64> {
    let mut ids = BTreeSet::new();
    for (idx, &kind) in spatial.kinds.iter().enumerate() {
        if matches!(
            kind,
            SpatialNodeKind::BuildingStorey | SpatialNodeKind::Space
        ) && let Some(&eid) = spatial.entity_ids.get(idx)
        {
            ids.insert(eid);
        }
    }
    for (slot, &tid) in index.type_ids().iter().enumerate() {
        let Some(tname) = index.type_name(tid) else {
            continue;
        };
        if (is_supported_product_type(tname)
            || matches!(tname, "IFCOPENINGELEMENT" | "IFCDOOR" | "IFCWINDOW"))
            && let Some(&eid) = index.ids().get(slot)
        {
            ids.insert(eid);
        }
    }
    ids.into_iter().collect()
}

fn collect_fill_relations(
    step: &StepReadCtx<'_>,
) -> Result<(BTreeMap<u64, u64>, BTreeSet<u64>), AecrIfcError> {
    let mut map = BTreeMap::new();
    let mut fills = BTreeSet::new();
    let Some(tid) = step.index.types.id_of("IFCRELFILLSELEMENT") else {
        return Ok((map, fills));
    };
    for (slot, &t) in step.index.type_ids().iter().enumerate() {
        if t != tid {
            continue;
        }
        let Some(&eid) = step.index.ids().get(slot) else {
            continue;
        };
        let rec = step.read_simple(eid)?;
        let opening_id = req_entity_ref(&rec, 4)?;
        let fill_id = req_entity_ref(&rec, 5)?;
        map.insert(opening_id, fill_id);
        fills.insert(fill_id);
    }
    Ok((map, fills))
}

fn collect_product_storeys(index: &EntityIndex, spatial: &SpatialTree) -> BTreeMap<u64, u64> {
    let mut map = BTreeMap::new();
    for (node_idx, &kind) in spatial.kinds.iter().enumerate() {
        if kind != SpatialNodeKind::BuildingStorey {
            continue;
        }
        let Some(&storey_id) = spatial.entity_ids.get(node_idx) else {
            continue;
        };
        for &slot in spatial.contained(node_idx as u32) {
            if let Some(&prod_id) = index.ids().get(slot as usize) {
                map.insert(prod_id, storey_id);
            }
        }
    }
    map
}

fn import_storeys(env: &ParsedIfcEnv<'_>, ib: &mut ImportBuilder) -> Result<(), AecrIfcError> {
    let mut storeys: Vec<(f64, u64, ElementGuid, String)> = Vec::new();
    for (idx, &kind) in env.spatial.kinds.iter().enumerate() {
        if kind != SpatialNodeKind::BuildingStorey {
            continue;
        }
        let eid = env.spatial.entity_ids[idx];
        let rec = env.step.read_simple(eid)?;
        let guid = ElementGuid::from_ifc_guid(env.spatial.guids[idx]);
        let name = env.spatial.names[idx]
            .clone()
            .unwrap_or_else(|| format!("Level-{}", idx + 1));
        let elev_m = match opt_real(&rec, 9)? {
            Some(raw) => env.apply_georef_m([0.0, 0.0, raw * env.step.length_to_meters])[2],
            None => env.apply_georef_m(transform_point3(env.world_mat_of(eid), [0.0; 3]))[2],
        };
        storeys.push((elev_m, eid, guid, name));
    }
    storeys.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    for (elev_m, eid, guid, fallback_name) in storeys {
        let new_id = ib.alloc_id();
        let pset = env.pig_pset_of(eid)?;
        let (node_name, payload, anchors, inputs) = if let Some(pig) = pset {
            record_old_id(env, eid, new_id, ib);
            let payload: NodePayload = serde_json::from_str(&pig.payload_json)?;
            (
                pig.name,
                payload,
                ib.remap_anchors(&pig.anchors),
                ib.remap_inputs(&pig.inputs),
            )
        } else {
            (
                fallback_name.clone(),
                NodePayload::Level {
                    elevation_m: elev_m,
                    name: fallback_name,
                },
                Vec::new(),
                Vec::new(),
            )
        };
        let resolved_elev = match &payload {
            NodePayload::Level { elevation_m, .. } => *elevation_m,
            _ => elev_m,
        };
        ib.storey_entity_to_level
            .insert(eid, (new_id, resolved_elev));
        ib.levels_elev.push((new_id, resolved_elev));
        ib.push_node(PigNode {
            id: new_id,
            guid,
            name: node_name,
            kind: NodeKind::Datum,
            inputs,
            anchors,
            payload,
            content_hash: ContentHash::ZERO,
        });
        ib.report.storeys += 1;
    }
    Ok(())
}

fn import_spaces(env: &ParsedIfcEnv<'_>, ib: &mut ImportBuilder) -> Result<(), AecrIfcError> {
    for (idx, &kind) in env.spatial.kinds.iter().enumerate() {
        if kind != SpatialNodeKind::Space {
            continue;
        }
        let eid = env.spatial.entity_ids[idx];
        let guid = ElementGuid::from_ifc_guid(env.spatial.guids[idx]);
        let fallback_name = env.spatial.names[idx]
            .clone()
            .unwrap_or_else(|| format!("Space-{}", idx + 1));
        let pset = env.pig_pset_of(eid)?;

        let new_id = ib.alloc_id();
        if let Some(pig) = pset {
            record_old_id(env, eid, new_id, ib);
            let payload: NodePayload = serde_json::from_str(&pig.payload_json)?;
            let anchors = ib.remap_anchors(&pig.anchors);
            let inputs = ib.remap_inputs(&pig.inputs);
            ib.push_node(PigNode {
                id: new_id,
                guid,
                name: pig.name,
                kind: pig.node_kind,
                inputs,
                anchors,
                payload,
                content_hash: ContentHash::ZERO,
            });
        } else {
            let rec = env.step.read_simple(eid)?;
            let mut inputs = Vec::new();
            let mut anchors = Vec::new();
            let parent_slot = env.spatial.parent_node[idx];
            if let Some(&parent_eid) = env.spatial.entity_ids.get(parent_slot as usize)
                && let Some(&(lvl_id, _)) = ib.storey_entity_to_level.get(&parent_eid)
            {
                inputs.push(lvl_id);
                anchors.push(DatumAnchor::LevelDatum {
                    level_id: lvl_id,
                    elevation_offset_m: 0.0,
                });
            }
            let payload = match read_product_extrusion(&env.step, &rec)? {
                Some(ext) => {
                    let (origin, size, _) = extrusion_to_box(env, eid, &ext)?;
                    NodePayload::BoxSolid { origin, size }
                }
                None => NodePayload::CustomJson(serde_json::json!({ "space_name": fallback_name })),
            };
            ib.push_node(PigNode {
                id: new_id,
                guid,
                name: fallback_name,
                kind: NodeKind::Space,
                inputs,
                anchors,
                payload,
                content_hash: ContentHash::ZERO,
            });
        }
        ib.report.spaces += 1;
    }
    Ok(())
}

fn import_products(env: &ParsedIfcEnv<'_>, ib: &mut ImportBuilder) -> Result<(), AecrIfcError> {
    let mut product_slots: Vec<(String, u64)> = Vec::new();
    for (slot, &tid) in env.step.index.type_ids().iter().enumerate() {
        let Some(tname) = env.step.index.type_name(tid) else {
            continue;
        };
        if !is_supported_product_type(tname) {
            if matches!(tname, "IFCDOOR" | "IFCWINDOW")
                && let Some(&eid) = env.step.index.ids().get(slot)
                && !env.filled_element_ids.contains(&eid)
            {
                ib.report.warnings.push(format!(
                    "skipped standalone {tname} #{eid} with no host IfcWall opening"
                ));
            }
            continue;
        }
        if let Some(&eid) = env.step.index.ids().get(slot) {
            product_slots.push((tname.to_owned(), eid));
        }
    }

    for (tname, eid) in product_slots {
        let rec = env.step.read_simple(eid)?;
        let guid = req_guid(&rec, 0)?;
        let pset = env.pig_pset_of(eid)?;

        if let Some(pig) = pset {
            import_via_pig_pset(env, &rec, &guid, &pig, ib)?;
        } else {
            import_third_party_product(env, &tname, &rec, &guid, ib)?;
        }
    }
    Ok(())
}

fn is_supported_product_type(tname: &str) -> bool {
    matches!(
        tname,
        "IFCBUILDINGELEMENTPROXY"
            | "IFCWALL"
            | "IFCWALLSTANDARDCASE"
            | "IFCSLAB"
            | "IFCSLABSTANDARDCASE"
            | "IFCSTAIR"
            | "IFCROOF"
            | "IFCBEAM"
            | "IFCBEAMSTANDARDCASE"
            | "IFCCOLUMN"
            | "IFCCOLUMNSTANDARDCASE"
            | "IFCALIGNMENT"
            | "IFCGEOGRAPHICELEMENT"
    )
}
