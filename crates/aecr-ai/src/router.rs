//! Bounded read-only MCP tool dispatch and non-mutating proposal staging router.

use std::collections::BTreeMap;

use aecr_codes::{CodeError, JurisdictionId, PurposeGroup, StatutoryRulePack};
use aecr_cost::{CostError, RateBook, RegionCode, format_minor_units};
use aecr_pig::{
    Command, CommandBus, NodePayload, PigNode, VerificationPipeline, VerificationState,
    VerificationTier,
};
use serde_json::{Value, json};

use crate::error::AiError;
use crate::schema::{AiToolCall, MAX_QUERY_LIMIT, validate_bbox};
use crate::staging::SpatialDiffSession;

/// Read-only runtime context supplied to [`McpRouter`] for query dispatch and dry-run staging.
#[derive(Debug, Clone, Copy)]
pub struct McpContext<'a> {
    /// Authoritative Command Bus owning the current Parametric Intent Graph.
    pub bus: &'a CommandBus,
    /// Three-tier deterministic verification pipeline tracking check state and diagnostics.
    pub pipeline: &'a VerificationPipeline,
    /// Versioned rate book used for cost queries and staged diff estimates.
    pub rate_book: &'a RateBook,
    /// Active region code for regional rate scaling.
    pub region: &'a RegionCode,
}

impl<'a> McpContext<'a> {
    /// Constructs a new [`McpContext`] from borrowed graph, verification, and cost references.
    pub const fn new(
        bus: &'a CommandBus,
        pipeline: &'a VerificationPipeline,
        rate_book: &'a RateBook,
        region: &'a RegionCode,
    ) -> Self {
        Self {
            bus,
            pipeline,
            rate_book,
            region,
        }
    }
}

/// Deterministic MCP router separating bounded read queries from staged mutation proposals.
#[derive(Debug, Clone, Copy, Default)]
pub struct McpRouter;

impl McpRouter {
    /// Creates a new [`McpRouter`].
    #[inline]
    pub const fn new() -> Self {
        Self
    }

    /// Executes a read-only [`AiToolCall`] against `ctx` and returns structured JSON.
    ///
    /// Enforces [`MAX_QUERY_LIMIT`] on all node queries and rejects any mutating proposal tool
    /// with [`AiError::MutatingToolNotAllowedInRead`].
    pub fn dispatch_read(&self, call: &AiToolCall, ctx: &McpContext<'_>) -> Result<Value, AiError> {
        match call {
            AiToolCall::QueryByBbox { min, max, limit } => {
                validate_bbox(*min, *max)?;
                let (nodes, total_matched, limit_applied) = collect_bounded_nodes(
                    ctx.bus
                        .graph()
                        .nodes()
                        .values()
                        .filter(|node| node_intersects_bbox(node, *min, *max)),
                    *limit,
                )?;
                let returned = nodes.len();
                Ok(json!({
                    "tool": "query_by_bbox",
                    "min": min,
                    "max": max,
                    "limit_applied": limit_applied,
                    "total_matched": total_matched,
                    "returned": returned,
                    "truncated": total_matched > returned,
                    "nodes": nodes,
                }))
            }
            AiToolCall::QueryByKind { kind, limit } => {
                let (nodes, total_matched, limit_applied) = collect_bounded_nodes(
                    ctx.bus
                        .graph()
                        .nodes()
                        .values()
                        .filter(|node| node.kind == *kind),
                    *limit,
                )?;
                let returned = nodes.len();
                Ok(json!({
                    "tool": "query_by_kind",
                    "kind": kind,
                    "limit_applied": limit_applied,
                    "total_matched": total_matched,
                    "returned": returned,
                    "truncated": total_matched > returned,
                    "nodes": nodes,
                }))
            }
            AiToolCall::GetFailingVerifications { tier } => {
                handle_failing_verifications(*tier, ctx.pipeline)
            }
            AiToolCall::QueryCostRate { rate_code, region } => {
                handle_query_cost_rate(rate_code, region, ctx.rate_book)
            }
            AiToolCall::QueryCodeThresholds {
                jurisdiction,
                purpose_group,
            } => handle_query_code_thresholds(jurisdiction, *purpose_group),
            AiToolCall::ProposeCommands { .. }
            | AiToolCall::ProposeRehostOrphan { .. }
            | AiToolCall::ProposeConflictResolution { .. } => Err(
                AiError::MutatingToolNotAllowedInRead(call.tool_name().to_owned()),
            ),
        }
    }

