//! Exact rational planar B-Rep solid builders and iterative CSG cutter subtraction.

use std::collections::{HashMap, HashSet};

use cadr::brep::{
    BooleanOp, BrepError, BrepModel, CoEdge, CoEdgeId, Curve, Edge, EdgeId, EvolutionHistory, Face,
    FaceId, Loop, LoopId, Shell, ShellId, Solid, SolidId, Surface, VertexId, boolean_solids,
};
use cadr::predicates::{ExactPlane, ExactRational};

use crate::error::ArchError;

type ExactPoint2 = [ExactRational; 2];
pub(crate) type ExactPoint3 = [ExactRational; 3];

struct Placeholders {
    shell: ShellId,
    loop_id: LoopId,
    coedge: CoEdgeId,
}

fn placeholders() -> Result<Placeholders, ArchError> {
    let mut tmp = BrepModel::new();
    let solid = tmp.make_box([0.0, 0.0, 0.0], [1.0, 1.0, 1.0])?;
    let shell = tmp
        .solids
        .get(solid)
        .ok_or_else(|| BrepError::InvalidEntityId("placeholder solid".to_owned()))?
        .outer_shell;
    let face = *tmp
        .shells
        .get(shell)
        .ok_or_else(|| BrepError::InvalidEntityId("placeholder shell".to_owned()))?
        .faces
        .first()
        .ok_or_else(|| BrepError::InvalidEntityId("placeholder face".to_owned()))?;
    let loop_id = tmp
        .faces
        .get(face)
        .ok_or_else(|| BrepError::InvalidEntityId("placeholder face".to_owned()))?
        .outer_loop;
    let coedge = tmp
        .loops
        .get(loop_id)
        .ok_or_else(|| BrepError::InvalidEntityId("placeholder loop".to_owned()))?
        .coedge;
    Ok(Placeholders {
        shell,
        loop_id,
        coedge,
    })
}

/// Validates a simple 2D polygon and returns its vertices oriented counter-clockwise in exact
/// rational arithmetic.
pub(crate) fn validate_simple_polygon_2d(
    poly_2d: &[[f64; 2]],
) -> Result<Vec<ExactPoint2>, ArchError> {
    if poly_2d.len() < 3 {
        return Err(ArchError::InvalidDimensions(format!(
            "polygon requires at least 3 vertices, got {}",
            poly_2d.len()
        )));
    }

    let mut pts_rat = Vec::with_capacity(poly_2d.len());
    let mut seen = HashSet::with_capacity(poly_2d.len());
    for &[x, y] in poly_2d {
        let rx = ExactRational::from_f64(x)?;
        let ry = ExactRational::from_f64(y)?;
        let key = [rx, ry];
        if !seen.insert(key.clone()) {
            return Err(ArchError::InvalidDimensions(
                "polygon contains duplicate vertex".to_owned(),
            ));
        }
        pts_rat.push(key);
    }

    let twice_area = signed_twice_area_2d_exact(&pts_rat);
    if twice_area.is_zero() {
        return Err(ArchError::InvalidDimensions(
            "polygon has zero signed area".to_owned(),
        ));
    }
    if twice_area.signum() < 0 {
        pts_rat.reverse();
    }

    let n = pts_rat.len();
    for i in 0..n {
        let prev = &pts_rat[(i + n - 1) % n];
        let cur = &pts_rat[i];
        let next = &pts_rat[(i + 1) % n];
        if orient2d_rat(prev, cur, next) == 0 {
            let d1 = [&cur[0] - &prev[0], &cur[1] - &prev[1]];
            let d2 = [&next[0] - &cur[0], &next[1] - &cur[1]];
            let dot = &(&d1[0] * &d2[0]) + &(&d1[1] * &d2[1]);
            if dot.signum() < 0 {
                return Err(ArchError::InvalidDimensions(
                    "polygon folds back onto an adjacent edge".to_owned(),
                ));
            }
        }
    }

    for i in 0..n {
        let a = &pts_rat[i];
        let b = &pts_rat[(i + 1) % n];
        for j in (i + 2)..n {
            if i == 0 && j == n - 1 {
                continue;
            }
            let c = &pts_rat[j];
            let d = &pts_rat[(j + 1) % n];
            if segments_intersect_2d_exact(a, b, c, d) {
                return Err(ArchError::InvalidDimensions(
                    "polygon boundary self-intersects".to_owned(),
                ));
            }
        }
    }

    Ok(pts_rat)
}

