//! Deterministic config-driven building code evaluator across global and regional jurisdictions.

#![forbid(unsafe_code)]

pub mod accessibility;
pub mod error;
pub mod fire;
pub mod jurisdiction;
pub mod layered;
pub mod model;
pub mod report;
pub mod rules;
pub mod statutory;

pub use accessibility::evaluate_accessibility_rules;
pub use error::CodeError;
pub use fire::evaluate_fire_rules;
pub use jurisdiction::{AuthorityId, ClauseCitation, JurisdictionId, PurposeGroup};
pub use layered::{
    AccessibilityAmendment, ClauseCitationAmendment, CodeAmendmentFormat, CodeAmendmentLayer,
    CodeLayerTier, CompartmentAmendment, DryRiserAmendment, FireSafetyAmendment,
    HabitableAmendment, HeightThresholdAmendment, LayeredCodeStack, LocalOverlayAmendment,
    ManualReviewClauseAmendment, MepCodeLimits, MepCodeLimitsAmendment, MepSizingTables,
    ResolvedLayeredPack, SizingTablePoint, StaircaseAmendment, TravelDistanceAmendment,
};
pub use model::{
    AccessibleToiletInput, BuildingComplianceInput, CompartmentInput, CorridorInput, DoorInput,
    EscapeRouteInput, HabitableRoomInput, RampInput, StaircaseInput,
};
pub use report::{ComplianceFinding, ComplianceReport, ComplianceSummary, Severity};
pub use rules::{
    AccessibilityRules, CompartmentRule, DryRiserRule, FireSafetyRules, HabitableRules,
    HeightThresholdRule, LocalOverlayRule, ManualReviewClause, StaircaseRule, StatutoryRulePack,
    TravelDistanceRule,
};
pub use statutory::{ComplianceEngine, evaluate_habitable_rules};
