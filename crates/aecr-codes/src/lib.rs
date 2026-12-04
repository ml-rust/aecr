//! Deterministic statutory rule evaluator across Malaysian building jurisdictions.

use serde::{Deserialize, Serialize};

/// Governing Malaysian statutory building-law track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JurisdictionTrack {
    /// Peninsular Malaysia (Uniform Building By-Laws 1984, 2021 Amendment).
    PeninsularUbbl,
    /// Sarawak (Sarawak Building Ordinance 1994).
    SarawakSbo,
    /// Sabah (Sabah Building By-Laws).
    SabahByLaws,
}

#[cfg(test)]
mod tests {
    use super::JurisdictionTrack;

    #[test]
    fn jurisdiction_tracks_are_distinct() {
        assert_ne!(
            JurisdictionTrack::PeninsularUbbl,
            JurisdictionTrack::SarawakSbo
        );
        assert_ne!(
            JurisdictionTrack::SarawakSbo,
            JurisdictionTrack::SabahByLaws
        );
    }
}