/// Computes unsigned plan area (`m2`) and perimeter (`m`) of a validated simple 2D polygon.
pub(crate) fn polygon_area_and_perimeter_2d(poly_2d: &[[f64; 2]]) -> Result<(f64, f64), ArchError> {
    let pts = validate_simple_polygon_2d(poly_2d)?;
    let n = pts.len();
    let mut area2 = 0.0_f64;
    let mut perimeter = 0.0_f64;
    for i in 0..n {
        let a = [pts[i][0].to_f64_nearest(), pts[i][1].to_f64_nearest()];
        let b = [
            pts[(i + 1) % n][0].to_f64_nearest(),
            pts[(i + 1) % n][1].to_f64_nearest(),
        ];
        area2 += a[0] * b[1] - a[1] * b[0];
        perimeter += (b[0] - a[0]).hypot(b[1] - a[1]);
    }
    Ok((0.5 * area2.abs(), perimeter))
}

/// Extrudes a simple 2D polygon `poly_2d` (convex, concave, or rotated, either winding) from
/// `z_base` to `z_base + height` as an exact rational planar B-Rep solid verified via
/// `check_manifold_and_euler`.
pub fn make_prism_at(
    model: &mut BrepModel,
    poly_2d: &[[f64; 2]],
    z_base: f64,
    height: f64,
) -> Result<SolidId, ArchError> {
    if !z_base.is_finite() || !height.is_finite() || height <= 0.0 {
        return Err(ArchError::InvalidDimensions(format!(
            "prism z_base must be finite and height > 0, got z_base={z_base}, height={height}"
        )));
    }
    let z_top = z_base + height;
    if !z_top.is_finite() {
        return Err(ArchError::InvalidDimensions(
            "prism top elevation overflows finite f64".to_owned(),
        ));
    }

    let pts_rat = validate_simple_polygon_2d(poly_2d)?;
    let z0_rat = ExactRational::from_f64(z_base)?;
    let z1_rat = ExactRational::from_f64(z_top)?;
    if z1_rat <= z0_rat {
        return Err(ArchError::InvalidDimensions(
            "prism height collapses below z_base precision".to_owned(),
        ));
    }

    let n = pts_rat.len();
    let cap_triple = find_ccw_triangle_2d(&pts_rat).ok_or_else(|| {
        ArchError::InvalidDimensions("polygon has no non-collinear triangle".to_owned())
    })?;

    let mut bot_ex = Vec::with_capacity(n);
    let mut top_ex = Vec::with_capacity(n);
    let mut bot_v = Vec::with_capacity(n);
    let mut top_v = Vec::with_capacity(n);
    for [px, py] in pts_rat {
        let be = [px.clone(), py.clone(), z0_rat.clone()];
        let te = [px, py, z1_rat.clone()];
        bot_v.push(model.add_vertex_exact(be.clone()));
        top_v.push(model.add_vertex_exact(te.clone()));
        bot_ex.push(be);
        top_ex.push(te);
    }

    let mut bot_e = Vec::with_capacity(n);
    let mut top_e = Vec::with_capacity(n);
    let mut side_e = Vec::with_capacity(n);
    for i in 0..n {
        let next = (i + 1) % n;
        let bp0 = vertex_point(model, bot_v[i])?;
        let bp1 = vertex_point(model, bot_v[next])?;
        let tp0 = vertex_point(model, top_v[i])?;
        let tp1 = vertex_point(model, top_v[next])?;

        let b_dir = sub3(bp1, bp0);
        let t_dir = sub3(tp1, tp0);
        let s_dir = sub3(tp0, bp0);
        bot_e.push(model.edges.insert(Edge {
            start: bot_v[i],
            end: bot_v[next],
            curve: Curve::line(bp0, b_dir)?,
            t_range: (0.0, vec3_len(b_dir)),
            radial_head: None,
        }));
        top_e.push(model.edges.insert(Edge {
            start: top_v[i],
            end: top_v[next],
            curve: Curve::line(tp0, t_dir)?,
            t_range: (0.0, vec3_len(t_dir)),
            radial_head: None,
        }));
        side_e.push(model.edges.insert(Edge {
            start: bot_v[i],
            end: top_v[i],
            curve: Curve::line(bp0, s_dir)?,
            t_range: (0.0, vec3_len(s_dir)),
            radial_head: None,
        }));
    }

    let ph = placeholders()?;
    let solid_id = model.solids.insert(Solid {
        outer_shell: ph.shell,
        inner_shells: Vec::new(),
    });
    let shell_id = model.shells.insert(Shell {
        solid: solid_id,
        faces: Vec::new(),
    });
    if let Some(s) = model.solids.get_mut(solid_id) {
        s.outer_shell = shell_id;
    }

    let mut shell_faces = Vec::with_capacity(n + 2);
    let (ta, tb, tc) = cap_triple;

    let bot_origin = vertex_point(model, bot_v[0])?;
    let bot_plane = ExactPlane::from_three_points(&bot_ex[ta], &bot_ex[tc], &bot_ex[tb])?;
    let bot_edges: Vec<(EdgeId, bool)> = (0..n).rev().map(|i| (bot_e[i], false)).collect();
    shell_faces.push(insert_planar_face(
        model,
        shell_id,
        Surface::plane_with_u(bot_origin, [0.0, 0.0, -1.0], [1.0, 0.0, 0.0])?,
        Some(bot_plane),
        &bot_edges,
        &ph,
    )?);

    let top_origin = vertex_point(model, top_v[0])?;
    let top_plane = ExactPlane::from_three_points(&top_ex[ta], &top_ex[tb], &top_ex[tc])?;
    let top_edges: Vec<(EdgeId, bool)> = (0..n).map(|i| (top_e[i], true)).collect();
    shell_faces.push(insert_planar_face(
        model,
        shell_id,
        Surface::plane_with_u(top_origin, [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])?,
        Some(top_plane),
        &top_edges,
        &ph,
    )?);

    for i in 0..n {
        let next = (i + 1) % n;
        let p0 = vertex_point(model, bot_v[i])?;
        let p1 = vertex_point(model, bot_v[next])?;
        let edge_dir = sub3(p1, p0);
        let side_normal = [edge_dir[1], -edge_dir[0], 0.0];
        let side_plane = ExactPlane::from_three_points(&bot_ex[i], &bot_ex[next], &top_ex[i])?;
        let side_surf = Surface::plane_with_u(p0, side_normal, edge_dir)?;
        let side_edges = [
            (bot_e[i], true),
            (side_e[next], true),
            (top_e[i], false),
            (side_e[i], false),
        ];
        shell_faces.push(insert_planar_face(
            model,
            shell_id,
            side_surf,
            Some(side_plane),
            &side_edges,
            &ph,
        )?);
    }

    if let Some(sh) = model.shells.get_mut(shell_id) {
        sh.faces = shell_faces;
    }
    let _ = model.check_manifold_and_euler(solid_id)?;
    Ok(solid_id)
}

