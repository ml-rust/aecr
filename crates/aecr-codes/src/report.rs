//! Compliance findings, severity summary, deterministic sorting, and PIG verification bridge.

use aecr_pig::{ElementGuid, NodeId, VerificationState};
use serde::{Deserialize, Serialize};

use crate::error::CodeError;
use crate::jurisdiction::{AuthorityId, ClauseCitation, JurisdictionId};

/// Statutory compliance evaluation outcome for a single rule or building element check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Severity {
    /// Measured parameter satisfies the governing statutory requirement.
    Pass,
    /// Measured parameter violates a mandatory statutory threshold.
    Fail,
    /// Non-blocking statutory advisory or edge-condition warning.
    Warning,
    /// Discretionary local-authority or qualified-person manual review required.
    ManualReview,
}

impl Severity {
    /// Maps a boolean compliance outcome to [`Severity::Pass`] or [`Severity::Fail`].
    pub const fn from_pass(passed: bool) -> Self {
        if passed {
            return Self::Pass;
        }
        Self::Fail
    }

    /// Returns the deterministic sort rank (`Fail` first, `Pass` last).
    pub const fn rank(self) -> u8 {
        match self {
            Self::Fail => 0,
            Self::Warning => 1,
            Self::ManualReview => 2,
            Self::Pass => 3,
        }
    }
}

/// Individual cited compliance finding tied to a building element or building-wide rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComplianceFinding {
    /// Stable machine-readable rule identifier (for example, `"FIRE_DRY_RISER"`).
    pub rule_id: String,
    /// Compliance evaluation severity outcome.
    pub severity: Severity,
    /// Exact governing statutory clause citation.
    pub citation: ClauseCitation,
    /// Optional human-readable building element identifier (`None` for building-wide rules).
    pub element_id: Option<String>,
    /// Optional Parametric Intent Graph node identifier for 1:1 traceability.
    pub node_id: Option<NodeId>,
    /// Optional 22-character IFC GlobalId for 1:1 BIM traceability.
    pub global_id: Option<ElementGuid>,
    /// Formatted measured value from the building model.
    pub measured: String,
    /// Formatted statutory requirement threshold.
    pub required: String,
    /// Human-readable compliance explanation or action message.
    pub message: String,
}

/// Aggregated counts across all [`ComplianceFinding`] items in a [`ComplianceReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ComplianceSummary {
    /// Total number of evaluated findings.
    pub total: usize,
    /// Count of findings with [`Severity::Pass`].
    pub passed: usize,
    /// Count of findings with [`Severity::Fail`].
    pub failed: usize,
    /// Count of findings with [`Severity::Warning`].
    pub warnings: usize,
    /// Count of findings with [`Severity::ManualReview`].
    pub manual_review: usize,
}

impl ComplianceSummary {
    /// Computes aggregate counts across `findings`.
    pub fn from_findings(findings: &[ComplianceFinding]) -> Self {
        let mut summary = Self {
            total: findings.len(),
            passed: 0,
            failed: 0,
            warnings: 0,
            manual_review: 0,
        };
        for finding in findings {
            match finding.severity {
                Severity::Pass => summary.passed += 1,
                Severity::Fail => summary.failed += 1,
                Severity::Warning => summary.warnings += 1,
                Severity::ManualReview => summary.manual_review += 1,
            }
        }
        summary
    }
}

/// Complete deterministic statutory compliance report for a building submission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComplianceReport {
    /// Project or building submission name.
    pub project_name: String,
    /// Statutory jurisdiction identifier applied during evaluation.
    pub jurisdiction: JurisdictionId,
    /// Local authority overlay identifier applied during evaluation.
    pub local_authority: AuthorityId,
    /// Aggregated compliance finding counts.
    pub summary: ComplianceSummary,
    /// Deterministically ordered compliance findings.
    pub findings: Vec<ComplianceFinding>,
}

impl ComplianceReport {
    /// Creates a [`ComplianceReport`], sorting `findings` and computing `summary`.
    pub fn new(
        project_name: impl Into<String>,
        jurisdiction: JurisdictionId,
        local_authority: AuthorityId,
        findings: Vec<ComplianceFinding>,
    ) -> Self {
        let mut report = Self {
            project_name: project_name.into(),
            jurisdiction,
            local_authority,
            summary: ComplianceSummary::default(),
            findings,
        };
        report.sort_findings();
        report.recompute_summary();
        report
    }

    /// Sorts `findings` deterministically by
    /// `(severity_rank, statute, clause, rule_id, element_id)`.
    pub fn sort_findings(&mut self) {
        self.findings
            .sort_by(|a, b| finding_sort_key(a).cmp(&finding_sort_key(b)));
    }

