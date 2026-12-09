use std::collections::HashSet;
use std::f64::consts::FRAC_PI_4;
use std::time::Instant;

use aecr_pig::NodeId;
use cadr::hlr::Aabb3;

use super::{
    LocalTriangle, MeshProto, MeshProtoId, SceneBvh, SceneTriangle, TlasInstance, TwoLevelBvh,
    aabb_distance_sq, closest_point_on_triangle,
};
use crate::camera::{OrbitCamera, ProjectionMode, Ray3};
use crate::error::ViewError;
use crate::math::transform_point3_f64;
use crate::scene::VisibilityMode;
use crate::section::{FACE_MAX_Z, SectionBox};

fn push_box_tris(tris: &mut Vec<SceneTriangle>, min: [f64; 3], max: [f64; 3], node_id: NodeId) {
    let p = [
        [min[0], min[1], min[2]],
        [max[0], min[1], min[2]],
        [max[0], max[1], min[2]],
        [min[0], max[1], min[2]],
        [min[0], min[1], max[2]],
        [max[0], min[1], max[2]],
        [max[0], max[1], max[2]],
        [min[0], max[1], max[2]],
    ];
    let faces = [
        [0, 2, 1],
        [0, 3, 2], // bottom -Z
        [4, 5, 6],
        [4, 6, 7], // top +Z
        [0, 1, 5],
        [0, 5, 4], // -Y
        [2, 3, 7],
        [2, 7, 6], // +Y
        [1, 2, 6],
        [1, 6, 5], // +X
        [3, 0, 4],
        [3, 4, 7], // -X
    ];
    for [a, b, c] in faces {
        let idx = u32::try_from(tris.len()).unwrap_or(0);
        tris.push(SceneTriangle::new(p[a], p[b], p[c], node_id, idx));
    }
}

#[test]
fn bvh_picks_stacked_boxes_and_section_box_exposes_interior() -> Result<(), ViewError> {
    let mut tris = Vec::new();
    // Outer enclosing box [0, 10]^3 (top face at z = 10).
    push_box_tris(&mut tris, [0.0, 0.0, 0.0], [10.0, 10.0, 10.0], NodeId(100));
    // Interior box [3, 7] x [3, 7] x [2, 5] (top face at z = 5).
    push_box_tris(&mut tris, [3.0, 3.0, 2.0], [7.0, 7.0, 5.0], NodeId(200));

    let bvh = SceneBvh::build(tris);
    assert_eq!(bvh.triangle_count(), 24);

    let ray = Ray3::new([5.0, 5.0, 20.0], [0.0, 0.0, -1.0])?;

    // Without section clipping, the outer shell top face at z = 10 occludes NodeId(200).
    let unclipped = bvh
        .pick(&ray, None)
        .ok_or_else(|| ViewError::InvalidScene("expected outer box hit".to_owned()))?;
    assert_eq!(unclipped.node_id, NodeId(100));
    assert!((unclipped.hit_point[2] - 10.0).abs() < 1e-9);
    assert!((unclipped.distance - 10.0).abs() < 1e-9);

    // Clipping +Z at z = 6.5 removes the outer shell top face and exposes interior NodeId(200).
    let mut sbox = SectionBox::from_aabb(Aabb3 {
        min: [-1.0, -1.0, -1.0],
        max: [11.0, 11.0, 11.0],
    })?;
    sbox.set_face_offset(FACE_MAX_Z, 6.5)?;

    let clipped = bvh
        .pick(&ray, Some(&sbox))
        .ok_or_else(|| ViewError::InvalidScene("expected interior box hit".to_owned()))?;
    assert_eq!(clipped.node_id, NodeId(200));
    assert!((clipped.hit_point[2] - 5.0).abs() < 1e-9);
    assert!((clipped.distance - 15.0).abs() < 1e-9);

    // Screen-space center ray from top-down plan camera hits the same interior box when clipped.
    let plan_cam = OrbitCamera::plan_2d([5.0, 5.0, 0.0], 20.0, 8.0)?;
    let screen_hit = plan_cam_pick(&bvh, &plan_cam, &sbox)?;
    assert_eq!(screen_hit.node_id, NodeId(200));

    // Perspective corner miss returns None.
    let persp = OrbitCamera::new(
        [5.0, 5.0, 5.0],
        0.0,
        0.3,
        30.0,
        ProjectionMode::Perspective {
            fov_y_rad: FRAC_PI_4,
        },
    )?;
    assert!(
        bvh.pick_from_screen(&persp, 0.0, 0.0, 800.0, 600.0, Some(&sbox))?
            .is_none()
    );
    Ok(())
}