/// Builds a closed watertight planar polyhedron from 3D `vertices` and outward-CCW `face_rings`,
/// verified via `check_manifold_and_euler`.
pub fn make_planar_polyhedron(
    model: &mut BrepModel,
    vertices: &[[f64; 3]],
    face_rings: &[Vec<usize>],
) -> Result<SolidId, ArchError> {
    if vertices.len() < 4 || face_rings.len() < 4 {
        return Err(ArchError::InvalidDimensions(format!(
            "polyhedron requires >= 4 vertices and >= 4 faces, got {} vertices and {} faces",
            vertices.len(),
            face_rings.len()
        )));
    }

    let mut verts_ex = Vec::with_capacity(vertices.len());
    for &[x, y, z] in vertices {
        if !x.is_finite() || !y.is_finite() || !z.is_finite() {
            return Err(ArchError::InvalidDimensions(
                "polyhedron vertex coordinates must be finite".to_owned(),
            ));
        }
        verts_ex.push([
            ExactRational::from_f64(x)?,
            ExactRational::from_f64(y)?,
            ExactRational::from_f64(z)?,
        ]);
    }

    make_planar_polyhedron_exact(model, &verts_ex, face_rings)
}

pub(crate) fn make_planar_polyhedron_exact(
    model: &mut BrepModel,
    verts_ex: &[ExactPoint3],
    face_rings: &[Vec<usize>],
) -> Result<SolidId, ArchError> {
    if verts_ex.len() < 4 || face_rings.len() < 4 {
        return Err(ArchError::InvalidDimensions(format!(
            "polyhedron requires >= 4 vertices and >= 4 faces, got {} vertices and {} faces",
            verts_ex.len(),
            face_rings.len()
        )));
    }

    let vertices: Vec<[f64; 3]> = verts_ex
        .iter()
        .map(|p| {
            [
                p[0].to_f64_nearest(),
                p[1].to_f64_nearest(),
                p[2].to_f64_nearest(),
            ]
        })
        .collect();
    if vertices
        .iter()
        .any(|p| !p[0].is_finite() || !p[1].is_finite() || !p[2].is_finite())
    {
        return Err(ArchError::InvalidDimensions(
            "polyhedron vertex coordinates must be finite".to_owned(),
        ));
    }

    let mut used_coords: HashMap<ExactPoint3, usize> = HashMap::new();
    for (f_idx, ring) in face_rings.iter().enumerate() {
        if ring.len() < 3 {
            return Err(ArchError::InvalidDimensions(format!(
                "face {f_idx} requires at least 3 vertices, got {}",
                ring.len()
            )));
        }
        let mut ring_seen = HashSet::with_capacity(ring.len());
        for &vid in ring {
            if vid >= verts_ex.len() {
                return Err(ArchError::InvalidDimensions(format!(
                    "face {f_idx} references out-of-range vertex index {vid}"
                )));
            }
            if !ring_seen.insert(vid) {
                return Err(ArchError::InvalidDimensions(format!(
                    "face {f_idx} repeats vertex index {vid}"
                )));
            }
            if let Some(&other) = used_coords.get(&verts_ex[vid]) {
                if other != vid {
                    return Err(ArchError::InvalidDimensions(format!(
                        "distinct vertices {other} and {vid} share identical coordinates"
                    )));
                }
            } else {
                used_coords.insert(verts_ex[vid].clone(), vid);
            }
        }
    }

    let mut vert_ids: Vec<Option<VertexId>> = vec![None; verts_ex.len()];
    for ring in face_rings {
        for &vid in ring {
            if vert_ids[vid].is_none() {
                vert_ids[vid] = Some(model.add_vertex_exact(verts_ex[vid].clone()));
            }
        }
    }

    let ph = placeholders()?;
    let solid_id = model.solids.insert(Solid {
        outer_shell: ph.shell,
        inner_shells: Vec::new(),
    });
    let shell_id = model.shells.insert(Shell {
        solid: solid_id,
        faces: Vec::new(),
    });
    if let Some(s) = model.solids.get_mut(solid_id) {
        s.outer_shell = shell_id;
    }

    let mut edge_map: HashMap<(usize, usize), EdgeId> = HashMap::new();
    let mut shell_faces = Vec::with_capacity(face_rings.len());

    for (f_idx, ring) in face_rings.iter().enumerate() {
        let (exact_plane, unit_n) = build_face_plane(f_idx, ring, &vertices, verts_ex)?;
        let m = ring.len();
        let mut directed_edges = Vec::with_capacity(m);
        for i in 0..m {
            let u = ring[i];
            let v = ring[(i + 1) % m];
            let (key, sense) = if u < v {
                ((u, v), true)
            } else {
                ((v, u), false)
            };
            let eid = if let Some(&existing) = edge_map.get(&key) {
                existing
            } else {
                let va = vert_ids[key.0].ok_or_else(|| {
                    BrepError::InvalidEntityId(format!("missing vertex {}", key.0))
                })?;
                let vb = vert_ids[key.1].ok_or_else(|| {
                    BrepError::InvalidEntityId(format!("missing vertex {}", key.1))
                })?;
                let pa = vertex_point(model, va)?;
                let pb = vertex_point(model, vb)?;
                let dir = sub3(pb, pa);
                let created = model.edges.insert(Edge {
                    start: va,
                    end: vb,
                    curve: Curve::line(pa, dir)?,
                    t_range: (0.0, vec3_len(dir)),
                    radial_head: None,
                });
                edge_map.insert(key, created);
                created
            };
            directed_edges.push((eid, sense));
        }

        let surf = Surface::plane(vertices[ring[0]], unit_n)?;
        let fid = insert_planar_face(
            model,
            shell_id,
            surf,
            Some(exact_plane),
            &directed_edges,
            &ph,
        )?;
        shell_faces.push(fid);
    }

    if let Some(sh) = model.shells.get_mut(shell_id) {
        sh.faces = shell_faces;
    }
    let _ = model.check_manifold_and_euler(solid_id)?;
    Ok(solid_id)
}

