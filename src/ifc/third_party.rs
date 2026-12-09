//! Third-party IFC4 / IFC4.3 ADD2 product decoders (fallback without `Pset_AecrPig`).

use aecr_arch::{
    DoorSwing, LayerFunction, OpeningKind, OpeningSpec, WallAssembly, WallLayer, WallSpec,
};
use aecr_cost::WorkSection;
use aecr_pig::{ContentHash, DatumAnchor, ElementGuid, NodeId, NodeKind, NodePayload, PigNode};
use ifcr::step::EntityRecord;

use super::error::AecrIfcError;
use super::geom_read::{
    DecodedExtrusion, DecodedProfile, read_product_axis_2d, read_product_extrusion,
};
use super::import::{ImportBuilder, ParsedIfcEnv};
use super::step_read::{
    mul_mat4, normalize3, opt_enum, opt_real, opt_string, req_guid, transform_point3,
    transform_vec3,
};
use super::third_party_civil::{import_third_party_alignment, import_third_party_terrain};
use super::third_party_domain::{
    import_third_party_member, import_third_party_roof, import_third_party_slab,
    import_third_party_stair, polygon_bbox_center,
};

pub(crate) fn import_third_party_product(
    env: &ParsedIfcEnv<'_>,
    tname: &str,
    rec: &EntityRecord,
    guid: &ElementGuid,
    ib: &mut ImportBuilder,
) -> Result<(), AecrIfcError> {
    let name = opt_string(rec, 2)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(tname)
        .to_owned();
    match tname {
        "IFCBUILDINGELEMENTPROXY" => import_third_party_proxy(env, rec, guid, name, ib),
        "IFCWALL" | "IFCWALLSTANDARDCASE" => import_third_party_wall(env, rec, guid, name, ib),
        "IFCSLAB" | "IFCSLABSTANDARDCASE" => import_third_party_slab(env, rec, guid, name, ib),
        "IFCSTAIR" => import_third_party_stair(env, rec, guid, name, ib),
        "IFCROOF" => import_third_party_roof(env, rec, guid, name, ib),
        "IFCBEAM" | "IFCBEAMSTANDARDCASE" => {
            import_third_party_member(env, rec, guid, name, false, ib)
        }
        "IFCCOLUMN" | "IFCCOLUMNSTANDARDCASE" => {
            import_third_party_member(env, rec, guid, name, true, ib)
        }
        "IFCALIGNMENT" => import_third_party_alignment(env, rec, guid, name, ib),
        "IFCGEOGRAPHICELEMENT" => import_third_party_terrain(env, rec, guid, name, ib),
        _ => Ok(()),
    }
}

pub(crate) type ExtrusionBox = ([f64; 3], [f64; 3], Option<[[f64; 4]; 4]>);

