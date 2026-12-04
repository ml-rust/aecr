//! ISO 19650 Common Data Environment container naming, states, suitability codes, and metadata.

use std::fmt;
use std::str::FromStr;

use aecr_pig::{ActorId, ContentHash, RevisionId};
use serde::{Deserialize, Serialize};

use crate::error::SyncError;

/// ISO 19650 information container lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum CdeState {
    /// Work in Progress (discipline-private authoring with element borrowing).
    WorkInProgress,
    /// Shared across disciplines after passing automated verification checks.
    Shared,
    /// Authorized and published for submission, tender, or construction.
    Published,
    /// Immutable historical record after publication.
    Archived,
}

impl fmt::Display for CdeState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WorkInProgress => f.write_str("WorkInProgress"),
            Self::Shared => f.write_str("Shared"),
            Self::Published => f.write_str("Published"),
            Self::Archived => f.write_str("Archived"),
        }
    }
}

/// ISO 19650 suitability code governing allowed container usage within each CDE state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SuitabilityCode {
    /// Initial Work in Progress status.
    S0,
    /// Suitable for multi-discipline coordination (`Shared`).
    S1,
    /// Suitable for information (`Shared`).
    S2,
    /// Suitable for review and comment (`Shared`).
    S3,
    /// Suitable for stage approval (`Shared`).
    S4,
    /// Authorized and accepted stage 1 (`Published`).
    A1,
    /// Authorized and accepted stage 2 (`Published`).
    A2,
    /// Authorized and accepted stage 3 (`Published`).
    A3,
    /// Authorized and accepted stage 4 (`Published`).
    A4,
    /// As-constructed / archived record (`Archived`).
    Cr,
}

impl fmt::Display for SuitabilityCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let code = match self {
            Self::S0 => "S0",
            Self::S1 => "S1",
            Self::S2 => "S2",
            Self::S3 => "S3",
            Self::S4 => "S4",
            Self::A1 => "A1",
            Self::A2 => "A2",
            Self::A3 => "A3",
            Self::A4 => "A4",
            Self::Cr => "Cr",
        };
        f.write_str(code)
    }
}

/// ISO 19650-2 / JKR BIM 7-field information container identifier (`PRJ1-ARC-ZZ-01-M3-A-0001`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ContainerId {
    /// Project code token.
    pub project: String,
    /// Authoring organization or originator code token.
    pub originator: String,
    /// Spatial volume or system code token.
    pub volume_system: String,
    /// Storey level or location code token.
    pub level_location: String,
    /// Information container type code token (for example, `M3` or `DR`).
    pub doc_type: String,
    /// Authoring discipline or role code token (for example, `A`, `S`, `M`, `E`).
    pub discipline: String,
    /// Sequential document or model number token.
    pub number: String,
}

impl ContainerId {
    /// Constructs and validates a 7-token ISO 19650-2 container identifier.
    pub fn new(
        project: impl Into<String>,
        originator: impl Into<String>,
        volume_system: impl Into<String>,
        level_location: impl Into<String>,
        doc_type: impl Into<String>,
        discipline: impl Into<String>,
        number: impl Into<String>,
    ) -> Result<Self, SyncError> {
        let id = Self {
            project: project.into(),
            originator: originator.into(),
            volume_system: volume_system.into(),
            level_location: level_location.into(),
            doc_type: doc_type.into(),
            discipline: discipline.into(),
            number: number.into(),
        };
        id.validate()?;
        Ok(id)
    }

    /// Parses and validates a hyphen-separated ISO 19650-2 container code string.
    pub fn parse(raw: &str) -> Result<Self, SyncError> {
        let mut iter = raw.split('-');
        let (
            Some(project),
            Some(originator),
            Some(volume_system),
            Some(level_location),
            Some(doc_type),
            Some(discipline),
            Some(number),
        ) = (
            iter.next(),
            iter.next(),
            iter.next(),
            iter.next(),
            iter.next(),
            iter.next(),
            iter.next(),
        )
        else {
            let count = raw.split('-').count();
            return Err(SyncError::InvalidContainerId(format!(
                "expected 7 hyphen-delimited tokens in '{raw}', got {count}"
            )));
        };
        let extra = iter.count();
        if extra > 0 {
            return Err(SyncError::InvalidContainerId(format!(
                "expected 7 hyphen-delimited tokens in '{raw}', got {}",
                7 + extra
            )));
        }
        Self::new(
            project,
            originator,
            volume_system,
            level_location,
            doc_type,
            discipline,
            number,
        )
    }

    /// Checks that all seven fields are non-empty ASCII uppercase alphanumeric tokens.
    pub fn validate(&self) -> Result<(), SyncError> {
        validate_token("project", &self.project)?;
        validate_token("originator", &self.originator)?;
        validate_token("volume_system", &self.volume_system)?;
        validate_token("level_location", &self.level_location)?;
        validate_token("doc_type", &self.doc_type)?;
        validate_token("discipline", &self.discipline)?;
        validate_token("number", &self.number)
    }