/// Iteratively subtracts each `(cutter_model, cutter_solid)` from `(base_model, base_solid)` using
/// exact `BooleanOp::Difference`, returning the resulting model, solid, and per-step
/// [`EvolutionHistory`] records.
pub fn subtract_cutters(
    base_model: BrepModel,
    base_solid: SolidId,
    cutters: &[(BrepModel, SolidId)],
) -> Result<(BrepModel, SolidId, Vec<EvolutionHistory>), ArchError> {
    let _ = base_model.check_manifold_and_euler(base_solid)?;

    let mut cur_model = base_model;
    let mut cur_solid = base_solid;
    let mut histories = Vec::with_capacity(cutters.len());

    for (idx, (cutter_model, cutter_solid)) in cutters.iter().enumerate() {
        let (next_model, history) = boolean_solids(
            &cur_model,
            cur_solid,
            cutter_model,
            *cutter_solid,
            BooleanOp::Difference,
        )?;

        let solid_count = next_model.solids.len();
        if solid_count == 0 {
            return Err(ArchError::InvalidDimensions(format!(
                "cutter {idx} removed entire host solid"
            )));
        }
        if solid_count > 1 {
            return Err(ArchError::InvalidDimensions(format!(
                "cutter {idx} split host solid into {solid_count} disconnected parts"
            )));
        }

        let Some((next_solid, _)) = next_model.solids.iter().next() else {
            return Err(ArchError::Brep(BrepError::BooleanError(
                "missing solid after Boolean difference".to_owned(),
            )));
        };
        let _ = next_model.check_manifold_and_euler(next_solid)?;

        cur_model = next_model;
        cur_solid = next_solid;
        histories.push(history);
    }

    Ok((cur_model, cur_solid, histories))
}

