//! Deterministic structured BIM review auditors: verification, clash coordination,
//! statutory code compliance, 2D drawing readiness, and model hygiene with optional
//! `dry_run`-previewable Spatial Diff repair proposals.

use std::collections::BTreeSet;

use aecr::coordination::ClashStatus;
use aecr_codes::Severity as CodeSeverity;
use aecr_pig::{Command, DiagnosticSeverity, NodeKind, NodePayload, VerificationState};
use serde::{Deserialize, Serialize};

use crate::engine::BimSessionEngine;

/// Severity level of an audit finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditSeverity {
    /// Informational observation.
    Info,
    /// Non-blocking engineering or drafting warning.
    Warning,
    /// Blocking engineering or modeling error.
    Error,
    /// Critical safety, structural, or regulatory violation.
    Critical,
}

/// Optional deterministic repair proposal that can be `dry_run`-previewed in Spatial Diff.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RepairProposal {
    /// Short human-readable title for the repair group.
    pub label: String,
    /// Explanation of the automated fix.
    pub description: String,
    /// Ordered PIG commands ready for `SpatialDiffSession::stage_commands`.
    pub commands: Vec<Command>,
}

/// Single structured finding emitted by any deterministic auditor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditFinding {
    /// Severity tier.
    pub severity: AuditSeverity,
    /// Audit domain category (`"verification"`, `"clash"`, `"code"`, `"drawing"`, `"hygiene"`).
    pub category: String,
    /// Stable machine-readable finding code.
    pub code: String,
    /// Concise human-readable description.
    pub message: String,
    /// Optional PIG element ID for viewport jump-to-element navigation.
    pub element_id: Option<u64>,
    /// Optional drawing annotation identifier.
    pub annotation_id: Option<String>,
    /// Entity IDs to highlight in the 3D/2D viewport.
    pub highlighted_entities: Vec<u64>,
    /// Optional `dry_run`-previewable Spatial Diff repair proposal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair_proposal: Option<RepairProposal>,
}

/// Structured report from the 3-tier verification pipeline auditor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerificationReviewReport {
    /// Total checks recorded in the pipeline.
    pub total_checks: usize,
    /// Number of failing checks.
    pub failed_checks: usize,
    /// Structured findings.
    pub findings: Vec<AuditFinding>,
}

/// Structured report from the multi-discipline clash coordination auditor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClashReviewReport {
    /// Total clashes recorded.
    pub total_clashes: usize,
    /// Active/open clash count.
    pub open_clashes: usize,
    /// Structured findings.
    pub findings: Vec<AuditFinding>,
}

/// Structured report from the statutory building-code compliance auditor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodeComplianceReport {
    /// Whether a compliance report was evaluated on the session.
    pub evaluated: bool,
    /// Number of non-compliant code findings.
    pub violation_count: usize,
    /// Structured findings.
    pub findings: Vec<AuditFinding>,
}

/// Structured report from the 2D drawing sheet readiness auditor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DrawingReviewReport {
    /// Number of datum levels present in the graph.
    pub level_count: usize,
    /// Number of structural grid axes present in the graph.
    pub grid_count: usize,
    /// Number of drawable solid/opening elements.
    pub drawable_count: usize,
    /// Structured findings.
    pub findings: Vec<AuditFinding>,
}

/// Structured report from the BIM model hygiene auditor (degenerate solids, orphan openings,
/// duplicate names, missing levels).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BimHygieneReport {
    /// Total nodes inspected.
    pub inspected_nodes: usize,
    /// Structured findings.
    pub findings: Vec<AuditFinding>,
}

/// Unified structured model audit aggregating all 5 deterministic auditors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelAuditReport {
    /// Engine revision at which the audit was executed.
    pub revision: u64,
    /// Total finding count across all auditors.
    pub total_findings: usize,
    /// Verification pipeline review.
    pub verification: VerificationReviewReport,
    /// Clash coordination review.
    pub clashes: ClashReviewReport,
    /// Building-code compliance review.
    pub code_compliance: CodeComplianceReport,
    /// 2D drawing readiness review.
    pub drawing: DrawingReviewReport,
    /// Model hygiene review.
    pub hygiene: BimHygieneReport,
}