pub(crate) fn extrusion_to_box(
    env: &ParsedIfcEnv<'_>,
    entity_id: u64,
    ext: &DecodedExtrusion,
) -> Result<ExtrusionBox, AecrIfcError> {
    let wmat = env.world_mat_of(entity_id);
    let full = mul_mat4(wmat, ext.solid_pos);
    let (cx, cy, dx, dy) = match &ext.profile {
        DecodedProfile::Rectangle {
            center_2d,
            x_dim_m,
            y_dim_m,
            ..
        } => (center_2d[0], center_2d[1], *x_dim_m, *y_dim_m),
        DecodedProfile::Circle {
            center_2d,
            radius_m,
        } => (center_2d[0], center_2d[1], 2.0 * *radius_m, 2.0 * *radius_m),
        DecodedProfile::ISection {
            width_m, depth_m, ..
        } => (0.0, 0.0, *width_m, *depth_m),
        DecodedProfile::ArbitraryClosed { polygon_2d } => polygon_bbox_center(polygon_2d),
    };
    let near_identity = (full[0] - 1.0).abs() < 1e-6
        && full[1].abs() < 1e-6
        && full[2].abs() < 1e-6
        && full[4].abs() < 1e-6
        && (full[5] - 1.0).abs() < 1e-6
        && full[6].abs() < 1e-6
        && full[8].abs() < 1e-6
        && full[9].abs() < 1e-6
        && (full[10] - 1.0).abs() < 1e-6
        && ext.dir[0].abs() < 1e-6
        && ext.dir[1].abs() < 1e-6;

    if near_identity {
        let bot = env.apply_georef_m(transform_point3(full, [cx, cy, 0.0]));
        let top_z = bot[2] + ext.dir[2] * ext.depth_m;
        let z0 = bot[2].min(top_z);
        return Ok((
            [bot[0] - 0.5 * dx, bot[1] - 0.5 * dy, z0],
            [dx, dy, ext.depth_m],
            None,
        ));
    }

    let z_shift = if ext.dir[2] < 0.0 { -ext.depth_m } else { 0.0 };
    let origin_world = env.apply_georef_m(transform_point3(full, [cx, cy, z_shift]));
    let rot = [
        [full[0], full[1], full[2], 0.0],
        [full[4], full[5], full[6], 0.0],
        [full[8], full[9], full[10], 0.0],
        [origin_world[0], origin_world[1], origin_world[2], 1.0],
    ];
    Ok((
        [-0.5 * dx, -0.5 * dy, 0.0],
        [dx, dy, ext.depth_m],
        Some(rot),
    ))
}

fn import_third_party_proxy(
    env: &ParsedIfcEnv<'_>,
    rec: &EntityRecord,
    guid: &ElementGuid,
    name: String,
    ib: &mut ImportBuilder,
) -> Result<(), AecrIfcError> {
    let Some(ext) = read_product_extrusion(&env.step, rec)? else {
        ib.report.warnings.push(format!(
            "IfcBuildingElementProxy #{} has no supported extrusion body",
            rec.id
        ));
        return Ok(());
    };
    let wmat = env.world_mat_of(rec.id);
    let full = mul_mat4(wmat, ext.solid_pos);
    let base_pt = env.apply_georef_m(transform_point3(full, [0.0, 0.0, 0.0]));

    let mut inputs = Vec::new();
    let mut anchors = Vec::new();
    if let Some((lvl_id, lvl_elev)) = ib.match_storey(env, rec.id, base_pt[2]) {
        inputs.push(lvl_id);
        anchors.push(DatumAnchor::LevelDatum {
            level_id: lvl_id,
            elevation_offset_m: base_pt[2] - lvl_elev,
        });
    }

    let payload = match &ext.profile {
        DecodedProfile::Circle {
            center_2d,
            radius_m,
        } => {
            let orig =
                env.apply_georef_m(transform_point3(full, [center_2d[0], center_2d[1], 0.0]));
            let axis = normalize3(transform_vec3(full, ext.dir)).unwrap_or([0.0, 0.0, 1.0]);
            NodePayload::CylinderSolid {
                origin: orig,
                axis,
                radius: *radius_m,
                height: ext.depth_m,
            }
        }
        _ => {
            let (origin, size, rot_matrix) = extrusion_to_box(env, rec.id, &ext)?;
            if let Some(matrix) = rot_matrix {
                let pl_id = ib.alloc_id();
                ib.push_node(PigNode {
                    id: pl_id,
                    guid: ElementGuid::from_seed(format!("proxy-pl:{}", guid.as_str()).as_bytes()),
                    name: format!("{name}_Placement"),
                    kind: NodeKind::Datum,
                    inputs: Vec::new(),
                    anchors: Vec::new(),
                    payload: NodePayload::Placement {
                        parent: None,
                        matrix,
                    },
                    content_hash: ContentHash::ZERO,
                });
                inputs.push(pl_id);
            }
            NodePayload::BoxSolid { origin, size }
        }
    };

    let new_id = ib.alloc_id();
    ib.push_node(PigNode {
        id: new_id,
        guid: guid.clone(),
        name,
        kind: NodeKind::SolidFeature,
        inputs,
        anchors,
        payload,
        content_hash: ContentHash::ZERO,
    });
    ib.report.generic_solids += 1;
    Ok(())
}