fn build_face_plane(
    face_idx: usize,
    ring: &[usize],
    vertices: &[[f64; 3]],
    verts_ex: &[ExactPoint3],
) -> Result<(ExactPlane, [f64; 3]), ArchError> {
    let o = &verts_ex[ring[0]];
    let mut sum_n = [
        ExactRational::zero(),
        ExactRational::zero(),
        ExactRational::zero(),
    ];
    let mut tris = Vec::with_capacity(ring.len().saturating_sub(2));

    for k in 1..(ring.len() - 1) {
        let a = sub3_rat(&verts_ex[ring[k]], o);
        let b = sub3_rat(&verts_ex[ring[k + 1]], o);
        let tri_n = cross3_rat(&a, &b);
        sum_n[0] = &sum_n[0] + &tri_n[0];
        sum_n[1] = &sum_n[1] + &tri_n[1];
        sum_n[2] = &sum_n[2] + &tri_n[2];
        tris.push((k, tri_n));
    }

    if sum_n[0].is_zero() && sum_n[1].is_zero() && sum_n[2].is_zero() {
        return Err(ArchError::InvalidDimensions(format!(
            "face {face_idx} has zero planar area"
        )));
    }

    let chosen_k = tris
        .iter()
        .find(|(_, tri_n)| dot3_rat(tri_n, &sum_n).signum() > 0)
        .map(|(k, _)| *k)
        .ok_or_else(|| {
            ArchError::InvalidDimensions(format!(
                "face {face_idx} has no positively oriented non-collinear triangle"
            ))
        })?;

    let exact_plane =
        ExactPlane::from_three_points(o, &verts_ex[ring[chosen_k]], &verts_ex[ring[chosen_k + 1]])?;

    let raw_n = [
        sum_n[0].to_f64_nearest(),
        sum_n[1].to_f64_nearest(),
        sum_n[2].to_f64_nearest(),
    ];
    let norm = (raw_n[0] * raw_n[0] + raw_n[1] * raw_n[1] + raw_n[2] * raw_n[2]).sqrt();
    if !norm.is_finite() || norm <= 0.0 {
        return Err(ArchError::InvalidDimensions(format!(
            "face {face_idx} normal has zero length"
        )));
    }
    let unit_n = [raw_n[0] / norm, raw_n[1] / norm, raw_n[2] / norm];

    let p0 = vertices[ring[0]];
    for &idx in ring {
        let d = sub3(vertices[idx], p0);
        let dist = (d[0] * unit_n[0] + d[1] * unit_n[1] + d[2] * unit_n[2]).abs();
        if !dist.is_finite() || dist > 1e-7 {
            return Err(ArchError::InvalidDimensions(format!(
                "face {face_idx} vertex {idx} is non-coplanar by {dist:.3e} m"
            )));
        }
    }

    Ok((exact_plane, unit_n))
}