fn plan_cam_pick(
    bvh: &SceneBvh,
    cam: &OrbitCamera,
    sbox: &SectionBox,
) -> Result<super::PickHit, ViewError> {
    bvh.pick_from_screen(cam, 400.0, 300.0, 800.0, 600.0, Some(sbox))?
        .ok_or_else(|| ViewError::InvalidScene("expected screen center hit".to_owned()))
}

fn box_local_tris(min: [f64; 3], max: [f64; 3]) -> Vec<LocalTriangle> {
    let p = [
        [min[0], min[1], min[2]],
        [max[0], min[1], min[2]],
        [max[0], max[1], min[2]],
        [min[0], max[1], min[2]],
        [min[0], min[1], max[2]],
        [max[0], min[1], max[2]],
        [max[0], max[1], max[2]],
        [min[0], max[1], max[2]],
    ];
    let faces = [
        [0, 2, 1],
        [0, 3, 2],
        [4, 5, 6],
        [4, 6, 7],
        [0, 1, 5],
        [0, 5, 4],
        [2, 3, 7],
        [2, 7, 6],
        [1, 2, 6],
        [1, 6, 5],
        [3, 0, 4],
        [3, 4, 7],
    ];
    faces
        .into_iter()
        .enumerate()
        .map(|(i, [a, b, c])| LocalTriangle::new(p[a], p[b], p[c], i as u32))
        .collect()
}

#[test]
fn scene_bvh_pick_filtered_respects_allow_and_deny_lists() -> Result<(), ViewError> {
    let mut tris = Vec::new();
    push_box_tris(&mut tris, [0.0, 0.0, 0.0], [10.0, 10.0, 10.0], NodeId(100));
    push_box_tris(&mut tris, [3.0, 3.0, 2.0], [7.0, 7.0, 5.0], NodeId(200));
    let bvh = SceneBvh::build(tris);
    let ray = Ray3::new([5.0, 5.0, 20.0], [0.0, 0.0, -1.0])?;

    let deny = VisibilityMode::DenyList(HashSet::from([NodeId(100)]));
    let denied_hit = bvh.pick_filtered(&ray, None, Some(&deny)).ok_or_else(|| {
        ViewError::InvalidScene("expected inner hit when outer denied".to_owned())
    })?;
    assert_eq!(denied_hit.node_id, NodeId(200));
    assert!((denied_hit.distance - 15.0).abs() < 1e-9);

    let allow = VisibilityMode::AllowList(HashSet::from([NodeId(200)]));
    let allowed_hit = bvh
        .pick_filtered(&ray, None, Some(&allow))
        .ok_or_else(|| ViewError::InvalidScene("expected isolated inner hit".to_owned()))?;
    assert_eq!(allowed_hit.node_id, NodeId(200));
    assert!((allowed_hit.distance - 15.0).abs() < 1e-9);

    let empty_allow = VisibilityMode::AllowList(HashSet::new());
    assert!(bvh.pick_filtered(&ray, None, Some(&empty_allow)).is_none());
    Ok(())
}

