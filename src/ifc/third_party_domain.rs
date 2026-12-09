//! Third-party IFC4 / IFC4.3 ADD2 decoders for slabs, stairs, roofs, and structural members.

use aecr_arch::{RoofEdge, RoofProfile, RoofSpec, SlabSpec, SlabVoid, StairFlight, StairSpec};
use aecr_pig::physics::schema::{StructuralMaterialSpec, StructuralSectionSpec};
use aecr_pig::{
    ContentHash, DatumAnchor, ElementGuid, NodeId, NodeKind, NodePayload, PigNode, PigPhysicsSpec,
};
use ifcr::step::EntityRecord;

use super::error::AecrIfcError;
use super::geom_read::{DecodedProfile, read_product_extrusion, read_product_mesh};
use super::import::{ImportBuilder, ParsedIfcEnv};
use super::import_pig::ensure_structural_endpoints;
use super::pset::{find_pset, get_prop_bool, get_prop_int, get_prop_real};
use super::step_read::{mul_mat4, opt_enum, opt_string, transform_point3};
use super::third_party::extrusion_to_box;

pub(crate) fn import_third_party_slab(
    env: &ParsedIfcEnv<'_>,
    rec: &EntityRecord,
    guid: &ElementGuid,
    name: String,
    ib: &mut ImportBuilder,
) -> Result<(), AecrIfcError> {
    let Some(ext) = read_product_extrusion(&env.step, rec)? else {
        ib.report.warnings.push(format!(
            "skipped IfcSlab #{} with unsupported geometry representation",
            rec.id
        ));
        return Ok(());
    };
    let wmat = env.world_mat_of(rec.id);
    let full = mul_mat4(wmat, ext.solid_pos);
    let p_bot = env.apply_georef_m(transform_point3(full, [0.0, 0.0, 0.0]));
    let p_top = env.apply_georef_m(transform_point3(
        full,
        [
            ext.dir[0] * ext.depth_m,
            ext.dir[1] * ext.depth_m,
            ext.dir[2] * ext.depth_m,
        ],
    ));
    let top_elev_m = p_bot[2].max(p_top[2]);
    let thickness_m = (p_top[2] - p_bot[2]).abs().max(0.02);

    let boundary_2d = profile_to_world_polygon(env, full, &ext.profile);
    if boundary_2d.len() < 3 {
        return Err(AecrIfcError::InvalidModel(format!(
            "IfcSlab #{} boundary polygon has fewer than 3 points",
            rec.id
        )));
    }

    let mut voids = Vec::new();
    for (v_idx, &slot) in env
        .spatial
        .openings_by_id(env.step.index, rec.id)
        .iter()
        .enumerate()
    {
        let Some(&open_eid) = env.step.index.ids().get(slot as usize) else {
            continue;
        };
        let open_rec = env.step.read_simple(open_eid)?;
        if let Some(v_ext) = read_product_extrusion(&env.step, &open_rec)? {
            let v_full = mul_mat4(env.world_mat_of(open_eid), v_ext.solid_pos);
            let poly = profile_to_world_polygon(env, v_full, &v_ext.profile);
            if poly.len() >= 3 {
                let v_id = opt_string(&open_rec, 2)
                    .filter(|s| !s.trim().is_empty())
                    .map_or_else(|| format!("VOID-{}", v_idx + 1), str::to_owned);
                voids.push(SlabVoid {
                    id: v_id,
                    polygon_2d: poly,
                });
                ib.report.openings += 1;
            }
        }
    }

    let is_structural = env
        .props_by_id
        .get(&rec.id)
        .and_then(|p| find_pset(p, "Pset_SlabCommon"))
        .and_then(|ps| get_prop_bool(ps, "LoadBearing"))
        .unwrap_or(true);

    let (level_anchor, inputs) = match ib.match_storey(env, rec.id, top_elev_m) {
        Some((lvl_id, lvl_elev)) => (
            DatumAnchor::LevelDatum {
                level_id: lvl_id,
                elevation_offset_m: top_elev_m - lvl_elev,
            },
            vec![lvl_id],
        ),
        None => (
            DatumAnchor::GridLine {
                grid_id: NodeId(0),
                offset_m: 0.0,
            },
            Vec::new(),
        ),
    };

    let slab = SlabSpec {
        id: name,
        guid: guid.clone(),
        level_anchor,
        elevation_m: top_elev_m,
        thickness_m,
        boundary_2d,
        voids,
        is_structural,
        rate_code: "ISO-CONC-C25".to_owned(),
        formwork_rate_code: None,
        skylights: Vec::new(),
    };
    let slab_id = ib.alloc_id();
    ib.push_node(slab.to_pig_node(slab_id, inputs)?);
    ib.report.slabs += 1;
    Ok(())
}

