//! Deterministic statutory rule evaluator across Malaysian building jurisdictions.

pub mod accessibility;
pub mod error;
pub mod fire;
pub mod jurisdiction;
pub mod model;
pub mod report;
pub mod rules;
pub mod statutory;

pub use accessibility::evaluate_accessibility_rules;
pub use error::CodeError;
pub use fire::evaluate_fire_rules;
pub use jurisdiction::{ClauseCitation, JurisdictionTrack, LocalAuthorityOverlay, PurposeGroup};
pub use model::{
    AccessibleToiletInput, BuildingComplianceInput, CompartmentInput, CorridorInput, DoorInput,
    EscapeRouteInput, HabitableRoomInput, RampInput, StaircaseInput,
};
pub use report::{ComplianceFinding, ComplianceReport, ComplianceSummary, Severity};
pub use rules::{
    AccessibilityRules, CompartmentRule, DryRiserRule, FireSafetyRules, HabitableRules,
    HeightThresholdRule, LocalAuthorityRuleOverlay, ManualReviewClause, StaircaseRule,
    StatutoryRulePack, TravelDistanceRule,
};
pub use statutory::{ComplianceEngine, evaluate_habitable_rules};
