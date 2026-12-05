//! Third-party IFC4.3 decoders for `IfcAlignment` corridors and `IfcGeographicElement` terrain TINs.

use aecr_civil::{Alignment3D, HorizontalElement, TinSurface, VerticalElement};
use aecr_pig::{ContentHash, ElementGuid, NodeKind, NodePayload, PigNode};
use ifcr::step::EntityRecord;

use super::error::AecrIfcError;
use super::geom_read::{read_product_curve_3d, read_product_mesh};
use super::import::{ImportBuilder, ParsedIfcEnv};
use super::step_read::transform_point3;

pub(crate) fn import_third_party_alignment(
    env: &ParsedIfcEnv<'_>,
    rec: &EntityRecord,
    guid: &ElementGuid,
    name: String,
    ib: &mut ImportBuilder,
) -> Result<(), AecrIfcError> {
    let Some(raw_pts) = read_product_curve_3d(&env.step, rec)? else {
        ib.report.warnings.push(format!(
            "skipped IfcAlignment #{} with no readable 3D curve",
            rec.id
        ));
        return Ok(());
    };
    let wmat = env.world_mat_of(rec.id);
    let pts: Vec<[f64; 3]> = raw_pts
        .into_iter()
        .map(|p| env.apply_georef_m(transform_point3(wmat, p)))
        .collect();
    let align = build_piecewise_alignment(&pts)?;
    let new_id = ib.alloc_id();
    ib.push_node(PigNode {
        id: new_id,
        guid: guid.clone(),
        name,
        kind: NodeKind::SolidFeature,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: NodePayload::CustomJson(serde_json::to_value(&align)?),
        content_hash: ContentHash::ZERO,
    });
    ib.report.alignments += 1;
    Ok(())
}

pub(crate) fn import_third_party_terrain(
    env: &ParsedIfcEnv<'_>,
    rec: &EntityRecord,
    guid: &ElementGuid,
    name: String,
    ib: &mut ImportBuilder,
) -> Result<(), AecrIfcError> {
    let Some(mesh) = read_product_mesh(&env.step, rec)? else {
        ib.report.warnings.push(format!(
            "skipped IfcGeographicElement #{} with no TriangulatedFaceSet",
            rec.id
        ));
        return Ok(());
    };
    let wmat = env.world_mat_of(rec.id);
    let verts: Vec<[f64; 3]> = mesh
        .vertices
        .into_iter()
        .map(|p| env.apply_georef_m(transform_point3(wmat, p)))
        .collect();
    let tin = TinSurface::from_mesh(verts, mesh.triangles)?;
    let new_id = ib.alloc_id();
    ib.push_node(PigNode {
        id: new_id,
        guid: guid.clone(),
        name,
        kind: NodeKind::SolidFeature,
        inputs: Vec::new(),
        anchors: Vec::new(),
        payload: NodePayload::CustomJson(serde_json::to_value(&tin)?),
        content_hash: ContentHash::ZERO,
    });
    ib.report.terrains += 1;
    Ok(())
}

fn build_piecewise_alignment(pts: &[[f64; 3]]) -> Result<Alignment3D, AecrIfcError> {
    let mut horizontal = Vec::new();
    let mut vertical = Vec::new();
    let mut ch = 0.0_f64;
    for pair in pts.windows(2) {
        let a = pair[0];
        let b = pair[1];
        let de = b[0] - a[0];
        let dn = b[1] - a[1];
        let len = de.hypot(dn);
        if len <= 1e-6 {
            continue;
        }
        horizontal.push(HorizontalElement::Tangent {
            start: [a[0], a[1]],
            azimuth_rad: de.atan2(dn),
            length_m: len,
        });
        vertical.push(VerticalElement::Grade {
            start_ch_m: ch,
            start_elev_m: a[2],
            grade: (b[2] - a[2]) / len,
        });
        ch += len;
    }
    if horizontal.is_empty() {
        return Err(AecrIfcError::InvalidModel(
            "IfcAlignment curve contains no non-zero horizontal segments".to_owned(),
        ));
    }
    Ok(Alignment3D::new(horizontal, vertical)?)
}