pub(crate) fn import_third_party_stair(
    env: &ParsedIfcEnv<'_>,
    rec: &EntityRecord,
    guid: &ElementGuid,
    name: String,
    ib: &mut ImportBuilder,
) -> Result<(), AecrIfcError> {
    let (min_pt, max_pt) = product_world_aabb(env, rec)?;
    let pset = env
        .props_by_id
        .get(&rec.id)
        .and_then(|p| find_pset(p, "Pset_StairCommon"));
    let riser_count = pset
        .and_then(|ps| get_prop_int(ps, "NumberOfRiser"))
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n >= 1)
        .unwrap_or(10);
    let riser_h_mm = pset.and_then(|ps| get_prop_real(ps, "RiserHeight")).map_or(
        ((max_pt[2] - min_pt[2]).max(1.0) / f64::from(riser_count)) * 1000.0,
        |v| v * env.step.length_to_meters * 1000.0,
    );
    let going_mm = pset
        .and_then(|ps| get_prop_real(ps, "TreadLength"))
        .map_or(280.0, |v| v * env.step.length_to_meters * 1000.0);
    let accessible = pset
        .and_then(|ps| get_prop_bool(ps, "HandicapAccessible"))
        .unwrap_or(false);

    let stair = StairSpec {
        id: name.clone(),
        guid: guid.clone(),
        flights: vec![StairFlight {
            id: format!("{name}-FLT-1"),
            origin: min_pt,
            direction: [1.0, 0.0],
            riser_count,
            riser_height_mm: riser_h_mm.max(50.0),
            tread_going_mm: going_mm.max(150.0),
            clear_width_mm: ((max_pt[1] - min_pt[1]) * 1000.0).max(900.0),
            waist_thickness_mm: 175.0,
            nosing_mm: 0.0,
        }],
        landings: Vec::new(),
        is_accessible_route: accessible,
        has_closed_risers: true,
        has_handrails_both_sides: true,
    };
    let (anchors, inputs) = storey_anchor_for_z(env, rec.id, min_pt[2], ib);
    let new_id = ib.alloc_id();
    ib.push_node(PigNode {
        id: new_id,
        guid: guid.clone(),
        name,
        kind: NodeKind::SolidFeature,
        inputs,
        anchors,
        payload: NodePayload::CustomJson(serde_json::to_value(&stair)?),
        content_hash: ContentHash::ZERO,
    });
    ib.report.stairs += 1;
    Ok(())
}