#[test]
fn two_level_bvh_100k_bolts_pick_under_2ms_and_isolate_under_1ms() -> Result<(), ViewError> {
    let bolt_proto = MeshProto::new(
        MeshProtoId(1),
        box_local_tris([0.0, 0.0, 0.0], [0.1, 0.1, 0.2]),
    );
    let local_aabb = bolt_proto.local_aabb();

    let nx = 100usize;
    let ny = 100usize;
    let nz = 10usize;
    let mut instances = Vec::with_capacity(nx * ny * nz);
    for iz in 0..nz {
        for iy in 0..ny {
            for ix in 0..nx {
                let idx = (iz * ny + iy) * nx + ix;
                let node_id = NodeId((idx + 1) as u64);
                instances.push(TlasInstance::from_translation(
                    node_id,
                    0,
                    [ix as f64, iy as f64, iz as f64 * 0.5],
                    local_aabb,
                )?);
            }
        }
    }
    assert_eq!(instances.len(), 100_000);

    let bvh = TwoLevelBvh::build(&[bolt_proto], instances);
    assert_eq!(bvh.blas_pool.len(), 1);
    assert_eq!(bvh.instance_count(), 100_000);

    // Column (ix=42, iy=73) has 10 stacked bolts; iz=9 top face is at z = 4.7.
    let top_idx = (9 * ny + 73) * nx + 42;
    let top_node = NodeId((top_idx + 1) as u64);
    let ray_origin = [42.05, 73.05, 10.0];
    let ray_dir = [0.0, 0.0, -1.0];

    let t0 = Instant::now();
    let hit = bvh
        .pick_ray(ray_origin, ray_dir, None, None)
        .ok_or_else(|| ViewError::InvalidScene("expected 100k bolt hit".to_owned()))?;
    let pick_ms = t0.elapsed().as_secs_f64() * 1e3;
    assert_eq!(hit.node_id, top_node);
    assert!((hit.distance - 5.3).abs() < 1e-12);
    assert!(
        pick_ms < 2.0,
        "100k bolt pick_ray took {pick_ms:.3} ms (limit 2.0 ms)"
    );

    // Isolate buried bolt iz=4 (top face z = 2.2, t = 7.8) in <1 ms via O(1) AllowList.
    let buried_idx = (4 * ny + 73) * nx + 42;
    let buried_node = NodeId((buried_idx + 1) as u64);
    let allow = VisibilityMode::AllowList(HashSet::from([buried_node]));

    let t1 = Instant::now();
    let isolated = bvh
        .pick_ray(ray_origin, ray_dir, None, Some(&allow))
        .ok_or_else(|| ViewError::InvalidScene("expected isolated bolt hit".to_owned()))?;
    let isolate_ms = t1.elapsed().as_secs_f64() * 1e3;
    assert_eq!(isolated.node_id, buried_node);
    assert!((isolated.distance - 7.8).abs() < 1e-12);
    assert!(
        isolate_ms < 1.0,
        "AllowList 1-of-100k isolate took {isolate_ms:.3} ms (limit 1.0 ms)"
    );

    // Unnormalized direction preserves exact ray parameter t and scales world_to_local cleanly.
    let scaled_hit = bvh
        .pick_ray(ray_origin, [0.0, 0.0, -2.0], None, Some(&allow))
        .ok_or_else(|| ViewError::InvalidScene("expected scaled ray hit".to_owned()))?;
    assert_eq!(scaled_hit.node_id, buried_node);
    assert!((scaled_hit.distance - 3.9).abs() < 1e-12);
    assert!((scaled_hit.hit_point[2] - 2.2).abs() < 1e-12);

    Ok(())
}

