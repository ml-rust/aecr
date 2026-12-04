//! Malaysian statutory jurisdiction tracks, local authority overlays, purpose groups, and citations.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Governing Malaysian statutory building-law track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum JurisdictionTrack {
    /// Peninsular Malaysia (Uniform Building By-Laws 1984, 2021 Amendment).
    PeninsularUbbl,
    /// Sarawak (Sarawak Building Ordinance 1994, Cap. 8).
    SarawakSbo,
    /// Sabah (Uniform Building By-Laws (Sabah) 1983).
    SabahByLaws,
}

impl JurisdictionTrack {
    /// All supported Malaysian statutory jurisdiction tracks in canonical order.
    pub const fn all() -> [Self; 3] {
        [Self::PeninsularUbbl, Self::SarawakSbo, Self::SabahByLaws]
    }

    /// Returns `true` when `authority` belongs to this statutory jurisdiction track.
    pub const fn supports_authority(self, authority: LocalAuthorityOverlay) -> bool {
        matches!(
            (self, authority),
            (_, LocalAuthorityOverlay::Default)
                | (Self::PeninsularUbbl, LocalAuthorityOverlay::Dbkl)
                | (Self::PeninsularUbbl, LocalAuthorityOverlay::Mbsa)
                | (Self::PeninsularUbbl, LocalAuthorityOverlay::Ppj)
                | (Self::SarawakSbo, LocalAuthorityOverlay::Dbku)
                | (Self::SarawakSbo, LocalAuthorityOverlay::Mbks)
                | (Self::SabahByLaws, LocalAuthorityOverlay::Dbkk)
        )
    }
}

impl fmt::Display for JurisdictionTrack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PeninsularUbbl => f.write_str("Peninsular UBBL 1984 (2021 Amendment)"),
            Self::SarawakSbo => f.write_str("Sarawak Building Ordinance 1994"),
            Self::SabahByLaws => f.write_str("Sabah Building By-Laws 1983"),
        }
    }
}

/// Local authority (PBT) regulatory overlay applied on top of a [`JurisdictionTrack`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
pub enum LocalAuthorityOverlay {
    /// Base statutory track rules with no city-specific PBT overlay.
    #[default]
    Default,
    /// Dewan Bandaraya Kuala Lumpur (Peninsular Federal Territory).
    Dbkl,
    /// Majlis Bandaraya Shah Alam (Selangor).
    Mbsa,
    /// Perbadanan Putrajaya (Putrajaya).
    Ppj,
    /// Dewan Bandaraya Kuching Utara (Sarawak).
    Dbku,
    /// Majlis Bandaraya Kuching Selatan (Sarawak).
    Mbks,
    /// Dewan Bandaraya Kota Kinabalu (Sabah).
    Dbkk,
}

impl fmt::Display for LocalAuthorityOverlay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Default => f.write_str("Default"),
            Self::Dbkl => f.write_str("DBKL"),
            Self::Mbsa => f.write_str("MBSA"),
            Self::Ppj => f.write_str("PPj"),
            Self::Dbku => f.write_str("DBKU"),
            Self::Mbks => f.write_str("MBKS"),
            Self::Dbkk => f.write_str("DBKK"),
        }
    }
}

/// Statutory building occupancy classification per UBBL Fifth Schedule / SBO Fifth Schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PurposeGroup {
    /// Group I: Small residential buildings (detached, semi-detached, and terrace houses).
    SmallResidential,
    /// Group II: Institutional buildings (hospitals, schools, nursing homes, clinics).
    Institutional,
    /// Group III: Other residential buildings (apartments, flats, hotels, hostels).
    OtherResidential,
    /// Group IV: Office premises and administrative buildings.
    Office,
    /// Group V: Shops, retail complexes, and commercial showrooms.
    Shop,
    /// Group VI: Factories, industrial workshops, and manufacturing plants.
    Factory,
    /// Group VII: Places of assembly (auditoria, halls, theatres, religious buildings).
    PlaceOfAssembly,
    /// Group VIII: Storage buildings, warehouses, and general industrial storage.
    StorageAndGeneral,
}