    /// Translates a mutation proposal [`AiToolCall`] into PIG commands and stages a dry-run diff.
    ///
    /// Rejects read-only tools with [`AiError::ReadToolNotAllowedInStage`] and never mutates the
    /// live `ctx.bus`.
    pub fn stage_proposal(
        &self,
        call: AiToolCall,
        session: &mut SpatialDiffSession,
        ctx: &McpContext<'_>,
    ) -> Result<u64, AiError> {
        let tool_name = call.tool_name();
        let (label, commands) = match call {
            AiToolCall::ProposeCommands {
                group_label,
                commands,
            } => {
                if group_label.trim().is_empty() {
                    return Err(AiError::InvalidToolCall(
                        "group_label must not be empty".to_owned(),
                    ));
                }
                (group_label, commands)
            }
            AiToolCall::ProposeRehostOrphan {
                id,
                anchor_index,
                new_anchor,
            } => (
                format!("rehost-orphan-{id}-anchor-{anchor_index}"),
                vec![Command::RehostOrphan {
                    id,
                    anchor_index,
                    new_anchor,
                }],
            ),
            AiToolCall::ProposeConflictResolution { id, resolution } => (
                format!("resolve-conflict-{id}-{resolution:?}"),
                vec![Command::ResolveConstraintConflict { id, resolution }],
            ),
            AiToolCall::QueryByBbox { .. }
            | AiToolCall::QueryByKind { .. }
            | AiToolCall::GetFailingVerifications { .. }
            | AiToolCall::QueryCostRate { .. }
            | AiToolCall::QueryCodeThresholds { .. } => {
                return Err(AiError::ReadToolNotAllowedInStage(tool_name.to_owned()));
            }
        };

        let group = session.stage_commands(
            label,
            commands,
            ctx.bus,
            Some(ctx.rate_book),
            Some(ctx.region),
        )?;
        Ok(group.id)
    }
}

fn collect_bounded_nodes<'a>(
    nodes: impl Iterator<Item = &'a PigNode>,
    limit: usize,
) -> Result<(Vec<Value>, usize, usize), AiError> {
    let limit_applied = limit.min(MAX_QUERY_LIMIT);
    let mut total_matched = 0_usize;
    let mut out = Vec::with_capacity(limit_applied);
    for node in nodes {
        total_matched += 1;
        if out.len() < limit_applied {
            out.push(serde_json::to_value(node)?);
        }
    }
    Ok((out, total_matched, limit_applied))
}

fn handle_failing_verifications(
    tier: Option<VerificationTier>,
    pipeline: &VerificationPipeline,
) -> Result<Value, AiError> {
    let mut failing = Vec::new();
    for rec in pipeline.records().values() {
        if rec.state == VerificationState::FreshFail && tier.is_none_or(|target| rec.tier == target)
        {
            failing.push(serde_json::to_value(rec)?);
        }
    }
    Ok(json!({
        "tool": "get_failing_verifications",
        "tier": tier,
        "count": failing.len(),
        "failing_checks": failing,
    }))
}

fn handle_query_cost_rate(
    rate_code: &str,
    region: &RegionCode,
    rate_book: &RateBook,
) -> Result<Value, AiError> {
    if rate_code.trim().is_empty() {
        return Err(AiError::InvalidToolCall(
            "rate_code must not be empty".to_owned(),
        ));
    }
    let item = rate_book
        .get(rate_code)
        .ok_or_else(|| CostError::UnknownRateCode {
            code: rate_code.to_owned(),
        })?;
    let normalized_region = RegionCode::new(region.as_str())?;
    let factor_bps = rate_book.region_factor_bps(&normalized_region)?;
    let rate_minor = rate_book.rate_minor_for(rate_code, &normalized_region)?;
    let formatted = format_minor_units(rate_minor, &rate_book.currency);

    Ok(json!({
        "tool": "query_cost_rate",
        "pack_id": rate_book.pack_id,
        "edition": rate_book.edition,
        "currency": rate_book.currency,
        "region": normalized_region,
        "region_factor_bps": factor_bps,
        "rate_code": item.code,
        "standard": item.standard,
        "section": item.section,
        "description": item.description,
        "unit": item.unit,
        "base_rate_minor": item.base_rate_minor,
        "rate_minor": rate_minor,
        "formatted": formatted,
        "citation": item.citation,
    }))
}