/// Audits the 3-tier verification pipeline state.
#[must_use]
pub fn audit_verification(engine: &BimSessionEngine) -> VerificationReviewReport {
    engine.read_world(|w| {
        let mut findings = Vec::new();
        let mut failed_checks = 0usize;
        for (kind, rec) in w.verification.records() {
            if matches!(rec.state, VerificationState::FreshFail) {
                failed_checks += 1;
            }
            for diag in &rec.diagnostics {
                let severity = match diag.severity {
                    DiagnosticSeverity::Info => AuditSeverity::Info,
                    DiagnosticSeverity::Warning => AuditSeverity::Warning,
                    DiagnosticSeverity::Error => AuditSeverity::Error,
                };
                let element_id = diag.node.map(|n| n.0);
                let highlighted_entities = element_id.into_iter().collect();
                findings.push(AuditFinding {
                    severity,
                    category: "verification".to_owned(),
                    code: diag.code.clone(),
                    message: format!("[{kind:?}] {}", diag.message),
                    element_id,
                    annotation_id: None,
                    highlighted_entities,
                    repair_proposal: None,
                });
            }
        }
        VerificationReviewReport {
            total_checks: w.verification.records().len(),
            failed_checks,
            findings,
        }
    })
}

/// Audits active multi-discipline coordination clashes.
#[must_use]
pub fn audit_clashes(engine: &BimSessionEngine) -> ClashReviewReport {
    engine.read_world(|w| {
        let mut findings = Vec::new();
        let mut open_clashes = 0usize;
        for clash in w.clash_session.clashes() {
            let is_open = matches!(clash.status, ClashStatus::Active);
            if is_open {
                open_clashes += 1;
            }
            findings.push(AuditFinding {
                severity: if is_open {
                    AuditSeverity::Error
                } else {
                    AuditSeverity::Info
                },
                category: "clash".to_owned(),
                code: format!("CLASH-{:?}", clash.kind).to_ascii_uppercase(),
                message: format!(
                    "Clash {} ({:?}) at [{:.2}, {:.2}, {:.2}] m",
                    clash.id,
                    clash.status,
                    clash.clash_point[0],
                    clash.clash_point[1],
                    clash.clash_point[2]
                ),
                element_id: None,
                annotation_id: Some(clash.id.clone()),
                highlighted_entities: Vec::new(),
                repair_proposal: None,
            });
        }
        ClashReviewReport {
            total_clashes: w.clash_session.clashes().len(),
            open_clashes,
            findings,
        }
    })
}

/// Audits statutory building-code compliance findings.
#[must_use]
pub fn audit_code_compliance(engine: &BimSessionEngine) -> CodeComplianceReport {
    engine.read_world(|w| match &w.code_report {
        Some(report) => {
            let mut findings = Vec::new();
            let mut violations = 0usize;
            for f in &report.findings {
                let severity = match f.severity {
                    CodeSeverity::Pass => AuditSeverity::Info,
                    CodeSeverity::Warning => AuditSeverity::Warning,
                    CodeSeverity::Fail => {
                        violations += 1;
                        AuditSeverity::Error
                    }
                    CodeSeverity::ManualReview => AuditSeverity::Warning,
                };
                findings.push(AuditFinding {
                    severity,
                    category: "code".to_owned(),
                    code: f.rule_id.clone(),
                    message: f.message.clone(),
                    element_id: f.node_id.map(|n| n.0),
                    annotation_id: Some(f.citation.clause.clone()),
                    highlighted_entities: f.node_id.map(|n| n.0).into_iter().collect(),
                    repair_proposal: None,
                });
            }
            CodeComplianceReport {
                evaluated: true,
                violation_count: violations,
                findings,
            }
        }
        None => CodeComplianceReport {
            evaluated: false,
            violation_count: 0,
            findings: Vec::new(),
        },
    })
}

/// Audits 2D drawing sheet readiness (levels, structural grids, and drawable geometry).
#[must_use]
pub fn audit_drawing_readiness(engine: &BimSessionEngine) -> DrawingReviewReport {
    engine.read_world(|w| {
        let mut level_count = 0usize;
        let mut grid_count = 0usize;
        let mut drawable_count = 0usize;
        let mut findings = Vec::new();

        for node in w.bus.graph().nodes().values() {
            match &node.payload {
                NodePayload::Level { .. } => level_count += 1,
                NodePayload::GridAxis { .. } => grid_count += 1,
                NodePayload::BoxSolid { .. } | NodePayload::CylinderSolid { .. } => {
                    drawable_count += 1;
                }
                _ => {}
            }
        }

        if level_count == 0 {
            findings.push(AuditFinding {
                severity: AuditSeverity::Warning,
                category: "drawing".to_owned(),
                code: "DRAW_NO_LEVELS".to_owned(),
                message: "Model contains no datum Level nodes for floor-plan cut elevations."
                    .to_owned(),
                element_id: None,
                annotation_id: Some("LEVELS".to_owned()),
                highlighted_entities: Vec::new(),
                repair_proposal: None,
            });
        }
        if grid_count == 0 {
            findings.push(AuditFinding {
                severity: AuditSeverity::Warning,
                category: "drawing".to_owned(),
                code: "DRAW_NO_GRIDS".to_owned(),
                message: "Model contains no structural GridAxis datums for sheet dimensioning."
                    .to_owned(),
                element_id: None,
                annotation_id: Some("GRIDS".to_owned()),
                highlighted_entities: Vec::new(),
                repair_proposal: None,
            });
        }
        if drawable_count == 0 {
            findings.push(AuditFinding {
                severity: AuditSeverity::Error,
                category: "drawing".to_owned(),
                code: "DRAW_EMPTY_MODEL".to_owned(),
                message: "Model contains no solid or opening geometry to project onto sheets."
                    .to_owned(),
                element_id: None,
                annotation_id: None,
                highlighted_entities: Vec::new(),
                repair_proposal: None,
            });
        }

        DrawingReviewReport {
            level_count,
            grid_count,
            drawable_count,
            findings,
        }
    })
}