impl PurposeGroup {
    /// All eight statutory purpose groups in UBBL Fifth Schedule order.
    pub const fn all() -> [Self; 8] {
        [
            Self::SmallResidential,
            Self::Institutional,
            Self::OtherResidential,
            Self::Office,
            Self::Shop,
            Self::Factory,
            Self::PlaceOfAssembly,
            Self::StorageAndGeneral,
        ]
    }

    /// Roman numeral designation from the Fifth Schedule.
    pub const fn schedule_code(self) -> &'static str {
        match self {
            Self::SmallResidential => "I",
            Self::Institutional => "II",
            Self::OtherResidential => "III",
            Self::Office => "IV",
            Self::Shop => "V",
            Self::Factory => "VI",
            Self::PlaceOfAssembly => "VII",
            Self::StorageAndGeneral => "VIII",
        }
    }
}

impl fmt::Display for PurposeGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::SmallResidential => "Group I (Small Residential)",
            Self::Institutional => "Group II (Institutional)",
            Self::OtherResidential => "Group III (Other Residential)",
            Self::Office => "Group IV (Office)",
            Self::Shop => "Group V (Shop)",
            Self::Factory => "Group VI (Factory)",
            Self::PlaceOfAssembly => "Group VII (Place of Assembly)",
            Self::StorageAndGeneral => "Group VIII (Storage and General)",
        };
        f.write_str(label)
    }
}

/// Official statutory or technical standard citation backing a compliance finding.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ClauseCitation {
    /// Statute, ordinance, by-law, or Malaysian Standard title.
    pub statute: String,
    /// Specific section, by-law, schedule, or clause reference.
    pub clause: String,
    /// Gazette edition, amendment reference, or standard publication year.
    pub edition: String,
}

impl ClauseCitation {
    /// Constructs a [`ClauseCitation`] from statute, clause, and edition strings.
    pub fn new(
        statute: impl Into<String>,
        clause: impl Into<String>,
        edition: impl Into<String>,
    ) -> Self {
        Self {
            statute: statute.into(),
            clause: clause.into(),
            edition: edition.into(),
        }
    }
}

impl fmt::Display for ClauseCitation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}), {}", self.statute, self.edition, self.clause)
    }
}

#[cfg(test)]
mod tests {
    use super::{ClauseCitation, JurisdictionTrack, LocalAuthorityOverlay, PurposeGroup};

    #[test]
    fn authority_compatibility_matches_jurisdictions() {
        let pen = JurisdictionTrack::PeninsularUbbl;
        assert!(pen.supports_authority(LocalAuthorityOverlay::Dbkl));
        assert!(pen.supports_authority(LocalAuthorityOverlay::Mbsa));
        assert!(pen.supports_authority(LocalAuthorityOverlay::Ppj));
        assert!(!pen.supports_authority(LocalAuthorityOverlay::Dbku));

        let swk = JurisdictionTrack::SarawakSbo;
        assert!(swk.supports_authority(LocalAuthorityOverlay::Dbku));
        assert!(swk.supports_authority(LocalAuthorityOverlay::Mbks));
        assert!(!swk.supports_authority(LocalAuthorityOverlay::Dbkl));

        let sbh = JurisdictionTrack::SabahByLaws;
        assert!(sbh.supports_authority(LocalAuthorityOverlay::Dbkk));
        assert!(!sbh.supports_authority(LocalAuthorityOverlay::Ppj));

        for track in JurisdictionTrack::all() {
            assert!(track.supports_authority(LocalAuthorityOverlay::Default));
        }
    }

    #[test]
    fn purpose_groups_and_citations_display_cleanly() {
        assert_eq!(PurposeGroup::all().len(), 8);
        assert_eq!(PurposeGroup::Office.schedule_code(), "IV");
        let cite = ClauseCitation::new(
            "Uniform Building By-Laws 1984 (2021 Amendment)",
            "By-Law 229",
            "P.U.(A) 425/2021",
        );
        assert!(cite.to_string().contains("By-Law 229"));
    }
}