    /// Formats the canonical hyphen-delimited ISO 19650-2 container code.
    pub fn canonical_code(&self) -> String {
        self.to_string()
    }
}

impl fmt::Display for ContainerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}-{}-{}-{}-{}-{}-{}",
            self.project,
            self.originator,
            self.volume_system,
            self.level_location,
            self.doc_type,
            self.discipline,
            self.number
        )
    }
}

impl FromStr for ContainerId {
    type Err = SyncError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<&str> for ContainerId {
    type Error = SyncError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

fn validate_token(field: &str, value: &str) -> Result<(), SyncError> {
    if value.is_empty() {
        return Err(SyncError::InvalidContainerId(format!(
            "{field} token must not be empty"
        )));
    }
    if !value
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return Err(SyncError::InvalidContainerId(format!(
            "{field} token '{value}' must contain only ASCII uppercase alphanumeric characters"
        )));
    }
    Ok(())
}

/// Immutable audit record appended on every CDE lifecycle state transition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransitionRecord {
    /// Lifecycle state prior to this transition.
    pub from_state: CdeState,
    /// Lifecycle state entered by this transition.
    pub to_state: CdeState,
    /// Suitability code assigned on transition.
    pub suitability: SuitabilityCode,
    /// Container revision string recorded at transition time.
    pub revision: String,
    /// Actor authorizing or executing the transition.
    pub actor: ActorId,
    /// UTC transition timestamp in nanoseconds.
    pub timestamp_utc_ns: u64,
    /// PIG Merkle root hash bound to this transition.
    pub root_hash: ContentHash,
    /// Human-readable audit note or transmittal summary.
    pub note: String,
}

/// ISO 19650 Common Data Environment metadata and transition history for one container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerMetadata {
    /// Validated ISO 19650-2 / JKR container identifier.
    pub id: ContainerId,
    /// Current CDE lifecycle state.
    pub state: CdeState,
    /// Current ISO 19650 suitability code.
    pub suitability: SuitabilityCode,
    /// Container revision string (for example, `P01.01` in WIP or `C01` when Published).
    pub revision: String,
    /// Monotonic PIG graph revision bound to the current container state.
    pub graph_revision: RevisionId,
    /// Deterministic PIG SHA-256 root hash bound to the current container state.
    pub root_hash: ContentHash,
    /// Chronological audit trail of lifecycle state transitions.
    pub audit_trail: Vec<TransitionRecord>,
}

impl ContainerMetadata {
    /// Creates a new container in [`CdeState::WorkInProgress`] with [`SuitabilityCode::S0`].
    pub fn new_wip(
        id: ContainerId,
        revision: impl Into<String>,
        graph_revision: RevisionId,
        root_hash: ContentHash,
    ) -> Self {
        Self {
            id,
            state: CdeState::WorkInProgress,
            suitability: SuitabilityCode::S0,
            revision: revision.into(),
            graph_revision,
            root_hash,
            audit_trail: Vec::new(),
        }
    }

    /// Returns `true` once the container is [`CdeState::Published`] or [`CdeState::Archived`].
    #[inline]
    pub const fn is_immutable(&self) -> bool {
        matches!(self.state, CdeState::Published | CdeState::Archived)
    }

    /// Returns `true` if `(state, suitability)` is legal under the ISO 19650 suitability matrix.
    #[inline]
    pub const fn is_valid_state_suitability(state: CdeState, suitability: SuitabilityCode) -> bool {
        matches!(
            (state, suitability),
            (CdeState::WorkInProgress, SuitabilityCode::S0)
                | (
                    CdeState::Shared,
                    SuitabilityCode::S1
                        | SuitabilityCode::S2
                        | SuitabilityCode::S3
                        | SuitabilityCode::S4
                )
                | (
                    CdeState::Published,
                    SuitabilityCode::A1
                        | SuitabilityCode::A2
                        | SuitabilityCode::A3
                        | SuitabilityCode::A4
                )
                | (CdeState::Archived, SuitabilityCode::Cr)
        )
    }

    /// Validates that the container's current `(state, suitability)` pair satisfies the matrix.
    pub fn validate_state_suitability(&self) -> Result<(), SyncError> {
        if Self::is_valid_state_suitability(self.state, self.suitability) {
            Ok(())
        } else {
            Err(SyncError::InvalidTransition {
                from: self.state,
                to: self.state,
                suitability: self.suitability,
            })
        }
    }