fn lookup_purpose_rule<'a, T>(
    rules: &'a BTreeMap<PurposeGroup, T>,
    rule_name: &str,
    purpose_group: PurposeGroup,
    jurisdiction: &JurisdictionId,
) -> Result<&'a T, CodeError> {
    rules.get(&purpose_group).ok_or_else(|| {
        CodeError::RuleEvalError(format!(
            "missing {rule_name} rule for {purpose_group:?} in {jurisdiction}"
        ))
    })
}

fn handle_query_code_thresholds(
    jurisdiction: &JurisdictionId,
    purpose_group: PurposeGroup,
) -> Result<Value, AiError> {
    jurisdiction.validate()?;
    let pack = StatutoryRulePack::builtin(jurisdiction.as_str())?;
    let travel_distance = lookup_purpose_rule(
        &pack.fire_safety.travel_distances,
        "travel distance",
        purpose_group,
        jurisdiction,
    )?;
    let compartment = lookup_purpose_rule(
        &pack.fire_safety.compartments,
        "compartment",
        purpose_group,
        jurisdiction,
    )?;
    let staircase = lookup_purpose_rule(
        &pack.fire_safety.staircases,
        "staircase",
        purpose_group,
        jurisdiction,
    )?;
    let min_ceiling_height_mm = *lookup_purpose_rule(
        &pack.statutory_habitable.min_ceiling_height_mm_by_purpose,
        "ceiling height",
        purpose_group,
        jurisdiction,
    )?;

    Ok(json!({
        "tool": "query_code_thresholds",
        "jurisdiction": pack.jurisdiction,
        "pack_name": pack.pack_name,
        "purpose_group": purpose_group,
        "schedule_code": purpose_group.schedule_code(),
        "fire_safety": {
            "travel_distance_citation": pack.fire_safety.travel_distance_citation,
            "travel_distance": travel_distance,
            "compartment_citation": pack.fire_safety.compartment_citation,
            "compartment": compartment,
            "staircase_citation": pack.fire_safety.staircase_citation,
            "staircase": staircase,
            "fire_lift": pack.fire_safety.fire_lift,
            "dry_riser": pack.fire_safety.dry_riser,
            "wet_riser": pack.fire_safety.wet_riser,
        },
        "accessibility": pack.accessibility,
        "habitable": {
            "lighting_citation": pack.statutory_habitable.lighting_citation,
            "min_natural_lighting_percent": pack.statutory_habitable.min_natural_lighting_percent,
            "ventilation_citation": pack.statutory_habitable.ventilation_citation,
            "min_natural_ventilation_percent": pack.statutory_habitable.min_natural_ventilation_percent,
            "ceiling_height_citation": pack.statutory_habitable.ceiling_height_citation,
            "min_ceiling_height_mm": min_ceiling_height_mm,
        }
    }))
}

fn node_intersects_bbox(node: &PigNode, q_min: [f64; 3], q_max: [f64; 3]) -> bool {
    match &node.payload {
        NodePayload::BoxSolid { origin, size } => {
            let b_min = [
                origin[0].min(origin[0] + size[0]),
                origin[1].min(origin[1] + size[1]),
                origin[2].min(origin[2] + size[2]),
            ];
            let b_max = [
                origin[0].max(origin[0] + size[0]),
                origin[1].max(origin[1] + size[1]),
                origin[2].max(origin[2] + size[2]),
            ];
            aabb_intersects(b_min, b_max, q_min, q_max)
        }
        NodePayload::CylinderSolid {
            origin,
            axis,
            radius,
            height,
        } => cylinder_intersects_bbox(*origin, *axis, *radius, *height, q_min, q_max),
        NodePayload::GridAxis { start, end, .. } => {
            segment_2d_intersects_rect(*start, *end, q_min, q_max)
        }
        NodePayload::DatumPlane { origin, normal } => {
            plane_intersects_bbox(*origin, *normal, q_min, q_max)
        }
        NodePayload::Level { .. }
        | NodePayload::ScalarParam { .. }
        | NodePayload::Placement { .. }
        | NodePayload::CustomJson(_)
        | NodePayload::CustomMsgPack(_) => false,
    }
}