#[test]
fn two_level_bvh_scaled_rotated_transform_preserves_t_and_cull_frustum_rejects_behind()
-> Result<(), ViewError> {
    let proto = MeshProto::new(
        MeshProtoId(7),
        box_local_tris([-0.5, -0.5, 0.0], [0.5, 0.5, 1.0]),
    );
    let local_aabb = proto.local_aabb();

    // Instance 0: inside frustum, rotated 45 deg around Z, scaled (2, 2, 3), translated to (0, 12, 0).
    let (s, c) = FRAC_PI_4.sin_cos();
    let xform_in = [
        [2.0 * c, 2.0 * s, 0.0, 0.0],
        [-2.0 * s, 2.0 * c, 0.0, 0.0],
        [0.0, 0.0, 3.0, 0.0],
        [0.0, 12.0, 0.0, 1.0],
    ];
    // Instance 1: behind camera at (0, -20, 0).
    let inst_in = TlasInstance::from_transform(NodeId(10), 0, xform_in, local_aabb)?;
    let inst_behind = TlasInstance::from_translation(NodeId(20), 0, [0.0, -20.0, 0.0], local_aabb)?;
    // Instance 2: in frustum at (2, 16, 0) but hidden via DenyList.
    let inst_denied = TlasInstance::from_translation(NodeId(30), 0, [2.0, 16.0, 0.0], local_aabb)?;

    let bvh = TwoLevelBvh::build(&[proto], vec![inst_in, inst_behind, inst_denied]);

    // Unnormalized vertical ray from z=10 downwards with speed 2 m/unit hits top z=3 at t=3.5.
    let hit = bvh
        .pick_ray([0.0, 12.0, 10.0], [0.0, 0.0, -2.0], None, None)
        .ok_or_else(|| ViewError::InvalidScene("expected transformed instance hit".to_owned()))?;
    assert_eq!(hit.node_id, NodeId(10));
    assert!((hit.distance - 3.5).abs() < 1e-12);
    assert!((hit.hit_point[2] - 3.0).abs() < 1e-12);

    // Clipping +Z at z=2.0 skips the z=3 top face and hits the bottom z=0 face at t=5.0.
    let mut sbox = SectionBox::unbounded();
    sbox.set_face_offset(FACE_MAX_Z, 2.0)?;
    sbox.set_face_active(FACE_MAX_Z, true)?;
    let clipped_hit = bvh
        .pick_ray([0.0, 12.0, 10.0], [0.0, 0.0, -2.0], Some(&sbox), None)
        .ok_or_else(|| ViewError::InvalidScene("expected sectioned instance hit".to_owned()))?;
    assert_eq!(clipped_hit.node_id, NodeId(10));
    assert!((clipped_hit.distance - 5.0).abs() < 1e-12);
    assert!(clipped_hit.hit_point[2].abs() < 1e-12);

    // Camera at (0, -2, 1.5) looking toward target (0, 12, 1.5) along +Y.
    let cam = OrbitCamera::new(
        [0.0, 12.0, 1.5],
        0.0,
        0.0,
        14.0,
        ProjectionMode::Perspective {
            fov_y_rad: FRAC_PI_4,
        },
    )?
    .with_clip_planes(1.0, 100.0)?;
    let planes = cam.frustum_planes_f64(16.0 / 9.0)?;

    let visible_all = bvh.cull_frustum(&planes, None);
    assert!(visible_all.contains(&0));
    assert!(!visible_all.contains(&1));
    assert!(visible_all.contains(&2));

    let deny = VisibilityMode::DenyList(HashSet::from([NodeId(30)]));
    let visible_filtered = bvh.cull_frustum(&planes, Some(&deny));
    assert_eq!(visible_filtered, vec![0]);

    Ok(())
}