fn insert_planar_face(
    model: &mut BrepModel,
    shell: ShellId,
    surface: Surface,
    exact_plane: Option<ExactPlane>,
    outer_edges: &[(EdgeId, bool)],
    ph: &Placeholders,
) -> Result<FaceId, ArchError> {
    if outer_edges.is_empty() {
        return Err(ArchError::InvalidDimensions(
            "cannot create face with empty boundary loop".to_owned(),
        ));
    }

    let face_id = model.faces.insert(Face {
        shell,
        surface,
        exact_plane,
        outer_loop: ph.loop_id,
        inner_loops: Vec::new(),
        sense: true,
    });

    let mut ce_ids = Vec::with_capacity(outer_edges.len());
    for &(edge, sense) in outer_edges {
        let ce_id = model.coedges.insert(CoEdge {
            edge,
            face_loop: ph.loop_id,
            sense,
            pcurve: None,
            next: ph.coedge,
            prev: ph.coedge,
            radial_next: ph.coedge,
            radial_prev: ph.coedge,
        });
        if let Some(ce) = model.coedges.get_mut(ce_id) {
            ce.radial_next = ce_id;
            ce.radial_prev = ce_id;
        }
        ce_ids.push(ce_id);
    }

    let loop_id = model.loops.insert(Loop {
        face: face_id,
        coedge: ce_ids[0],
        is_outer: true,
    });

    let n = ce_ids.len();
    for i in 0..n {
        let cur = ce_ids[i];
        let next = ce_ids[(i + 1) % n];
        let prev = ce_ids[(i + n - 1) % n];
        if let Some(ce) = model.coedges.get_mut(cur) {
            ce.face_loop = loop_id;
            ce.next = next;
            ce.prev = prev;
        }
        model.link_radial(outer_edges[i].0, cur)?;
    }

    if let Some(f) = model.faces.get_mut(face_id) {
        f.outer_loop = loop_id;
    }

    Ok(face_id)
}