    /// Recomputes `summary` counts from `findings`.
    pub fn recompute_summary(&mut self) {
        self.summary = ComplianceSummary::from_findings(&self.findings);
    }

    /// Maps the report outcome to a PIG [`VerificationState`].
    ///
    /// Returns [`VerificationState::FreshFail`] when `summary.failed > 0`, otherwise
    /// [`VerificationState::FreshPass`].
    pub const fn verification_state(&self) -> VerificationState {
        if self.summary.failed > 0 {
            VerificationState::FreshFail
        } else {
            VerificationState::FreshPass
        }
    }

    /// Serializes the report as pretty-printed JSON.
    pub fn to_json(&self) -> Result<String, CodeError> {
        serde_json::to_string_pretty(self).map_err(CodeError::from)
    }

    /// Deserializes a [`ComplianceReport`] from JSON.
    pub fn from_json(raw: &str) -> Result<Self, CodeError> {
        serde_json::from_str(raw).map_err(CodeError::from)
    }
}

fn finding_sort_key(f: &ComplianceFinding) -> (u8, &str, &str, &str, Option<&str>) {
    (
        f.severity.rank(),
        f.citation.statute.as_str(),
        f.citation.clause.as_str(),
        f.rule_id.as_str(),
        f.element_id.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use aecr_pig::{ElementGuid, NodeId, VerificationState};

    use super::{ComplianceFinding, ComplianceReport, Severity};
    use crate::error::CodeError;
    use crate::jurisdiction::{AuthorityId, ClauseCitation, JurisdictionId};

    fn sample_finding(
        rule_id: &str,
        severity: Severity,
        statute: &str,
        clause: &str,
        element_id: Option<&str>,
    ) -> ComplianceFinding {
        ComplianceFinding {
            rule_id: rule_id.to_owned(),
            severity,
            citation: ClauseCitation::new(statute, clause, "ISO 21542:2021"),
            element_id: element_id.map(str::to_owned),
            node_id: Some(NodeId(7)),
            global_id: Some(ElementGuid::from_seed(b"sample-element")),
            measured: "measured".to_owned(),
            required: "required".to_owned(),
            message: "message".to_owned(),
        }
    }

    #[test]
    fn report_ordering_verification_state_and_json_roundtrip() -> Result<(), CodeError> {
        let findings = vec![
            sample_finding("R_PASS", Severity::Pass, "ISO 17772", "6.4", Some("RM-2")),
            sample_finding(
                "R_REVIEW",
                Severity::ManualReview,
                "NYC DOB",
                "Local Law 1",
                None,
            ),
            sample_finding("R_FAIL_B", Severity::Fail, "ISO 17772", "5.0", Some("RM-2")),
            sample_finding("R_FAIL_A", Severity::Fail, "ISO 17772", "4.1", Some("RM-1")),
            sample_finding(
                "R_WARN",
                Severity::Warning,
                "ISO 23932",
                "7.0",
                Some("ER-1"),
            ),
        ];

        let mut reversed = findings.clone();
        reversed.reverse();

        let us_ibc = JurisdictionId::new("us-ibc-2024")?;
        let nyc_dob = AuthorityId::new("nyc-dob")?;

        let report_a =
            ComplianceReport::new("Civic Tower", us_ibc.clone(), nyc_dob.clone(), findings);
        let report_b = ComplianceReport::new("Civic Tower", us_ibc, nyc_dob, reversed);

        assert_eq!(report_a, report_b);
        assert_eq!(report_a.summary.total, 5);
        assert_eq!(report_a.summary.failed, 2);
        assert_eq!(report_a.summary.warnings, 1);
        assert_eq!(report_a.summary.manual_review, 1);
        assert_eq!(report_a.summary.passed, 1);
        assert_eq!(report_a.verification_state(), VerificationState::FreshFail);

        let ordered_ids: Vec<&str> = report_a
            .findings
            .iter()
            .map(|f| f.rule_id.as_str())
            .collect();
        assert_eq!(
            ordered_ids,
            vec!["R_FAIL_A", "R_FAIL_B", "R_WARN", "R_REVIEW", "R_PASS"]
        );

        let json = report_a.to_json()?;
        let roundtrip = ComplianceReport::from_json(&json)?;
        assert_eq!(roundtrip, report_a);

        let pass_only = ComplianceReport::new(
            "Baseline Annex",
            JurisdictionId::iso_baseline(),
            AuthorityId::default_authority(),
            vec![
                sample_finding(
                    "R_REVIEW",
                    Severity::ManualReview,
                    "ISO 21542",
                    "Cl. 5",
                    None,
                ),
                sample_finding("R_PASS", Severity::Pass, "ISO 17772", "6.4", Some("RM-1")),
            ],
        );
        assert_eq!(pass_only.verification_state(), VerificationState::FreshPass);
        Ok(())
    }
}