fn aabb_intersects(a_min: [f64; 3], a_max: [f64; 3], b_min: [f64; 3], b_max: [f64; 3]) -> bool {
    a_min[0] <= b_max[0]
        && a_max[0] >= b_min[0]
        && a_min[1] <= b_max[1]
        && a_max[1] >= b_min[1]
        && a_min[2] <= b_max[2]
        && a_max[2] >= b_min[2]
}

fn cylinder_intersects_bbox(
    origin: [f64; 3],
    axis: [f64; 3],
    radius: f64,
    height: f64,
    q_min: [f64; 3],
    q_max: [f64; 3],
) -> bool {
    let len_sq = axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2];
    if !len_sq.is_finite() || len_sq <= 1e-24 || !radius.is_finite() || !height.is_finite() {
        return false;
    }
    let len = len_sq.sqrt();
    let ux = axis[0] / len;
    let uy = axis[1] / len;
    let uz = axis[2] / len;
    let r = radius.abs();

    let p1 = [
        origin[0] + ux * height,
        origin[1] + uy * height,
        origin[2] + uz * height,
    ];
    let ex = r * (1.0 - ux * ux).max(0.0).sqrt();
    let ey = r * (1.0 - uy * uy).max(0.0).sqrt();
    let ez = r * (1.0 - uz * uz).max(0.0).sqrt();

    let c_min = [
        origin[0].min(p1[0]) - ex,
        origin[1].min(p1[1]) - ey,
        origin[2].min(p1[2]) - ez,
    ];
    let c_max = [
        origin[0].max(p1[0]) + ex,
        origin[1].max(p1[1]) + ey,
        origin[2].max(p1[2]) + ez,
    ];
    aabb_intersects(c_min, c_max, q_min, q_max)
}