pub(crate) fn import_third_party_roof(
    env: &ParsedIfcEnv<'_>,
    rec: &EntityRecord,
    guid: &ElementGuid,
    name: String,
    ib: &mut ImportBuilder,
) -> Result<(), AecrIfcError> {
    let (min_pt, max_pt) = product_world_aabb(env, rec)?;
    let profile = match opt_enum(rec, 8) {
        Some("SHED_ROOF") => RoofProfile::MonoPitch {
            pitch_deg: 15.0,
            high_edge: RoofEdge::MaxX,
        },
        Some("GABLE_ROOF") => RoofProfile::Gable {
            pitch_deg: 20.0,
            ridge_along_x: true,
        },
        _ => RoofProfile::Flat { slope_rad: 0.0 },
    };
    let roof = RoofSpec {
        id: name.clone(),
        guid: guid.clone(),
        eave_elevation_m: min_pt[2],
        min_xy: [min_pt[0], min_pt[1]],
        max_xy: [
            max_pt[0].max(min_pt[0] + 0.5),
            max_pt[1].max(min_pt[1] + 0.5),
        ],
        overhang_m: 0.0,
        thickness_m: (max_pt[2] - min_pt[2]).clamp(0.15, 0.5),
        profile,
        rate_code: "ISO-ROOF-DEFAULT".to_owned(),
        skylights: Vec::new(),
    };
    let (anchors, inputs) = storey_anchor_for_z(env, rec.id, min_pt[2], ib);
    let new_id = ib.alloc_id();
    ib.push_node(PigNode {
        id: new_id,
        guid: guid.clone(),
        name,
        kind: NodeKind::SolidFeature,
        inputs,
        anchors,
        payload: NodePayload::CustomJson(serde_json::to_value(&roof)?),
        content_hash: ContentHash::ZERO,
    });
    ib.report.roofs += 1;
    Ok(())
}

pub(crate) fn import_third_party_member(
    env: &ParsedIfcEnv<'_>,
    rec: &EntityRecord,
    guid: &ElementGuid,
    name: String,
    is_column: bool,
    ib: &mut ImportBuilder,
) -> Result<(), AecrIfcError> {
    let Some(ext) = read_product_extrusion(&env.step, rec)? else {
        ib.report.warnings.push(format!(
            "skipped {} #{} with no extruded body",
            rec.type_name, rec.id
        ));
        return Ok(());
    };
    let full = mul_mat4(env.world_mat_of(rec.id), ext.solid_pos);
    let (cx, cy) = match &ext.profile {
        DecodedProfile::Rectangle { center_2d, .. } | DecodedProfile::Circle { center_2d, .. } => {
            (center_2d[0], center_2d[1])
        }
        _ => (0.0, 0.0),
    };
    let p0 = env.apply_georef_m(transform_point3(full, [cx, cy, 0.0]));
    let p1 = env.apply_georef_m(transform_point3(
        full,
        [
            cx + ext.dir[0] * ext.depth_m,
            cy + ext.dir[1] * ext.depth_m,
            ext.dir[2] * ext.depth_m,
        ],
    ));
    let (n0_id, n1_id) = ensure_structural_endpoints(None, p0, p1, ib)?;
    let (section, material) = match &ext.profile {
        DecodedProfile::Circle { radius_m, .. } => (
            StructuralSectionSpec::Circular {
                diameter_m: 2.0 * *radius_m,
            },
            StructuralMaterialSpec::ConcreteC30,
        ),
        DecodedProfile::ISection {
            width_m,
            depth_m,
            web_thick_m,
            flange_thick_m,
        } => (
            StructuralSectionSpec::ISection {
                depth_m: *depth_m,
                flange_width_m: *width_m,
                flange_thick_m: *flange_thick_m,
                web_thick_m: *web_thick_m,
            },
            StructuralMaterialSpec::SteelS355,
        ),
        DecodedProfile::Rectangle {
            x_dim_m, y_dim_m, ..
        } => (
            StructuralSectionSpec::Rectangular {
                width_m: *x_dim_m,
                depth_m: *y_dim_m,
            },
            StructuralMaterialSpec::ConcreteC30,
        ),
        DecodedProfile::ArbitraryClosed { .. } => (
            StructuralSectionSpec::Rectangular {
                width_m: 0.3,
                depth_m: 0.3,
            },
            StructuralMaterialSpec::ConcreteC30,
        ),
    };
    let spec = if is_column {
        PigPhysicsSpec::StructuralColumn {
            start_node: n0_id,
            end_node: n1_id,
            material,
            section,
            member_design: None,
            ref_vector: None,
            timoshenko: false,
            story_drift_limit_ratio: None,
        }
    } else {
        PigPhysicsSpec::StructuralBeam {
            start_node: n0_id,
            end_node: n1_id,
            material,
            section,
            member_design: None,
            ref_vector: None,
            timoshenko: false,
        }
    };
    let (anchors, mut inputs) = storey_anchor_for_z(env, rec.id, p0[2].min(p1[2]), ib);
    inputs.push(n0_id);
    inputs.push(n1_id);
    let new_id = ib.alloc_id();
    ib.push_node(PigNode {
        id: new_id,
        guid: guid.clone(),
        name,
        kind: NodeKind::SolidFeature,
        inputs,
        anchors,
        payload: spec.to_payload()?,
        content_hash: ContentHash::ZERO,
    });
    if is_column {
        ib.report.columns += 1;
    } else {
        ib.report.beams += 1;
    }
    Ok(())
}

