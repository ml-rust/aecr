//! Smart element-bound annotation tags with leader polylines, arrowheads, geometric frames,
//! and live `PigGraph` label formatting.

use std::collections::BTreeMap;
use std::f64::consts::PI;

use aecr_pig::{NodeId, NodePayload, PigGraph, PigNode};
use serde::{Deserialize, Serialize};

use crate::error::DrawError;
use crate::layers::DrawingLayer;
use crate::paper::{SheetPrimitive, TextAlign};

/// Arrowhead termination style drawn at the anchor tip of a [`SmartTag`] or [`crate::Keynote`] leader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ArrowheadStyle {
    /// Filled triangular arrowhead pointing to the leader tip.
    ClosedFilled,
    /// Two open V-shaped stroke wings at the leader tip.
    Open,
    /// Small circular dot centered on the leader tip.
    Dot,
    /// Architectural 45-degree diagonal tick mark at the leader tip.
    Tick,
    /// No arrowhead marker.
    None,
}

/// Geometric boundary frame drawn around a [`SmartTag`] or [`crate::Keynote`] label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum TagFrame {
    /// Rectangular box frame sized to fit the label text.
    Box,
    /// Circular bubble frame enclosing the label text.
    Circle,
    /// Regular flat-topped hexagonal frame enclosing the label text.
    Hexagon,
    /// Unframed bare text annotation.
    None,
}

/// Element-bound smart annotation tag with leader polyline, arrowhead, frame, and live format template.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SmartTag {
    /// Bound PIG element identifier.
    pub node_id: NodeId,
    /// Ordered leader polyline vertices `[x_mm, y_mm]` from anchor tip (`[0]`) to tag head (last point).
    pub leader_points_mm: Vec<[f64; 2]>,
    /// Arrowhead style placed at `leader_points_mm[0]`.
    pub arrowhead: ArrowheadStyle,
    /// Arrowhead length or diameter in sheet millimeters.
    pub arrowhead_size_mm: f64,
    /// Enclosing geometric frame centered at the tag head.
    pub frame: TagFrame,
    /// Live format template (for example, `"{name}"` or `"{id}: {width_m}x{height_m}"`) or literal label.
    pub format_template: String,
    /// Text cap height in sheet millimeters.
    pub text_height_mm: f64,
    /// Assigned drawing layer.
    pub layer: DrawingLayer,
}

