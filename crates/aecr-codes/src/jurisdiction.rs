//! Country-neutral jurisdiction identifiers, authority identifiers, occupancy groups, and citations.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::CodeError;

/// Validated canonical jurisdiction or building-code pack identifier.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct JurisdictionId(
    /// Canonical lowercase slug identifier (for example, `"iso-baseline"` or `"us-ibc-2024"`).
    pub String,
);

impl JurisdictionId {
    /// Canonical global ISO-aligned baseline jurisdiction identifier (`"iso-baseline"`).
    pub const ISO_BASELINE: &str = "iso-baseline";

    /// Constructs and validates a [`JurisdictionId`] from any string-like value.
    pub fn new(id: impl Into<String>) -> Result<Self, CodeError> {
        let value = id.into();
        validate_slug_id(&value, "jurisdiction id")?;
        Ok(Self(value))
    }

    /// Parses and validates a [`JurisdictionId`] from a string slice.
    pub fn parse(raw: &str) -> Result<Self, CodeError> {
        Self::new(raw)
    }

    /// Returns the global neutral baseline [`JurisdictionId`] (`"iso-baseline"`).
    pub fn iso_baseline() -> Self {
        Self(Self::ISO_BASELINE.to_owned())
    }

    /// Returns the underlying jurisdiction identifier string slice.
    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Validates that the stored jurisdiction identifier satisfies canonical slug rules.
    pub fn validate(&self) -> Result<(), CodeError> {
        validate_slug_id(&self.0, "jurisdiction id")
    }
}

impl Default for JurisdictionId {
    fn default() -> Self {
        Self::iso_baseline()
    }
}

impl fmt::Display for JurisdictionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for JurisdictionId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for JurisdictionId {
    type Err = CodeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<&str> for JurisdictionId {
    type Error = CodeError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl TryFrom<String> for JurisdictionId {
    type Error = CodeError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

/// Validated canonical local authority or municipal overlay identifier within a jurisdiction.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AuthorityId(
    /// Canonical lowercase slug identifier (for example, `"default"`, `"nyc-dob"`, or `"gla"`).
    pub String,
);

impl AuthorityId {
    /// Canonical baseline authority identifier (`"default"`).
    pub const DEFAULT: &str = "default";

    /// Constructs and validates an [`AuthorityId`] from any string-like value.
    pub fn new(id: impl Into<String>) -> Result<Self, CodeError> {
        let value = id.into();
        validate_slug_id(&value, "authority id")?;
        Ok(Self(value))
    }

    /// Parses and validates an [`AuthorityId`] from a string slice.
    pub fn parse(raw: &str) -> Result<Self, CodeError> {
        Self::new(raw)
    }

    /// Returns the canonical baseline [`AuthorityId`] (`"default"`).
    pub fn default_authority() -> Self {
        Self(Self::DEFAULT.to_owned())
    }

    /// Returns `true` when this authority is the baseline `"default"` overlay.
    #[inline]
    pub fn is_default(&self) -> bool {
        self.0 == Self::DEFAULT
    }

    /// Returns the underlying authority identifier string slice.
    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Validates that the stored authority identifier satisfies canonical slug rules.
    pub fn validate(&self) -> Result<(), CodeError> {
        validate_slug_id(&self.0, "authority id")
    }
}

impl Default for AuthorityId {
    fn default() -> Self {
        Self::default_authority()
    }
}

impl fmt::Display for AuthorityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for AuthorityId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for AuthorityId {
    type Err = CodeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<&str> for AuthorityId {
    type Error = CodeError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl TryFrom<String> for AuthorityId {
    type Error = CodeError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

fn validate_slug_id(raw: &str, kind: &str) -> Result<(), CodeError> {
    if raw.is_empty() || raw.len() > 128 {
        return Err(CodeError::UnsupportedJurisdiction(format!(
            "{kind} `{raw}` must be 1..=128 ASCII characters"
        )));
    }
    let bytes = raw.as_bytes();
    let is_edge = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let is_inner = |b: u8| is_edge(b) || b == b'-' || b == b'_';
    if !is_edge(bytes[0]) || !is_edge(bytes[bytes.len() - 1]) {
        return Err(CodeError::UnsupportedJurisdiction(format!(
            "{kind} `{raw}` must start and end with a lowercase ASCII letter or digit"
        )));
    }
    if !bytes.iter().copied().all(is_inner) {
        return Err(CodeError::UnsupportedJurisdiction(format!(
            "{kind} `{raw}` may contain only `[a-z0-9_-]`"
        )));
    }
    Ok(())
}

/// Standard building occupancy classification (Groups I–VIII).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PurposeGroup {
    /// Group I: Small residential buildings (detached, semi-detached, and row houses).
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
    /// Group VII: Places of assembly (auditoria, halls, theatres, civic venues).
    PlaceOfAssembly,
    /// Group VIII: Storage buildings, warehouses, and general industrial storage.
    StorageAndGeneral,
}

impl PurposeGroup {
    /// All eight standard building occupancy groups in canonical order.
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

    /// Roman numeral designation (`"I"` through `"VIII"`).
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
    /// Statute, building code, ordinance, or technical standard title.
    pub statute: String,
    /// Specific section, clause, schedule, or article reference.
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
    use super::{AuthorityId, ClauseCitation, JurisdictionId, PurposeGroup};
    use crate::error::CodeError;

    #[test]
    fn validates_jurisdiction_and_authority_identifiers() -> Result<(), CodeError> {
        let iso = JurisdictionId::iso_baseline();
        assert_eq!(iso.as_str(), "iso-baseline");
        assert_eq!(JurisdictionId::default(), iso);

        for valid in [
            "iso-baseline",
            "my-peninsular-ubbl",
            "us-ibc-2024",
            "uk-approved-docs",
            "eu_sample_1",
            "a",
        ] {
            let parsed: JurisdictionId = valid.parse()?;
            assert_eq!(parsed.as_str(), valid);
            assert_eq!(parsed.to_string(), valid);
        }

        let default_auth = AuthorityId::default_authority();
        assert_eq!(default_auth.as_str(), "default");
        assert!(default_auth.is_default());
        assert_eq!(AuthorityId::default(), default_auth);

        for valid_auth in ["default", "dbkl", "nyc-dob", "gla"] {
            let parsed = AuthorityId::new(valid_auth)?;
            assert_eq!(parsed.as_ref(), valid_auth);
        }

        for invalid in [
            "",
            "   ",
            "Bad-Upper",
            "-leading",
            "trailing-",
            "_underscore",
            "has space",
            "path/traversal",
        ] {
            assert!(matches!(
                JurisdictionId::new(invalid),
                Err(CodeError::UnsupportedJurisdiction(_))
            ));
            assert!(matches!(
                AuthorityId::new(invalid),
                Err(CodeError::UnsupportedJurisdiction(_))
            ));
        }

        let direct_bad = JurisdictionId(String::new());
        assert!(matches!(
            direct_bad.validate(),
            Err(CodeError::UnsupportedJurisdiction(_))
        ));
        Ok(())
    }

    #[test]
    fn purpose_groups_and_citations_display_cleanly() {
        assert_eq!(PurposeGroup::all().len(), 8);
        assert_eq!(PurposeGroup::Office.schedule_code(), "IV");
        let cite = ClauseCitation::new(
            "ISO 21542:2021 (Accessibility and Usability of the Built Environment)",
            "Clause 8.2",
            "ISO 21542:2021",
        );
        assert!(cite.to_string().contains("Clause 8.2"));
    }
}