#[test]
fn closest_point_analytical_slab_and_signed_inside_outside() -> Result<(), ViewError> {
    let mut tris = Vec::new();
    push_box_tris(&mut tris, [0.0, 0.0, 0.0], [10.0, 10.0, 2.0], NodeId(10));
    let bvh = SceneBvh::build(tris);

    // Direct AABB distance check.
    let slab_aabb = Aabb3 {
        min: [0.0, 0.0, 0.0],
        max: [10.0, 10.0, 2.0],
    };
    assert!(aabb_distance_sq(&slab_aabb, [5.0, 5.0, 1.0]).abs() < 1e-12);
    assert!((aabb_distance_sq(&slab_aabb, [13.0, 14.0, 2.0]) - 25.0).abs() < 1e-12);
    assert!(aabb_distance_sq(&Aabb3::EMPTY, [0.0, 0.0, 0.0]).is_infinite());

    // Direct triangle Voronoi check (face interior and vertex).
    let cp_face = closest_point_on_triangle(
        [0.25, 0.25, 3.0],
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
    );
    assert!((cp_face[0] - 0.25).abs() < 1e-12);
    assert!((cp_face[1] - 0.25).abs() < 1e-12);
    assert!(cp_face[2].abs() < 1e-12);

    // Above top face: positive signed distance, +Z outward normal.
    let above = bvh
        .closest_point([5.0, 5.0, 5.5], 10.0, None)
        .ok_or_else(|| ViewError::InvalidScene("expected hit above slab".to_owned()))?;
    assert_eq!(above.node_id, NodeId(10));
    assert!((above.closest_point[0] - 5.0).abs() < 1e-12);
    assert!((above.closest_point[1] - 5.0).abs() < 1e-12);
    assert!((above.closest_point[2] - 2.0).abs() < 1e-12);
    assert!((above.unsigned_distance_m - 3.5).abs() < 1e-12);
    assert!((above.signed_distance_m - 3.5).abs() < 1e-12);
    assert!(above.normal[0].abs() < 1e-12);
    assert!(above.normal[1].abs() < 1e-12);
    assert!((above.normal[2] - 1.0).abs() < 1e-12);

    // Off corner (13, 14, 2) -> distance 5.0 to corner (10, 10, 2).
    let corner = bvh
        .closest_point([13.0, 14.0, 2.0], 10.0, None)
        .ok_or_else(|| ViewError::InvalidScene("expected corner hit".to_owned()))?;
    assert!((corner.closest_point[0] - 10.0).abs() < 1e-12);
    assert!((corner.closest_point[1] - 10.0).abs() < 1e-12);
    assert!((corner.closest_point[2] - 2.0).abs() < 1e-12);
    assert!((corner.unsigned_distance_m - 5.0).abs() < 1e-12);
    assert!((corner.signed_distance_m - 5.0).abs() < 1e-12);

    // Inside slab at z = 1.75 (0.25 m below top face): negative signed distance.
    let inside = bvh
        .closest_point([5.0, 5.0, 1.75], 10.0, None)
        .ok_or_else(|| ViewError::InvalidScene("expected inside hit".to_owned()))?;
    assert!((inside.closest_point[2] - 2.0).abs() < 1e-12);
    assert!((inside.unsigned_distance_m - 0.25).abs() < 1e-12);
    assert!((inside.signed_distance_m + 0.25).abs() < 1e-12);
    assert!((inside.normal[2] - 1.0).abs() < 1e-12);

    // Exact surface contact with max_dist = 0.0.
    let on_surf = bvh
        .closest_point([5.0, 5.0, 2.0], 0.0, None)
        .ok_or_else(|| ViewError::InvalidScene("expected surface contact".to_owned()))?;
    assert!(on_surf.unsigned_distance_m.abs() < 1e-12);
    assert!(on_surf.signed_distance_m.abs() < 1e-12);

    // Beyond max_dist returns None.
    assert!(bvh.closest_point([5.0, 5.0, 5.5], 3.0, None).is_none());

    Ok(())
}

#[test]
fn closest_point_respects_allow_and_deny_visibility() -> Result<(), ViewError> {
    let mut tris = Vec::new();
    push_box_tris(&mut tris, [0.0, 0.0, 0.0], [2.0, 2.0, 2.0], NodeId(100));
    push_box_tris(&mut tris, [5.0, 0.0, 0.0], [7.0, 2.0, 2.0], NodeId(200));
    let bvh = SceneBvh::build(tris);

    let query = [3.0, 1.0, 1.0];
    let unfiltered = bvh
        .closest_point(query, 10.0, None)
        .ok_or_else(|| ViewError::InvalidScene("expected unfiltered hit".to_owned()))?;
    assert_eq!(unfiltered.node_id, NodeId(100));
    assert!((unfiltered.unsigned_distance_m - 1.0).abs() < 1e-12);

    let deny = VisibilityMode::DenyList(HashSet::from([NodeId(100)]));
    let denied = bvh
        .closest_point(query, 10.0, Some(&deny))
        .ok_or_else(|| ViewError::InvalidScene("expected denied fallback hit".to_owned()))?;
    assert_eq!(denied.node_id, NodeId(200));
    assert!((denied.unsigned_distance_m - 2.0).abs() < 1e-12);

    let allow = VisibilityMode::AllowList(HashSet::from([NodeId(200)]));
    let allowed = bvh
        .closest_point(query, 10.0, Some(&allow))
        .ok_or_else(|| ViewError::InvalidScene("expected allow-list hit".to_owned()))?;
    assert_eq!(allowed.node_id, NodeId(200));
    assert!((allowed.unsigned_distance_m - 2.0).abs() < 1e-12);

    let empty_allow = VisibilityMode::AllowList(HashSet::new());
    assert!(bvh.closest_point(query, 10.0, Some(&empty_allow)).is_none());
    Ok(())
}