fn vertex_point(model: &BrepModel, id: VertexId) -> Result<[f64; 3], BrepError> {
    Ok(model
        .vertices
        .get(id)
        .ok_or_else(|| BrepError::InvalidEntityId(format!("missing vertex {id:?}")))?
        .point)
}

fn find_ccw_triangle_2d(pts: &[ExactPoint2]) -> Option<(usize, usize, usize)> {
    let n = pts.len();
    if n < 3 {
        return None;
    }
    for k in 1..(n - 1) {
        if orient2d_rat(&pts[0], &pts[k], &pts[k + 1]) > 0 {
            return Some((0, k, k + 1));
        }
    }
    None
}

#[inline]
fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn vec3_len(v: [f64; 3]) -> f64 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

#[inline]
fn sub3_rat(a: &ExactPoint3, b: &ExactPoint3) -> ExactPoint3 {
    [&a[0] - &b[0], &a[1] - &b[1], &a[2] - &b[2]]
}

#[inline]
fn cross3_rat(a: &ExactPoint3, b: &ExactPoint3) -> ExactPoint3 {
    [
        &(&a[1] * &b[2]) - &(&a[2] * &b[1]),
        &(&a[2] * &b[0]) - &(&a[0] * &b[2]),
        &(&a[0] * &b[1]) - &(&a[1] * &b[0]),
    ]
}

#[inline]
fn dot3_rat(a: &ExactPoint3, b: &ExactPoint3) -> ExactRational {
    &(&a[0] * &b[0]) + &(&(&a[1] * &b[1]) + &(&a[2] * &b[2]))
}

fn signed_twice_area_2d_exact(pts: &[ExactPoint2]) -> ExactRational {
    let n = pts.len();
    let mut sum = ExactRational::zero();
    for i in 0..n {
        let a = &pts[i];
        let b = &pts[(i + 1) % n];
        let term = &(&a[0] * &b[1]) - &(&a[1] * &b[0]);
        sum = &sum + &term;
    }
    sum
}

fn orient2d_rat(a: &ExactPoint2, b: &ExactPoint2, c: &ExactPoint2) -> i8 {
    let abx = &b[0] - &a[0];
    let aby = &b[1] - &a[1];
    let acx = &c[0] - &a[0];
    let acy = &c[1] - &a[1];
    (&(&abx * &acy) - &(&aby * &acx)).signum()
}

fn in_bbox_2d_rat(p: &ExactPoint2, a: &ExactPoint2, b: &ExactPoint2) -> bool {
    let (min_x, max_x) = if a[0] <= b[0] {
        (&a[0], &b[0])
    } else {
        (&b[0], &a[0])
    };
    let (min_y, max_y) = if a[1] <= b[1] {
        (&a[1], &b[1])
    } else {
        (&b[1], &a[1])
    };
    &p[0] >= min_x && &p[0] <= max_x && &p[1] >= min_y && &p[1] <= max_y
}