fn segment_2d_intersects_rect(
    start: [f64; 2],
    end: [f64; 2],
    q_min: [f64; 3],
    q_max: [f64; 3],
) -> bool {
    let dx = end[0] - start[0];
    let dy = end[1] - start[1];
    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;

    let edges = [
        (-dx, start[0] - q_min[0]),
        (dx, q_max[0] - start[0]),
        (-dy, start[1] - q_min[1]),
        (dy, q_max[1] - start[1]),
    ];

    for (p, q) in edges {
        if p.abs() <= 1e-15 {
            if q < 0.0 {
                return false;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return false;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    return false;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }
    t0 <= t1
}

fn plane_intersects_bbox(
    origin: [f64; 3],
    normal: [f64; 3],
    q_min: [f64; 3],
    q_max: [f64; 3],
) -> bool {
    let n_sq = normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2];
    if !n_sq.is_finite() || n_sq <= 1e-24 {
        return origin[0] >= q_min[0]
            && origin[0] <= q_max[0]
            && origin[1] >= q_min[1]
            && origin[1] <= q_max[1]
            && origin[2] >= q_min[2]
            && origin[2] <= q_max[2];
    }
    let mut min_d = 0.0_f64;
    let mut max_d = 0.0_f64;
    for ((&n_i, &o_i), (&lo_i, &hi_i)) in normal
        .iter()
        .zip(origin.iter())
        .zip(q_min.iter().zip(q_max.iter()))
    {
        let d_lo = lo_i - o_i;
        let d_hi = hi_i - o_i;
        if n_i >= 0.0 {
            min_d += n_i * d_lo;
            max_d += n_i * d_hi;
        } else {
            min_d += n_i * d_hi;
            max_d += n_i * d_lo;
        }
    }
    min_d <= 0.0 && max_d >= 0.0
}

#[cfg(test)]
mod tests {
    use aecr_codes::{CodeError, JurisdictionId, PurposeGroup};
    use aecr_cost::{CostError, CurrencyCode, RateBook, RegionCode};
    use aecr_pig::{
        ActorId, CheckKind, Command, CommandBus, ConflictResolution, ContentHash, DatumAnchor,
        Diagnostic, DiagnosticSeverity, ElementGuid, NodeId, NodeKind, NodePayload, PigNode,
        RevisionId, VerificationPipeline, VerificationTier,
    };

    use super::{McpContext, McpRouter};
    use crate::error::AiError;
    use crate::schema::{AiToolCall, MAX_QUERY_LIMIT};
    use crate::staging::SpatialDiffSession;

    fn make_node(
        id: u64,
        kind: NodeKind,
        payload: NodePayload,
        anchors: Vec<DatumAnchor>,
    ) -> PigNode {
        PigNode {
            id: NodeId(id),
            guid: ElementGuid::from_seed(&id.to_le_bytes()),
            name: format!("node-{id}"),
            kind,
            inputs: Vec::new(),
            anchors,
            payload,
            content_hash: ContentHash::ZERO,
        }
    }

    #[test]
    fn query_by_bbox_filters_spatial_extents_and_caps_at_max_limit() -> Result<(), AiError> {
        let mut bus = CommandBus::new();
        let mut commands = Vec::new();
        for idx in 1..=80_u64 {
            let x = (idx % 8) as f64;
            commands.push(Command::UpsertNode {
                node: make_node(
                    idx,
                    NodeKind::SolidFeature,
                    NodePayload::BoxSolid {
                        origin: [x, 1.0, 0.0],
                        size: [0.5, 0.5, 1.0],
                    },
                    Vec::new(),
                ),
            });
        }
        // Out-of-bounds spatial nodes across BoxSolid, CylinderSolid, GridAxis, and DatumPlane.
        commands.push(Command::UpsertNode {
            node: make_node(
                101,
                NodeKind::SolidFeature,
                NodePayload::BoxSolid {
                    origin: [50.0, 50.0, 0.0],
                    size: [2.0, 2.0, 2.0],
                },
                Vec::new(),
            ),
        });
        commands.push(Command::UpsertNode {
            node: make_node(
                102,
                NodeKind::SolidFeature,
                NodePayload::CylinderSolid {
                    origin: [60.0, 60.0, 0.0],
                    axis: [0.0, 0.0, 1.0],
                    radius: 0.4,
                    height: 3.0,
                },
                Vec::new(),
            ),
        });
        commands.push(Command::UpsertNode {
            node: make_node(
                103,
                NodeKind::Datum,
                NodePayload::GridAxis {
                    start: [50.0, 50.0],
                    end: [60.0, 50.0],
                    label: "Z".to_owned(),
                },
                Vec::new(),
            ),
        });
        commands.push(Command::UpsertNode {
            node: make_node(
                104,
                NodeKind::Datum,
                NodePayload::DatumPlane {
                    origin: [0.0, 0.0, 40.0],
                    normal: [0.0, 0.0, 1.0],
                },
                Vec::new(),
            ),
        });
        // In-bounds CylinderSolid, GridAxis, and DatumPlane at [20..25] window.
        commands.push(Command::UpsertNode {
            node: make_node(
                201,
                NodeKind::SolidFeature,
                NodePayload::CylinderSolid {
                    origin: [22.0, 22.0, 0.0],
                    axis: [0.0, 0.0, 1.0],
                    radius: 0.3,
                    height: 3.0,
                },
                Vec::new(),
            ),
        });
        commands.push(Command::UpsertNode {
            node: make_node(
                202,
                NodeKind::Datum,
                NodePayload::GridAxis {
                    start: [20.0, 22.0],
                    end: [25.0, 22.0],
                    label: "A".to_owned(),
                },
                Vec::new(),
            ),
        });
        commands.push(Command::UpsertNode {
            node: make_node(
                203,
                NodeKind::Datum,
                NodePayload::DatumPlane {
                    origin: [0.0, 0.0, 2.5],
                    normal: [0.0, 0.0, 1.0],
                },
                Vec::new(),
            ),
        });

        let _ = bus.apply_batch(ActorId::new("setup"), 10, commands)?;

        let pipeline = VerificationPipeline::new();
        let rate_book = RateBook::builtin_pack("iso/generic")?;
        let region = RegionCode::default();
        let ctx = McpContext::new(&bus, &pipeline, &rate_book, &region);
        let router = McpRouter::new();

        // Requesting limit 200 over 80 matching boxes must cap at MAX_QUERY_LIMIT (50).
        let res = router.dispatch_read(
            &AiToolCall::QueryByBbox {
                min: [0.0, 0.0, 0.0],
                max: [10.0, 5.0, 2.0],
                limit: 200,
            },
            &ctx,
        )?;
        assert_eq!(
            res.get("limit_applied").and_then(|v| v.as_u64()),
            Some(MAX_QUERY_LIMIT as u64)
        );
        assert_eq!(res.get("total_matched").and_then(|v| v.as_u64()), Some(80));
        assert_eq!(res.get("returned").and_then(|v| v.as_u64()), Some(50));
        assert_eq!(res.get("truncated").and_then(|v| v.as_bool()), Some(true));
        let returned_nodes = res
            .get("nodes")
            .and_then(|v| v.as_array())
            .ok_or_else(|| AiError::InvalidToolCall("missing nodes array".to_owned()))?;
        assert_eq!(returned_nodes.len(), MAX_QUERY_LIMIT);

        // Querying [20..25, 20..25, 2..3] returns CylinderSolid (201), GridAxis (202), DatumPlane (203).
        let spatial = router.dispatch_read(
            &AiToolCall::QueryByBbox {
                min: [20.0, 20.0, 2.0],
                max: [25.0, 25.0, 3.0],
                limit: 10,
            },
            &ctx,
        )?;
        let spatial_ids: Vec<u64> = spatial
            .get("nodes")
            .and_then(|v| v.as_array())
            .ok_or_else(|| AiError::InvalidToolCall("missing nodes array".to_owned()))?
            .iter()
            .filter_map(|item| item.get("id").and_then(|v| v.as_u64()))
            .collect();
        assert_eq!(spatial_ids, vec![201, 202, 203]);

        // QueryByKind also enforces MAX_QUERY_LIMIT cap across >50 SolidFeature nodes.
        let by_kind = router.dispatch_read(
            &AiToolCall::QueryByKind {
                kind: NodeKind::SolidFeature,
                limit: 999,
            },
            &ctx,
        )?;
        assert_eq!(by_kind.get("returned").and_then(|v| v.as_u64()), Some(50));
        assert_eq!(
            by_kind.get("truncated").and_then(|v| v.as_bool()),
            Some(true)
        );
        Ok(())
    }

    #[test]
    fn queries_cost_rates_and_divergent_code_thresholds() -> Result<(), AiError> {
        let bus = CommandBus::new();
        let pipeline = VerificationPipeline::new();
        let iso_book = RateBook::builtin_pack("iso/generic")?;
        let default_region = RegionCode::default();
        let iso_ctx = McpContext::new(&bus, &pipeline, &iso_book, &default_region);
        let router = McpRouter::new();

        let iso_rate = router.dispatch_read(
            &AiToolCall::QueryCostRate {
                rate_code: "ISO-CONC-C25".to_owned(),
                region: RegionCode::default(),
            },
            &iso_ctx,
        )?;
        assert_eq!(
            iso_rate.get("rate_minor").and_then(|v| v.as_i64()),
            Some(14_500)
        );
        assert_eq!(
            iso_rate.get("formatted").and_then(|v| v.as_str()),
            Some("145.00")
        );
        assert_eq!(
            iso_rate.get("currency").and_then(|v| v.as_str()),
            Some("USD")
        );
        assert_eq!(
            iso_rate.get("region").and_then(|v| v.as_str()),
            Some("DEFAULT")
        );

        let missing_iso = router.dispatch_read(
            &AiToolCall::QueryCostRate {
                rate_code: "ISO-NON-EXISTENT".to_owned(),
                region: RegionCode::default(),
            },
            &iso_ctx,
        );
        assert!(matches!(
            missing_iso,
            Err(AiError::Cost(CostError::UnknownRateCode { .. }))
        ));

        let my_book = RateBook::builtin_pack("my/jkr-building")?;
        let my_default_region = RegionCode::new("MY-10")?;
        let my_ctx = McpContext::new(&bus, &pipeline, &my_book, &my_default_region);

        let sel = router.dispatch_read(
            &AiToolCall::QueryCostRate {
                rate_code: "JKR-CONC-G25".to_owned(),
                region: RegionCode::new("my-10")?,
            },
            &my_ctx,
        )?;
        assert_eq!(sel.get("rate_minor").and_then(|v| v.as_i64()), Some(34_500));
        assert_eq!(
            sel.get("formatted").and_then(|v| v.as_str()),
            Some("345.00")
        );
        assert_eq!(sel.get("currency").and_then(|v| v.as_str()), Some("MYR"));
        assert_eq!(sel.get("region").and_then(|v| v.as_str()), Some("MY-10"));

        let swk = router.dispatch_read(
            &AiToolCall::QueryCostRate {
                rate_code: "JKR-CONC-G25".to_owned(),
                region: RegionCode::new("MY-13")?,
            },
            &my_ctx,
        )?;
        assert_eq!(swk.get("rate_minor").and_then(|v| v.as_i64()), Some(41_400));
        assert_eq!(
            swk.get("formatted").and_then(|v| v.as_str()),
            Some("414.00")
        );
        assert_eq!(swk.get("currency").and_then(|v| v.as_str()), Some("MYR"));
        assert_eq!(swk.get("region").and_then(|v| v.as_str()), Some("MY-13"));

        let unknown_region = router.dispatch_read(
            &AiToolCall::QueryCostRate {
                rate_code: "JKR-CONC-G25".to_owned(),
                region: RegionCode::new("ZZ-99")?,
            },
            &my_ctx,
        );
        assert!(matches!(
            unknown_region,
            Err(AiError::Cost(CostError::InvalidRatePack { .. }))
        ));

        let iso_code = router.dispatch_read(
            &AiToolCall::QueryCodeThresholds {
                jurisdiction: JurisdictionId::iso_baseline(),
                purpose_group: PurposeGroup::Office,
            },
            &iso_ctx,
        )?;
        let sbo_code = router.dispatch_read(
            &AiToolCall::QueryCodeThresholds {
                jurisdiction: JurisdictionId::new("my-sarawak-sbo")?,
                purpose_group: PurposeGroup::Office,
            },
            &iso_ctx,
        )?;

        assert_eq!(
            iso_code.get("jurisdiction").and_then(|v| v.as_str()),
            Some("iso-baseline")
        );
        assert_eq!(
            sbo_code.get("jurisdiction").and_then(|v| v.as_str()),
            Some("my-sarawak-sbo")
        );
        assert_eq!(
            iso_code
                .pointer("/fire_safety/compartment/max_floor_area_m2")
                .and_then(|v| v.as_f64()),
            Some(4000.0)
        );
        assert_eq!(
            sbo_code
                .pointer("/fire_safety/compartment/max_floor_area_m2")
                .and_then(|v| v.as_f64()),
            Some(3500.0)
        );
        assert_eq!(
            iso_code
                .pointer("/fire_safety/staircase/min_clear_width_mm")
                .and_then(|v| v.as_f64()),
            Some(1100.0)
        );
        assert_eq!(
            sbo_code
                .pointer("/fire_safety/staircase/min_clear_width_mm")
                .and_then(|v| v.as_f64()),
            Some(1050.0)
        );
        assert_eq!(
            iso_code
                .pointer("/habitable/min_ceiling_height_mm")
                .and_then(|v| v.as_f64()),
            Some(2500.0)
        );
        assert_eq!(
            sbo_code
                .pointer("/habitable/min_ceiling_height_mm")
                .and_then(|v| v.as_f64()),
            Some(2750.0)
        );

        let unknown_code = router.dispatch_read(
            &AiToolCall::QueryCodeThresholds {
                jurisdiction: JurisdictionId::new("unknown-pack")?,
                purpose_group: PurposeGroup::Office,
            },
            &iso_ctx,
        );
        assert!(matches!(
            unknown_code,
            Err(AiError::Code(CodeError::UnsupportedJurisdiction(_)))
        ));
        Ok(())
    }

    #[test]
    fn enforces_read_write_separation_and_failing_verification_queries() -> Result<(), AiError> {
        let mut bus = CommandBus::new();
        let _ = bus.apply(
            ActorId::new("author"),
            10,
            Command::UpsertNode {
                node: make_node(
                    1,
                    NodeKind::SolidFeature,
                    NodePayload::BoxSolid {
                        origin: [0.0, 0.0, 0.0],
                        size: [4.0, 0.2, 3.0],
                    },
                    vec![DatumAnchor::LevelDatum {
                        level_id: NodeId(10),
                        elevation_offset_m: 0.0,
                    }],
                ),
            },
        )?;
        let root_before = bus.graph().root_hash();

        let mut pipeline = VerificationPipeline::new();
        pipeline.register_check(CheckKind::BrepRebuild, VerificationTier::Tier1Commit);
        pipeline.register_check(CheckKind::CoarseAabbClash, VerificationTier::Tier0Sync);
        let rev = RevisionId(1);
        assert!(pipeline.record_result(
            CheckKind::BrepRebuild,
            rev,
            rev,
            vec![Diagnostic {
                node: Some(NodeId(1)),
                code: "BREP_NON_MANIFOLD".to_owned(),
                message: "open shell".to_owned(),
                severity: DiagnosticSeverity::Error,
            }],
        ));
        assert!(pipeline.record_result(CheckKind::CoarseAabbClash, rev, rev, Vec::new()));

        let rate_book = RateBook::builtin_pack("iso/generic")?;
        let region = RegionCode::default();
        let ctx = McpContext::new(&bus, &pipeline, &rate_book, &region);
        let router = McpRouter::new();

        let failing = router.dispatch_read(
            &AiToolCall::GetFailingVerifications {
                tier: Some(VerificationTier::Tier1Commit),
            },
            &ctx,
        )?;
        assert_eq!(failing.get("count").and_then(|v| v.as_u64()), Some(1));

        let mutating_calls = [
            AiToolCall::ProposeCommands {
                group_label: "mut".to_owned(),
                commands: vec![Command::RemoveNode { id: NodeId(1) }],
            },
            AiToolCall::ProposeRehostOrphan {
                id: NodeId(1),
                anchor_index: 0,
                new_anchor: DatumAnchor::LevelDatum {
                    level_id: NodeId(20),
                    elevation_offset_m: 0.0,
                },
            },
            AiToolCall::ProposeConflictResolution {
                id: NodeId(1),
                resolution: ConflictResolution::RelaxConstraint,
            },
        ];
        for call in mutating_calls {
            let err = router.dispatch_read(&call, &ctx);
            assert!(matches!(err, Err(AiError::MutatingToolNotAllowedInRead(_))));
        }

        // Read-only calls are strictly rejected in stage_proposal.
        let mut session = SpatialDiffSession::new();
        let stage_read = router.stage_proposal(
            AiToolCall::QueryByKind {
                kind: NodeKind::SolidFeature,
                limit: 5,
            },
            &mut session,
            &ctx,
        );
        assert!(matches!(
            stage_read,
            Err(AiError::ReadToolNotAllowedInStage(_))
        ));

        // Proposal staging succeeds without mutating the live bus.
        let gid = router.stage_proposal(
            AiToolCall::ProposeRehostOrphan {
                id: NodeId(1),
                anchor_index: 0,
                new_anchor: DatumAnchor::LevelDatum {
                    level_id: NodeId(20),
                    elevation_offset_m: 0.15,
                },
            },
            &mut session,
            &ctx,
        )?;
        assert_eq!(gid, 1);
        assert_eq!(bus.graph().root_hash(), root_before);
        assert_eq!(session.groups().len(), 1);
        assert_eq!(session.groups()[0].estimated_cost_delta_minor, Some(0));
        assert_eq!(session.groups()[0].currency, Some(CurrencyCode::usd()));
        Ok(())
    }
}