fn import_third_party_wall(
    env: &ParsedIfcEnv<'_>,
    rec: &EntityRecord,
    guid: &ElementGuid,
    name: String,
    ib: &mut ImportBuilder,
) -> Result<(), AecrIfcError> {
    let wmat = env.world_mat_of(rec.id);
    let ext = read_product_extrusion(&env.step, rec)?;
    let axis_2d = read_product_axis_2d(&env.step, rec)?;

    let (start, end, base_z_m, height_m, thick_m) = match (ext.as_ref(), axis_2d) {
        (
            Some(
                e @ DecodedExtrusion {
                    profile:
                        DecodedProfile::Rectangle {
                            center_2d,
                            ux,
                            x_dim_m,
                            y_dim_m,
                        },
                    ..
                },
            ),
            axis_opt,
        ) => {
            let full = mul_mat4(wmat, e.solid_pos);
            let p_bot =
                env.apply_georef_m(transform_point3(full, [center_2d[0], center_2d[1], 0.0]));
            let p_top = env.apply_georef_m(transform_point3(
                full,
                [
                    center_2d[0] + e.dir[0] * e.depth_m,
                    center_2d[1] + e.dir[1] * e.depth_m,
                    e.dir[2] * e.depth_m,
                ],
            ));
            let base_z = p_bot[2].min(p_top[2]);
            let h = (p_top[2] - p_bot[2]).abs().max(0.05);
            let (s2, e2, thick) = if let Some([a0, a1]) = axis_opt {
                let s = env.apply_georef_m(transform_point3(wmat, [a0[0], a0[1], 0.0]));
                let ep = env.apply_georef_m(transform_point3(wmat, [a1[0], a1[1], 0.0]));
                let len = (ep[0] - s[0]).hypot(ep[1] - s[1]);
                let thick = if (len - *y_dim_m).abs() < (len - *x_dim_m).abs() {
                    *x_dim_m
                } else {
                    *y_dim_m
                };
                ([s[0], s[1]], [ep[0], ep[1]], thick)
            } else if *x_dim_m >= *y_dim_m {
                let half = 0.5 * *x_dim_m;
                let s = env.apply_georef_m(transform_point3(
                    full,
                    [
                        center_2d[0] - half * ux[0],
                        center_2d[1] - half * ux[1],
                        0.0,
                    ],
                ));
                let ep = env.apply_georef_m(transform_point3(
                    full,
                    [
                        center_2d[0] + half * ux[0],
                        center_2d[1] + half * ux[1],
                        0.0,
                    ],
                ));
                ([s[0], s[1]], [ep[0], ep[1]], *y_dim_m)
            } else {
                let half = 0.5 * *y_dim_m;
                let uy = [-ux[1], ux[0]];
                let s = env.apply_georef_m(transform_point3(
                    full,
                    [
                        center_2d[0] - half * uy[0],
                        center_2d[1] - half * uy[1],
                        0.0,
                    ],
                ));
                let ep = env.apply_georef_m(transform_point3(
                    full,
                    [
                        center_2d[0] + half * uy[0],
                        center_2d[1] + half * uy[1],
                        0.0,
                    ],
                ));
                ([s[0], s[1]], [ep[0], ep[1]], *x_dim_m)
            };
            (s2, e2, base_z, h, thick)
        }
        (Some(e), Some([a0, a1])) => {
            let full = mul_mat4(wmat, e.solid_pos);
            let s = env.apply_georef_m(transform_point3(wmat, [a0[0], a0[1], 0.0]));
            let ep = env.apply_georef_m(transform_point3(wmat, [a1[0], a1[1], 0.0]));
            let z0 = env.apply_georef_m(transform_point3(full, [0.0, 0.0, 0.0]))[2];
            ([s[0], s[1]], [ep[0], ep[1]], z0, e.depth_m, 0.15)
        }
        _ => {
            ib.report.warnings.push(format!(
                "skipped IfcWall #{} with unsupported geometry representation",
                rec.id
            ));
            return Ok(());
        }
    };

    let (base_anchor, inputs) = match ib.match_storey(env, rec.id, base_z_m) {
        Some((lvl_id, lvl_elev)) => (
            DatumAnchor::LevelDatum {
                level_id: lvl_id,
                elevation_offset_m: base_z_m - lvl_elev,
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

    let openings = collect_third_party_wall_openings(
        env,
        WallOpeningCtx {
            wall_entity_id: rec.id,
            wall_id_str: &name,
            wall_start: start,
            wall_end: end,
            wall_base_z: base_z_m,
            wall_height_m: height_m,
            wall_thick_m: thick_m,
        },
        ib,
    )?;

    let wall = WallSpec {
        id: name,
        guid: guid.clone(),
        start,
        end,
        base_anchor,
        top_anchor: None,
        start_grid: None,
        end_grid: None,
        base_elevation_m: base_z_m,
        height_m,
        assembly: WallAssembly {
            name: opt_string(rec, 4).unwrap_or("Imported Wall").to_owned(),
            layers: vec![WallLayer::new(
                "Core",
                LayerFunction::Core,
                thick_m,
                "Concrete",
            )],
        },
        openings,
        work_section: WorkSection::BrickworkAndBlockwork,
        rate_code: "ISO-BRK-DEFAULT".to_owned(),
        phase: None,
    };
    let wall_id = ib.alloc_id();
    ib.push_node(wall.to_pig_node(wall_id, inputs)?);
    ib.report.walls += 1;
    Ok(())
}

struct WallOpeningCtx<'a> {
    wall_entity_id: u64,
    wall_id_str: &'a str,
    wall_start: [f64; 2],
    wall_end: [f64; 2],
    wall_base_z: f64,
    wall_height_m: f64,
    wall_thick_m: f64,
}

fn collect_third_party_wall_openings(
    env: &ParsedIfcEnv<'_>,
    ctx: WallOpeningCtx<'_>,
    ib: &mut ImportBuilder,
) -> Result<Vec<OpeningSpec>, AecrIfcError> {
    let dx = ctx.wall_end[0] - ctx.wall_start[0];
    let dy = ctx.wall_end[1] - ctx.wall_start[1];
    let wall_len = dx.hypot(dy);
    if wall_len <= 1e-6 {
        return Ok(Vec::new());
    }
    let ux = dx / wall_len;
    let uy = dy / wall_len;

    let mut out = Vec::new();
    let opening_slots = env
        .spatial
        .openings_by_id(env.step.index, ctx.wall_entity_id);
    for (idx, &slot) in opening_slots.iter().enumerate() {
        let Some(&open_eid) = env.step.index.ids().get(slot as usize) else {
            continue;
        };
        let open_rec = env.step.read_simple(open_eid)?;
        let open_guid = req_guid(&open_rec, 0)?;

        let fill_opt = match env.opening_to_fill.get(&open_eid) {
            Some(&fid) => Some(env.step.read_simple(fid)?),
            None => None,
        };
        let (final_guid, kind, open_name, fill_w_opt, fill_h_opt) =
            if let Some(ref f_rec) = fill_opt {
                let f_guid = req_guid(f_rec, 0)?;
                let raw_name = opt_string(f_rec, 2)
                    .filter(|s| !s.trim().is_empty())
                    .map_or_else(|| format!("OPENING-{}", idx + 1), str::to_owned);
                let fh = opt_real(f_rec, 8)?.map(|v| v * env.step.length_to_meters);
                let fw = opt_real(f_rec, 9)?.map(|v| v * env.step.length_to_meters);
                let o_kind = if f_rec.type_name == "IFCDOOR" {
                    let swing = parse_door_swing(opt_enum(f_rec, 11));
                    ib.report.doors += 1;
                    OpeningKind::Door {
                        swing,
                        is_main_entrance: false,
                        leaf_clear_width_mm: fw.unwrap_or(0.9) * 1000.0,
                    }
                } else {
                    ib.report.windows += 1;
                    OpeningKind::Window {
                        glazing_ratio: 0.85,
                        openable_vent_ratio: 0.5,
                    }
                };
                (f_guid, o_kind, raw_name, fw, fh)
            } else {
                let o_name = opt_string(&open_rec, 2)
                    .filter(|s| !s.trim().is_empty())
                    .map_or_else(|| format!("OP-{}", idx + 1), str::to_owned);
                (
                    open_guid,
                    OpeningKind::Window {
                        glazing_ratio: 0.85,
                        openable_vent_ratio: 0.5,
                    },
                    o_name,
                    None,
                    None,
                )
            };

        let (center_world, width_m, base_z, height_m) = if let Some(ext) =
            read_product_extrusion(&env.step, &open_rec)?
        {
            let full = mul_mat4(env.world_mat_of(open_eid), ext.solid_pos);
            let (cx, cy, w) = match &ext.profile {
                DecodedProfile::Rectangle {
                    center_2d,
                    ux: p_ux,
                    x_dim_m,
                    y_dim_m,
                } => {
                    let wx = transform_vec3(full, [p_ux[0], p_ux[1], 0.0]);
                    let dot_x = (wx[0] * ux + wx[1] * uy).abs();
                    let width_along = if dot_x >= 0.7 { *x_dim_m } else { *y_dim_m };
                    (center_2d[0], center_2d[1], width_along.min(wall_len))
                }
                _ => (0.0, 0.0, fill_w_opt.unwrap_or(0.9)),
            };
            let c_w = env.apply_georef_m(transform_point3(full, [cx, cy, 0.0]));
            let top_w = env.apply_georef_m(transform_point3(
                full,
                [
                    cx + ext.dir[0] * ext.depth_m,
                    cy + ext.dir[1] * ext.depth_m,
                    ext.dir[2] * ext.depth_m,
                ],
            ));
            (c_w, w, c_w[2].min(top_w[2]), (top_w[2] - c_w[2]).abs())
        } else {
            let w_pos = env.apply_georef_m(transform_point3(env.world_mat_of(open_eid), [0.0; 3]));
            (
                w_pos,
                fill_w_opt.unwrap_or(0.9),
                w_pos[2],
                fill_h_opt.unwrap_or(2.1),
            )
        };

        let s_center =
            (center_world[0] - ctx.wall_start[0]) * ux + (center_world[1] - ctx.wall_start[1]) * uy;
        let mut clamped_w = width_m.clamp(0.05, wall_len);
        let offset_along_m =
            (s_center - 0.5 * clamped_w).clamp(0.0, (wall_len - clamped_w).max(0.0));
        if offset_along_m + clamped_w > wall_len {
            clamped_w = (wall_len - offset_along_m).max(1e-3);
        }
        let sill_m = (base_z - ctx.wall_base_z).clamp(0.0, (ctx.wall_height_m - 0.05).max(0.0));
        let head_m = (sill_m + height_m).clamp(sill_m + 0.05, ctx.wall_height_m);
        let unique_id = if out.iter().any(|prev: &OpeningSpec| prev.id == open_name) {
            format!("{open_name}-{}", idx + 1)
        } else {
            open_name
        };

        out.push(OpeningSpec {
            id: unique_id,
            guid: final_guid,
            host_wall_id: ctx.wall_id_str.to_owned(),
            kind,
            offset_along_m,
            width_m: clamped_w,
            sill_m,
            head_m,
            frame_depth_m: ctx.wall_thick_m.clamp(0.05, 0.15),
            rate_code: "ISO-OPENING-DEFAULT".to_owned(),
            phase: None,
        });
        ib.report.openings += 1;
    }
    Ok(out)
}

fn parse_door_swing(lit: Option<&str>) -> DoorSwing {
    match lit {
        Some("SINGLE_SWING_RIGHT") => DoorSwing::RightIn,
        Some(s) if s.contains("DOUBLE") => DoorSwing::Double,
        Some(s) if s.contains("SLIDING") => DoorSwing::Sliding,
        _ => DoorSwing::LeftIn,
    }
}