fn segments_intersect_2d_exact(
    a: &ExactPoint2,
    b: &ExactPoint2,
    c: &ExactPoint2,
    d: &ExactPoint2,
) -> bool {
    let o1 = orient2d_rat(a, b, c);
    let o2 = orient2d_rat(a, b, d);
    let o3 = orient2d_rat(c, d, a);
    let o4 = orient2d_rat(c, d, b);

    if o1 != 0 && o2 != 0 && o1 != o2 && o3 != 0 && o4 != 0 && o3 != o4 {
        return true;
    }
    (o1 == 0 && in_bbox_2d_rat(c, a, b))
        || (o2 == 0 && in_bbox_2d_rat(d, a, b))
        || (o3 == 0 && in_bbox_2d_rat(a, c, d))
        || (o4 == 0 && in_bbox_2d_rat(b, c, d))
}

#[cfg(test)]
mod tests {
    use cadr::brep::BrepModel;

    use super::{make_planar_polyhedron, make_prism_at, subtract_cutters};
    use crate::error::ArchError;

    #[test]
    fn rotated_concave_prism_at_nonzero_z_and_subtraction() -> Result<(), ArchError> {
        // Concave L-shape rotated by 30 deg at z_base = 3.25 m.
        let angle = 30.0_f64.to_radians();
        let (s, c) = angle.sin_cos();
        let rot = |x: f64, y: f64| -> [f64; 2] { [x * c - y * s, x * s + y * c] };

        let poly = [
            rot(0.0, 0.0),
            rot(4.0, 0.0),
            rot(4.0, 1.0),
            rot(1.0, 1.0),
            rot(1.0, 3.0),
            rot(0.0, 3.0),
        ];

        let mut model = BrepModel::new();
        let solid = make_prism_at(&mut model, &poly, 3.25, 2.5)?;
        let report = model.check_manifold_and_euler(solid)?;
        assert_eq!(report.genus, 0);
        // L-shape area: 4*1 + 1*2 = 6.0; volume = 6.0 * 2.5 = 15.0.
        assert!((report.volume - 15.0).abs() < 1e-10);

        let mut cutter_model = BrepModel::new();
        let cutter_poly = [
            rot(1.5, 0.25),
            rot(2.5, 0.25),
            rot(2.5, 0.75),
            rot(1.5, 0.75),
        ];
        let cutter_solid = make_prism_at(&mut cutter_model, &cutter_poly, 3.0, 3.0)?;
        let (cut_model, cut_solid, histories) =
            subtract_cutters(model, solid, &[(cutter_model, cutter_solid)])?;
        assert_eq!(histories.len(), 1);
        let cut_rep = cut_model.check_manifold_and_euler(cut_solid)?;
        assert_eq!(cut_rep.genus, 1);
        assert!((cut_rep.volume - 13.75).abs() < 1e-9);
        Ok(())
    }

    #[test]
    fn planar_polyhedron_wedge_satisfies_euler() -> Result<(), ArchError> {
        let vertices = [
            [0.0, 0.0, 0.0],
            [2.0, 0.0, 0.0],
            [2.0, 3.0, 0.0],
            [0.0, 3.0, 0.0],
            [2.0, 0.0, 1.5],
            [2.0, 3.0, 1.5],
        ];
        let faces = vec![
            vec![0, 3, 2, 1],
            vec![1, 2, 5, 4],
            vec![0, 1, 4],
            vec![3, 5, 2],
            vec![0, 4, 5, 3],
        ];
        let mut model = BrepModel::new();
        let solid = make_planar_polyhedron(&mut model, &vertices, &faces)?;
        let report = model.check_manifold_and_euler(solid)?;
        assert_eq!(report.vertices, 6);
        assert_eq!(report.edges, 9);
        assert_eq!(report.faces, 5);
        assert_eq!(report.genus, 0);
        assert!((report.volume - (0.5 * 2.0 * 1.5 * 3.0)).abs() < 1e-12);
        Ok(())
    }
}