    /// Validates whether transitioning from `self.state` to `to` with `suitability` is legal.
    pub fn validate_transition(
        &self,
        to: CdeState,
        suitability: SuitabilityCode,
    ) -> Result<(), SyncError> {
        if self.state == CdeState::Archived {
            return Err(SyncError::ContainerLocked(CdeState::Archived));
        }
        if self.state == CdeState::Published && to != CdeState::Archived {
            return Err(SyncError::ContainerLocked(CdeState::Published));
        }
        if !Self::is_valid_state_suitability(to, suitability) {
            return Err(SyncError::InvalidTransition {
                from: self.state,
                to,
                suitability,
            });
        }
        let legal_edge = matches!(
            (self.state, to),
            (CdeState::WorkInProgress, CdeState::Shared)
                | (
                    CdeState::Shared,
                    CdeState::WorkInProgress | CdeState::Published
                )
                | (CdeState::Published, CdeState::Archived)
        );
        if !legal_edge {
            return Err(SyncError::InvalidTransition {
                from: self.state,
                to,
                suitability,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use aecr_pig::{ContentHash, RevisionId};

    use super::{CdeState, ContainerId, ContainerMetadata, SuitabilityCode};
    use crate::error::SyncError;

    #[test]
    fn container_id_validates_iso19650_naming_rules() -> Result<(), SyncError> {
        let id = ContainerId::parse("PRJ1-ARC-ZZ-01-M3-A-0001")?;
        assert_eq!(id.project, "PRJ1");
        assert_eq!(id.originator, "ARC");
        assert_eq!(id.volume_system, "ZZ");
        assert_eq!(id.level_location, "01");
        assert_eq!(id.doc_type, "M3");
        assert_eq!(id.discipline, "A");
        assert_eq!(id.number, "0001");
        assert_eq!(id.canonical_code(), "PRJ1-ARC-ZZ-01-M3-A-0001");
        assert_eq!(id.to_string(), "PRJ1-ARC-ZZ-01-M3-A-0001");

        // Lowercase, empty token, wrong segment count, and punctuation are rejected.
        assert!(matches!(
            ContainerId::parse("prj1-ARC-ZZ-01-M3-A-0001"),
            Err(SyncError::InvalidContainerId(_))
        ));
        assert!(matches!(
            ContainerId::parse("PRJ1-ARC--01-M3-A-0001"),
            Err(SyncError::InvalidContainerId(_))
        ));
        assert!(matches!(
            ContainerId::parse("PRJ1-ARC-ZZ-01-M3-A"),
            Err(SyncError::InvalidContainerId(_))
        ));
        assert!(matches!(
            ContainerId::new("PRJ1", "ARC", "ZZ", "01", "M3", "A_1", "0001"),
            Err(SyncError::InvalidContainerId(_))
        ));
        Ok(())
    }

    #[test]
    fn state_suitability_matrix_and_transition_locks() -> Result<(), SyncError> {
        assert!(ContainerMetadata::is_valid_state_suitability(
            CdeState::WorkInProgress,
            SuitabilityCode::S0
        ));
        assert!(!ContainerMetadata::is_valid_state_suitability(
            CdeState::WorkInProgress,
            SuitabilityCode::S1
        ));
        assert!(ContainerMetadata::is_valid_state_suitability(
            CdeState::Shared,
            SuitabilityCode::S3
        ));
        assert!(!ContainerMetadata::is_valid_state_suitability(
            CdeState::Shared,
            SuitabilityCode::A1
        ));
        assert!(ContainerMetadata::is_valid_state_suitability(
            CdeState::Published,
            SuitabilityCode::A2
        ));
        assert!(!ContainerMetadata::is_valid_state_suitability(
            CdeState::Published,
            SuitabilityCode::Cr
        ));
        assert!(ContainerMetadata::is_valid_state_suitability(
            CdeState::Archived,
            SuitabilityCode::Cr
        ));

        let id = ContainerId::parse("PRJ1-ARC-ZZ-01-M3-A-0001")?;
        let mut meta =
            ContainerMetadata::new_wip(id, "P01.01", RevisionId::ZERO, ContentHash::ZERO);
        assert!(!meta.is_immutable());
        meta.validate_state_suitability()?;

        // Skipping Shared or mismatched suitability fails.
        assert!(matches!(
            meta.validate_transition(CdeState::Published, SuitabilityCode::A1),
            Err(SyncError::InvalidTransition { .. })
        ));
        assert!(matches!(
            meta.validate_transition(CdeState::Shared, SuitabilityCode::S0),
            Err(SyncError::InvalidTransition { .. })
        ));
        meta.validate_transition(CdeState::Shared, SuitabilityCode::S1)?;

        // Published allows only Archived(Cr) and blocks other transitions via ContainerLocked.
        meta.state = CdeState::Published;
        meta.suitability = SuitabilityCode::A1;
        assert!(meta.is_immutable());
        assert!(matches!(
            meta.validate_transition(CdeState::WorkInProgress, SuitabilityCode::S0),
            Err(SyncError::ContainerLocked(CdeState::Published))
        ));
        assert!(matches!(
            meta.validate_transition(CdeState::Shared, SuitabilityCode::S1),
            Err(SyncError::ContainerLocked(CdeState::Published))
        ));
        meta.validate_transition(CdeState::Archived, SuitabilityCode::Cr)?;

        // Archived locks every transition permanently.
        meta.state = CdeState::Archived;
        meta.suitability = SuitabilityCode::Cr;
        assert!(meta.is_immutable());
        assert!(matches!(
            meta.validate_transition(CdeState::Archived, SuitabilityCode::Cr),
            Err(SyncError::ContainerLocked(CdeState::Archived))
        ));
        Ok(())
    }
}