/// Resolves `{placeholder}` fields in `template` against live properties on `node`.
#[must_use]
pub fn format_smart_tag_label(template: &str, node: &PigNode) -> String {
    let mut vars: BTreeMap<String, String> = BTreeMap::new();
    vars.insert("id".to_owned(), node.id.get().to_string());
    vars.insert("guid".to_owned(), node.guid.as_str().to_owned());
    vars.insert("name".to_owned(), node.name.clone());
    vars.insert("kind".to_owned(), format!("{:?}", node.kind));

    match &node.payload {
        NodePayload::BoxSolid { size, .. } => {
            vars.insert("width_m".to_owned(), fmt_clean_f64(size[0]));
            vars.insert("depth_m".to_owned(), fmt_clean_f64(size[1]));
            vars.insert("height_m".to_owned(), fmt_clean_f64(size[2]));
        }
        NodePayload::CylinderSolid { radius, height, .. } => {
            vars.insert("radius_m".to_owned(), fmt_clean_f64(*radius));
            vars.insert("diameter_m".to_owned(), fmt_clean_f64(*radius * 2.0));
            vars.insert("height_m".to_owned(), fmt_clean_f64(*height));
        }
        NodePayload::Level { elevation_m, name } => {
            vars.insert("elevation_m".to_owned(), fmt_clean_f64(*elevation_m));
            vars.insert("level_name".to_owned(), name.clone());
        }
        NodePayload::ScalarParam { value, unit } => {
            vars.insert("value".to_owned(), fmt_clean_f64(*value));
            vars.insert("unit".to_owned(), unit.clone());
        }
        NodePayload::CustomJson(serde_json::Value::Object(map)) => {
            collect_json_vars(map, &mut vars);
            if let Some(serde_json::Value::Object(params)) = map.get("parameters") {
                collect_json_vars(params, &mut vars);
            }
        }
        NodePayload::DatumPlane { .. }
        | NodePayload::GridAxis { .. }
        | NodePayload::Placement { .. }
        | NodePayload::CustomJson(_)
        | NodePayload::CustomMsgPack(_) => {}
    }

    let mut out = String::with_capacity(template.len());
    let mut chars = template.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '{' {
            let mut key = String::new();
            let mut closed = false;
            for next_ch in chars.by_ref() {
                if next_ch == '}' {
                    closed = true;
                    break;
                }
                key.push(next_ch);
            }
            if closed {
                if let Some(val) = vars.get(&key) {
                    out.push_str(val);
                } else {
                    out.push('{');
                    out.push_str(&key);
                    out.push('}');
                }
            } else {
                out.push('{');
                out.push_str(&key);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Emits vector [`SheetPrimitive`]s for `tag`, resolving its live format template against `graph`.
pub fn emit_smart_tag_from_pig(
    tag: &SmartTag,
    graph: &PigGraph,
) -> Result<Vec<SheetPrimitive>, DrawError> {
    let node = graph.get(tag.node_id).ok_or_else(|| {
        DrawError::InvalidSheet(format!(
            "smart tag references unknown PIG node {}",
            tag.node_id
        ))
    })?;
    let resolved = format_smart_tag_label(&tag.format_template, node);
    emit_smart_tag(tag, Some(&resolved))
}

/// Emits vector [`SheetPrimitive`]s for `tag` using `resolved_label` (or `tag.format_template`
/// verbatim when `None`).
pub fn emit_smart_tag(
    tag: &SmartTag,
    resolved_label: Option<&str>,
) -> Result<Vec<SheetPrimitive>, DrawError> {
    let label = resolved_label.unwrap_or(&tag.format_template);
    emit_callout_primitives(
        &tag.leader_points_mm,
        tag.arrowhead,
        tag.arrowhead_size_mm,
        tag.frame,
        label,
        tag.text_height_mm,
        tag.layer,
    )
}

/// Shared deterministic primitive generator for leader-and-frame callout annotations.
pub(crate) fn emit_callout_primitives(
    leader_points_mm: &[[f64; 2]],
    arrowhead: ArrowheadStyle,
    arrowhead_size_mm: f64,
    frame: TagFrame,
    label: &str,
    text_height_mm: f64,
    layer: DrawingLayer,
) -> Result<Vec<SheetPrimitive>, DrawError> {
    if leader_points_mm.is_empty() {
        return Err(DrawError::InvalidSheet(
            "annotation tag requires at least one leader/head point".to_owned(),
        ));
    }
    for &[x, y] in leader_points_mm {
        if !x.is_finite() || !y.is_finite() {
            return Err(DrawError::InvalidSheet(
                "annotation tag leader contains non-finite coordinates".to_owned(),
            ));
        }
    }
    if !text_height_mm.is_finite() || text_height_mm <= 0.0 {
        return Err(DrawError::InvalidSheet(format!(
            "annotation tag text_height_mm must be finite and positive, got {text_height_mm}"
        )));
    }
    if !arrowhead_size_mm.is_finite() || arrowhead_size_mm < 0.0 {
        return Err(DrawError::InvalidSheet(format!(
            "annotation tag arrowhead_size_mm must be finite and non-negative, got {arrowhead_size_mm}"
        )));
    }

    let mut out = Vec::with_capacity(leader_points_mm.len() + 6);

    // 1. Leader polyline segments.
    for seg in leader_points_mm.windows(2) {
        out.push(SheetPrimitive::Line {
            a: seg[0],
            b: seg[1],
            layer,
        });
    }

    // 2. Arrowhead at leader tip pointing away from the second vertex toward the tip.
    if leader_points_mm.len() >= 2 && arrowhead_size_mm > 1e-6 {
        let tip = leader_points_mm[0];
        let next = leader_points_mm[1];
        let dx = next[0] - tip[0];
        let dy = next[1] - tip[1];
        let len = dx.hypot(dy);
        if len > 1e-9 {
            let ux = dx / len;
            let uy = dy / len;
            let nx = -uy;
            let ny = ux;
            let s = arrowhead_size_mm;
            let half_w = s * 0.35;
            let base = [tip[0] + ux * s, tip[1] + uy * s];
            let left = [base[0] + nx * half_w, base[1] + ny * half_w];
            let right = [base[0] - nx * half_w, base[1] - ny * half_w];

            match arrowhead {
                ArrowheadStyle::ClosedFilled => {
                    out.push(SheetPrimitive::Polygon {
                        rings: vec![vec![tip, left, right]],
                        layer,
                        fill: true,
                    });
                }
                ArrowheadStyle::Open => {
                    out.push(SheetPrimitive::Line {
                        a: tip,
                        b: left,
                        layer,
                    });
                    out.push(SheetPrimitive::Line {
                        a: tip,
                        b: right,
                        layer,
                    });
                }
                ArrowheadStyle::Dot => {
                    out.push(SheetPrimitive::Circle {
                        center: tip,
                        radius: s * 0.3,
                        layer,
                    });
                }
                ArrowheadStyle::Tick => {
                    let half = s * 0.5;
                    let diag = half * std::f64::consts::FRAC_1_SQRT_2;
                    out.push(SheetPrimitive::Line {
                        a: [tip[0] - diag, tip[1] - diag],
                        b: [tip[0] + diag, tip[1] + diag],
                        layer,
                    });
                }
                ArrowheadStyle::None => {}
            }
        }
    }

    // 3. Frame centered at the tag head (final leader vertex).
    let Some(&head) = leader_points_mm.last() else {
        return Err(DrawError::InvalidSheet(
            "annotation tag requires at least one leader/head point".to_owned(),
        ));
    };
    let char_count = label.chars().count().max(1) as f64;
    let est_text_w = char_count * text_height_mm * 0.62;
    let pad = text_height_mm * 0.6;
    let box_w = (est_text_w + 2.0 * pad).max(text_height_mm * 2.4);
    let box_h = text_height_mm + 2.0 * pad;

    match frame {
        TagFrame::Box => {
            let hx = 0.5 * box_w;
            let hy = 0.5 * box_h;
            out.push(SheetPrimitive::Polygon {
                rings: vec![vec![
                    [head[0] - hx, head[1] - hy],
                    [head[0] + hx, head[1] - hy],
                    [head[0] + hx, head[1] + hy],
                    [head[0] - hx, head[1] + hy],
                ]],
                layer,
                fill: false,
            });
        }
        TagFrame::Circle => {
            let radius = (0.5 * est_text_w).hypot(0.5 * text_height_mm) + pad * 0.6;
            out.push(SheetPrimitive::Circle {
                center: head,
                radius: radius.max(text_height_mm * 1.2),
                layer,
            });
        }
        TagFrame::Hexagon => {
            let radius =
                ((0.5 * box_w).max(0.5 * box_h / (PI / 3.0).sin())).max(text_height_mm * 1.4);
            let mut ring = Vec::with_capacity(6);
            for i in 0..6 {
                let ang = (i as f64) * (PI / 3.0);
                let (s, c) = ang.sin_cos();
                ring.push([head[0] + radius * c, head[1] + radius * s]);
            }
            out.push(SheetPrimitive::Polygon {
                rings: vec![ring],
                layer,
                fill: false,
            });
        }
        TagFrame::None => {}
    }

    // 4. Centered label text inside the tag head.
    if !label.is_empty() {
        out.push(SheetPrimitive::Text {
            pos: [head[0], head[1] - 0.35 * text_height_mm],
            height_mm: text_height_mm,
            content: label.to_owned(),
            layer,
            align: TextAlign::Center,
        });
    }

    Ok(out)
}

fn collect_json_vars(
    map: &serde_json::Map<String, serde_json::Value>,
    vars: &mut BTreeMap<String, String>,
) {
    for (k, v) in map {
        match v {
            serde_json::Value::String(s) => {
                vars.insert(k.clone(), s.clone());
            }
            serde_json::Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    vars.insert(k.clone(), i.to_string());
                } else if let Some(f) = n.as_f64() {
                    vars.insert(k.clone(), fmt_clean_f64(f));
                }
            }
            serde_json::Value::Bool(b) => {
                vars.insert(k.clone(), b.to_string());
            }
            serde_json::Value::Null
            | serde_json::Value::Array(_)
            | serde_json::Value::Object(_) => {}
        }
    }
}

fn fmt_clean_f64(v: f64) -> String {
    let s = format!("{v:.3}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed == "-0" || trimmed.is_empty() {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use aecr_pig::{ContentHash, ElementGuid, NodeId, NodeKind, NodePayload, PigGraph, PigNode};

    use super::{
        ArrowheadStyle, SmartTag, TagFrame, emit_smart_tag, emit_smart_tag_from_pig,
        format_smart_tag_label,
    };
    use crate::error::DrawError;
    use crate::layers::DrawingLayer;
    use crate::paper::SheetPrimitive;

    #[test]
    fn smart_tag_formats_live_pig_properties_and_emits_leader_arrow_and_frames()
    -> Result<(), DrawError> {
        let mut graph = PigGraph::new();
        graph.insert_node(PigNode {
            id: NodeId(7),
            guid: ElementGuid::from_seed(b"door-7"),
            name: "D-101".to_owned(),
            kind: NodeKind::Opening,
            inputs: vec![],
            anchors: vec![],
            payload: NodePayload::CustomJson(serde_json::json!({
                "mark": "D01",
                "parameters": {
                    "width_m": 0.9,
                    "height_m": 2.1,
                    "fire_rating_min": 60
                }
            })),
            content_hash: ContentHash::ZERO,
        })?;

        let node = graph
            .get(NodeId(7))
            .ok_or_else(|| DrawError::InvalidSheet("missing test node".to_owned()))?;
        assert_eq!(
            format_smart_tag_label("{mark} ({width_m}x{height_m}m, {fire_rating_min}m)", node),
            "D01 (0.9x2.1m, 60m)"
        );

        for (frame, arrow) in [
            (TagFrame::Box, ArrowheadStyle::ClosedFilled),
            (TagFrame::Circle, ArrowheadStyle::Open),
            (TagFrame::Hexagon, ArrowheadStyle::Dot),
            (TagFrame::None, ArrowheadStyle::Tick),
        ] {
            let tag = SmartTag {
                node_id: NodeId(7),
                leader_points_mm: vec![[50.0, 50.0], [65.0, 65.0], [80.0, 65.0]],
                arrowhead: arrow,
                arrowhead_size_mm: 3.0,
                frame,
                format_template: "{mark}".to_owned(),
                text_height_mm: 2.5,
                layer: DrawingLayer::AnnoText,
            };
            let prims = emit_smart_tag_from_pig(&tag, &graph)?;
            assert!(prims.iter().any(|p| matches!(
                p,
                SheetPrimitive::Text { content, .. } if content == "D01"
            )));
            match frame {
                TagFrame::Box => {
                    assert!(prims.iter().any(|p| matches!(
                        p,
                        SheetPrimitive::Polygon { rings, fill: false, .. } if rings[0].len() == 4
                    )));
                }
                TagFrame::Circle => {
                    assert!(prims.iter().any(|p| matches!(
                        p,
                        SheetPrimitive::Circle { center, .. } if (center[0] - 80.0).abs() < 1e-9
                    )));
                }
                TagFrame::Hexagon => {
                    assert!(prims.iter().any(|p| matches!(
                        p,
                        SheetPrimitive::Polygon { rings, fill: false, .. } if rings[0].len() == 6
                    )));
                }
                TagFrame::None => {}
            }
        }

        // Missing PIG node errors cleanly.
        let missing_tag = SmartTag {
            node_id: NodeId(999),
            leader_points_mm: vec![[10.0, 10.0]],
            arrowhead: ArrowheadStyle::None,
            arrowhead_size_mm: 0.0,
            frame: TagFrame::Box,
            format_template: "{name}".to_owned(),
            text_height_mm: 2.5,
            layer: DrawingLayer::AnnoText,
        };
        assert!(emit_smart_tag_from_pig(&missing_tag, &graph).is_err());

        // Direct emit without PIG still works with literal label.
        let direct = emit_smart_tag(&missing_tag, Some("STATIC"))?;
        assert!(direct.iter().any(|p| matches!(
            p,
            SheetPrimitive::Text { content, .. } if content == "STATIC"
        )));
        Ok(())
    }
}