#[test]
fn two_level_bvh_closest_point_rotated_scaled_matches_scene_bvh() -> Result<(), ViewError> {
    let local_tris = box_local_tris([-0.5, -0.5, 0.0], [0.5, 0.5, 1.0]);
    let proto = MeshProto::new(MeshProtoId(9), local_tris.clone());
    let local_aabb = proto.local_aabb();

    // Rotated 45 deg around Z, non-uniformly scaled (2, 3, 4), translated to (10, -5, 2).
    let (s, c) = FRAC_PI_4.sin_cos();
    let xform_a = [
        [2.0 * c, 2.0 * s, 0.0, 0.0],
        [-3.0 * s, 3.0 * c, 0.0, 0.0],
        [0.0, 0.0, 4.0, 0.0],
        [10.0, -5.0, 2.0, 1.0],
    ];
    let xform_b = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [-10.0, 0.0, 0.0, 1.0],
    ];

    let inst_a = TlasInstance::from_transform(NodeId(10), 0, xform_a, local_aabb)?;
    let inst_b = TlasInstance::from_transform(NodeId(20), 0, xform_b, local_aabb)?;
    let two_level = TwoLevelBvh::build(&[proto], vec![inst_a, inst_b]);

    // Build exact world-space SceneBvh reference from transformed triangles.
    let mut world_tris = Vec::with_capacity(local_tris.len() * 2);
    for (node_id, xform) in [(NodeId(10), xform_a), (NodeId(20), xform_b)] {
        for tri in &local_tris {
            world_tris.push(SceneTriangle::new(
                transform_point3_f64(xform, tri.v0),
                transform_point3_f64(xform, tri.v1),
                transform_point3_f64(xform, tri.v2),
                node_id,
                tri.triangle_index,
            ));
        }
    }
    let scene_bvh = SceneBvh::build(world_tris);

    let queries = [
        [12.5, -3.2, 4.0],  // outside rotated/scaled side face
        [10.0, -5.0, 8.25], // above top face
        [10.1, -4.9, 5.6],  // inside rotated/scaled box
        [14.0, -1.0, 9.0],  // outside corner
    ];
    for q in queries {
        let ref_hit = scene_bvh
            .closest_point(q, 25.0, None)
            .ok_or_else(|| ViewError::InvalidScene("expected SceneBvh hit".to_owned()))?;
        let inst_hit = two_level
            .closest_point(q, 25.0, None)
            .ok_or_else(|| ViewError::InvalidScene("expected TwoLevelBvh hit".to_owned()))?;

        assert_eq!(inst_hit.node_id, ref_hit.node_id);
        assert!((inst_hit.unsigned_distance_m - ref_hit.unsigned_distance_m).abs() < 1e-9);
        assert!((inst_hit.signed_distance_m - ref_hit.signed_distance_m).abs() < 1e-9);
        for axis in 0..3 {
            assert!((inst_hit.closest_point[axis] - ref_hit.closest_point[axis]).abs() < 1e-9);
            assert!((inst_hit.normal[axis] - ref_hit.normal[axis]).abs() < 1e-9);
        }
    }

    // VisibilityMode::DenyList skips NodeId(10) and finds NodeId(20).
    let deny = VisibilityMode::DenyList(HashSet::from([NodeId(10)]));
    let fallback = two_level
        .closest_point([10.0, -5.0, 4.0], 50.0, Some(&deny))
        .ok_or_else(|| ViewError::InvalidScene("expected fallback instance hit".to_owned()))?;
    assert_eq!(fallback.node_id, NodeId(20));

    Ok(())
}