fn product_world_aabb(
    env: &ParsedIfcEnv<'_>,
    rec: &EntityRecord,
) -> Result<([f64; 3], [f64; 3]), AecrIfcError> {
    let wmat = env.world_mat_of(rec.id);
    if let Some(mesh) = read_product_mesh(&env.step, rec)?
        && !mesh.vertices.is_empty()
    {
        let mut min_p = [f64::INFINITY; 3];
        let mut max_p = [f64::NEG_INFINITY; 3];
        for v in mesh.vertices {
            let p = env.apply_georef_m(transform_point3(wmat, v));
            for i in 0..3 {
                min_p[i] = min_p[i].min(p[i]);
                max_p[i] = max_p[i].max(p[i]);
            }
        }
        return Ok((min_p, max_p));
    }
    if let Some(ext) = read_product_extrusion(&env.step, rec)? {
        let (o, s, _) = extrusion_to_box(env, rec.id, &ext)?;
        return Ok((o, [o[0] + s[0], o[1] + s[1], o[2] + s[2]]));
    }
    Err(AecrIfcError::InvalidModel(format!(
        "{} #{} has neither TriangulatedFaceSet nor ExtrudedAreaSolid",
        rec.type_name, rec.id
    )))
}

fn profile_to_world_polygon(
    env: &ParsedIfcEnv<'_>,
    mat: [f64; 16],
    profile: &DecodedProfile,
) -> Vec<[f64; 2]> {
    let local_pts: Vec<[f64; 2]> = match profile {
        DecodedProfile::ArbitraryClosed { polygon_2d } => polygon_2d.clone(),
        DecodedProfile::Rectangle {
            center_2d,
            ux,
            x_dim_m,
            y_dim_m,
        } => {
            let hx = 0.5 * *x_dim_m;
            let hy = 0.5 * *y_dim_m;
            let uy = [-ux[1], ux[0]];
            [[-hx, -hy], [hx, -hy], [hx, hy], [-hx, hy]]
                .into_iter()
                .map(|[lx, ly]| {
                    [
                        center_2d[0] + ux[0] * lx + uy[0] * ly,
                        center_2d[1] + ux[1] * lx + uy[1] * ly,
                    ]
                })
                .collect()
        }
        _ => Vec::new(),
    };
    local_pts
        .into_iter()
        .map(|[x, y]| {
            let w = env.apply_georef_m(transform_point3(mat, [x, y, 0.0]));
            [w[0], w[1]]
        })
        .collect()
}

fn storey_anchor_for_z(
    env: &ParsedIfcEnv<'_>,
    entity_id: u64,
    z_m: f64,
    ib: &ImportBuilder,
) -> (Vec<DatumAnchor>, Vec<NodeId>) {
    match ib.match_storey(env, entity_id, z_m) {
        Some((lvl_id, lvl_elev)) => (
            vec![DatumAnchor::LevelDatum {
                level_id: lvl_id,
                elevation_offset_m: z_m - lvl_elev,
            }],
            vec![lvl_id],
        ),
        None => (Vec::new(), Vec::new()),
    }
}

pub(crate) fn polygon_bbox_center(pts: &[[f64; 2]]) -> (f64, f64, f64, f64) {
    if pts.is_empty() {
        return (0.0, 0.0, 0.2, 0.2);
    }
    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    for &[x, y] in pts {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    (
        0.5 * (min_x + max_x),
        0.5 * (min_y + max_y),
        (max_x - min_x).max(0.05),
        (max_y - min_y).max(0.05),
    )
}