/// Audits BIM graph hygiene (degenerate solids, unhosted openings, duplicate names) and
/// attaches `dry_run`-previewable Spatial Diff repair proposals where deterministic fixes exist.
#[must_use]
pub fn audit_bim_hygiene(engine: &BimSessionEngine) -> BimHygieneReport {
    engine.read_world(|w| {
        let nodes = w.bus.graph().nodes();
        let mut findings = Vec::new();
        let mut seen_names = BTreeSet::new();

        for node in nodes.values() {
            if !seen_names.insert(node.name.as_str()) {
                findings.push(AuditFinding {
                    severity: AuditSeverity::Info,
                    category: "hygiene".to_owned(),
                    code: "HYGIENE_DUPLICATE_NAME".to_owned(),
                    message: format!(
                        "Duplicate element name `{}` on node {}",
                        node.name, node.id.0
                    ),
                    element_id: Some(node.id.0),
                    annotation_id: None,
                    highlighted_entities: vec![node.id.0],
                    repair_proposal: None,
                });
            }

            if matches!(node.kind, NodeKind::Opening) && node.inputs.is_empty() {
                findings.push(AuditFinding {
                    severity: AuditSeverity::Warning,
                    category: "hygiene".to_owned(),
                    code: "HYGIENE_UNHOSTED_OPENING".to_owned(),
                    message: format!(
                        "Opening `{}` (node {}) has no host wall/solid input dependency.",
                        node.name, node.id.0
                    ),
                    element_id: Some(node.id.0),
                    annotation_id: None,
                    highlighted_entities: vec![node.id.0],
                    repair_proposal: Some(RepairProposal {
                        label: format!("Remove orphan opening {}", node.name),
                        description:
                            "Removes unhosted opening node so it can be re-placed on a valid wall."
                                .to_owned(),
                        commands: vec![Command::RemoveNode { id: node.id }],
                    }),
                });
            }

            if let NodePayload::BoxSolid { origin, size } = node.payload
                && size.iter().any(|&d| !d.is_finite() || d.abs() < 1e-4)
            {
                let mut repaired = node.clone();
                repaired.payload = NodePayload::BoxSolid {
                    origin,
                    size: [
                        size[0].abs().max(0.10),
                        size[1].abs().max(0.10),
                        size[2].abs().max(0.10),
                    ],
                };
                findings.push(AuditFinding {
                    severity: AuditSeverity::Error,
                    category: "hygiene".to_owned(),
                    code: "HYGIENE_DEGENERATE_SOLID".to_owned(),
                    message: format!(
                        "BoxSolid `{}` (node {}) has a near-zero dimension {:?}.",
                        node.name, node.id.0, size
                    ),
                    element_id: Some(node.id.0),
                    annotation_id: None,
                    highlighted_entities: vec![node.id.0],
                    repair_proposal: Some(RepairProposal {
                        label: format!("Clamp degenerate solid {}", node.name),
                        description:
                            "Clamps near-zero box dimensions to a minimum 0.10 m thickness."
                                .to_owned(),
                        commands: vec![Command::UpsertNode { node: repaired }],
                    }),
                });
            }
        }

        BimHygieneReport {
            inspected_nodes: nodes.len(),
            findings,
        }
    })
}

/// Runs all 5 deterministic auditors and returns an aggregated [`ModelAuditReport`].
#[must_use]
pub fn run_full_model_audit(engine: &BimSessionEngine) -> ModelAuditReport {
    let revision = engine.revision();
    let verification = audit_verification(engine);
    let clashes = audit_clashes(engine);
    let code_compliance = audit_code_compliance(engine);
    let drawing = audit_drawing_readiness(engine);
    let hygiene = audit_bim_hygiene(engine);
    let total_findings = verification.findings.len()
        + clashes.findings.len()
        + code_compliance.findings.len()
        + drawing.findings.len()
        + hygiene.findings.len();
    ModelAuditReport {
        revision,
        total_findings,
        verification,
        clashes,
        code_compliance,
        drawing,
        hygiene,
    }
}
