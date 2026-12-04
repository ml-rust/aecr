//! Versioned, currency-aware rate books with validated regional adjustment factors.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::CostError;
use crate::units::{CurrencyCode, MeasureUnit, MeasurementStandard};

const ISO_GENERIC_SI_JSON: &str = include_str!("../../../data/packs/iso/generic_si_rates.json");
const MY_JKR_BUILDING_SAMPLE_JSON: &str =
    include_str!("../../../data/packs/my/jkr_sor_building_sample.json");
const MY_MYCESMM2_CIVIL_SAMPLE_JSON: &str =
    include_str!("../../../data/packs/my/mycesmm2_civil_sample.json");
const BPS_DENOMINATOR: i128 = 10_000;
const BPS_HALF: i128 = 5_000;

/// Validated uppercase region identifier for regional rate scaling
/// (for example, `"DEFAULT"`, `"MY-10"`, `"US-CA"`, `"GB-LDN"`, `"SG"`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct RegionCode(
    /// Normalized uppercase region identifier string.
    pub String,
);

impl RegionCode {
    /// Canonical baseline region key (`"DEFAULT"`).
    pub const DEFAULT_CODE: &'static str = "DEFAULT";

    /// Validates and normalizes a region identifier to uppercase ASCII.
    pub fn new(code: impl AsRef<str>) -> Result<Self, CostError> {
        let normalized = code.as_ref().trim().to_ascii_uppercase();
        let bytes = normalized.as_bytes();
        if bytes.len() < 2 || bytes.len() > 32 {
            return Err(CostError::InvalidRatePack {
                reason: format!(
                    "invalid region code '{normalized}' (expected 2..=32 ASCII characters)"
                ),
            });
        }
        let valid_chars = bytes
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_');
        let valid_edges = bytes.first().is_some_and(u8::is_ascii_alphanumeric)
            && bytes.last().is_some_and(u8::is_ascii_alphanumeric);
        let no_adjacent_sep = !bytes.windows(2).any(|w| match w {
            [a, b] => matches!((*a, *b), (b'-' | b'_', b'-' | b'_')),
            _ => false,
        });
        if !valid_chars || !valid_edges || !no_adjacent_sep {
            return Err(CostError::InvalidRatePack {
                reason: format!(
                    "invalid region code '{normalized}' \
                     (expected uppercase alphanumeric characters with single '-' or '_' separators)"
                ),
            });
        }
        Ok(Self(normalized))
    }

    /// Returns the baseline `"DEFAULT"` region code.
    #[inline]
    pub fn default_region() -> Self {
        Self(Self::DEFAULT_CODE.to_owned())
    }

    /// Returns the normalized uppercase region code string slice.
    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for RegionCode {
    fn default() -> Self {
        Self::default_region()
    }
}

impl fmt::Display for RegionCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for RegionCode {
    #[inline]
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for RegionCode {
    type Err = CostError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl<'de> Deserialize<'de> for RegionCode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::new(&raw).map_err(serde::de::Error::custom)
    }
}

/// Single versioned schedule-of-rates line item priced in integer currency minor units.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RateItem {
    /// Unique rate code within the rate book (for example, `"ISO-CONC-C25"`).
    pub code: String,
    /// Governing measurement standard (`Building`, `Civil`, or `Custom`).
    pub standard: MeasurementStandard,
    /// Trade section or civil class identifier from the rate pack.
    pub section: String,
    /// Standard BOQ specification description for this rate item.
    pub description: String,
    /// Measurement unit expected by `base_rate_minor`.
    pub unit: MeasureUnit,
    /// Baseline unit rate in integer currency minor units (for example, `100 = 1.00 USD`).
    pub base_rate_minor: i64,
    /// Authoritative publication or standard citation for this rate item.
    pub citation: String,
}

#[derive(Debug, Deserialize)]
struct RatePackFile {
    pack_id: String,
    edition: String,
    citation: String,
    currency: CurrencyCode,
    region_factors_bps: BTreeMap<RegionCode, u32>,
    items: Vec<RateItem>,
}

/// Validated, versioned rate book with currency metadata and regional multiplier basis points.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RateBook {
    /// Stable rate pack identifier.
    pub pack_id: String,
    /// Publication edition label.
    pub edition: String,
    /// Official source citation string.
    pub citation: String,
    /// ISO 4217 currency code for all `base_rate_minor` entries.
    pub currency: CurrencyCode,
    /// Regional multiplier per region in basis points (`10_000 bps = 1.0000x` baseline).
    pub region_factors_bps: BTreeMap<RegionCode, u32>,
    /// Deterministic map of rate items keyed by `RateItem::code`.
    pub items: BTreeMap<String, RateItem>,
}

impl RateBook {
    /// Returns the identifiers accepted by [`RateBook::builtin_pack`].
    #[inline]
    pub const fn builtin_pack_ids() -> &'static [&'static str] {
        &["iso/generic", "my/jkr-building", "my/mycesmm2-civil"]
    }

    /// Loads an embedded rate pack by identifier
    /// (`"iso/generic"`, `"my/jkr-building"`, or `"my/mycesmm2-civil"`).
    pub fn builtin_pack(pack_id: &str) -> Result<Self, CostError> {
        match pack_id.trim() {
            "iso/generic" => Self::from_json_str(ISO_GENERIC_SI_JSON),
            "my/jkr-building" => Self::from_json_str(MY_JKR_BUILDING_SAMPLE_JSON),
            "my/mycesmm2-civil" => Self::from_json_str(MY_MYCESMM2_CIVIL_SAMPLE_JSON),
            other => Err(CostError::InvalidRatePack {
                reason: format!(
                    "unknown built-in rate pack '{other}' \
                     (available: iso/generic, my/jkr-building, my/mycesmm2-civil)"
                ),
            }),
        }
    }

    /// Parses and validates a JSON rate pack payload into a [`RateBook`].
    pub fn from_json_str(json: &str) -> Result<Self, CostError> {
        let raw: RatePackFile = serde_json::from_str(json)?;
        let currency = CurrencyCode::new(&raw.currency.0)?;
        if raw.pack_id.trim().is_empty()
            || raw.edition.trim().is_empty()
            || raw.citation.trim().is_empty()
        {
            return Err(CostError::InvalidRatePack {
                reason: "pack_id, edition, and citation must be non-empty".to_owned(),
            });
        }

        if raw.region_factors_bps.is_empty() {
            return Err(CostError::InvalidRatePack {
                reason: "region_factors_bps must contain at least one region factor".to_owned(),
            });
        }

        let mut region_factors_bps = BTreeMap::new();
        for (region, bps) in raw.region_factors_bps {
            let normalized_region = RegionCode::new(&region.0)?;
            if bps == 0 {
                return Err(CostError::InvalidRatePack {
                    reason: format!("region factor for '{normalized_region}' must be > 0 bps"),
                });
            }
            if region_factors_bps.contains_key(&normalized_region) {
                return Err(CostError::InvalidRatePack {
                    reason: format!("duplicate region factor for '{normalized_region}'"),
                });
            }
            region_factors_bps.insert(normalized_region, bps);
        }

        let mut items = BTreeMap::new();
        for item in raw.items {
            if item.code.trim().is_empty() || item.section.trim().is_empty() {
                return Err(CostError::InvalidRatePack {
                    reason: "rate item code and section must be non-empty".to_owned(),
                });
            }
            if item.description.trim().is_empty() || item.citation.trim().is_empty() {
                return Err(CostError::InvalidRatePack {
                    reason: format!(
                        "rate item '{}' must include non-empty description and citation",
                        item.code
                    ),
                });
            }
            if matches!(&item.standard, MeasurementStandard::Custom(name) if name.trim().is_empty())
            {
                return Err(CostError::InvalidRatePack {
                    reason: format!(
                        "rate item '{}' has empty custom measurement standard name",
                        item.code
                    ),
                });
            }
            if item.base_rate_minor < 0 {
                return Err(CostError::InvalidRatePack {
                    reason: format!(
                        "rate item '{}' has negative base_rate_minor {}",
                        item.code, item.base_rate_minor
                    ),
                });
            }
            if items.contains_key(&item.code) {
                return Err(CostError::InvalidRatePack {
                    reason: format!("duplicate rate item code '{}'", item.code),
                });
            }
            items.insert(item.code.clone(), item);
        }

        Ok(Self {
            pack_id: raw.pack_id,
            edition: raw.edition,
            citation: raw.citation,
            currency,
            region_factors_bps,
            items,
        })
    }

    /// Merges compatible items and region factors from `other` into `self`.
    pub fn merge(&mut self, other: &Self) -> Result<(), CostError> {
        if self.currency != other.currency {
            return Err(CostError::InvalidRatePack {
                reason: format!(
                    "cannot merge rate packs with different currencies: '{}' vs '{}'",
                    self.currency, other.currency
                ),
            });
        }
        for (region, &bps) in &other.region_factors_bps {
            if bps == 0 {
                return Err(CostError::InvalidRatePack {
                    reason: format!("region factor for '{region}' must be > 0 bps"),
                });
            }
            if self
                .region_factors_bps
                .get(region)
                .is_some_and(|&existing| existing != bps)
            {
                return Err(CostError::InvalidRatePack {
                    reason: format!(
                        "conflicting region factor for '{region}' while merging rate packs"
                    ),
                });
            }
        }
        for (code, item) in &other.items {
            if self
                .items
                .get(code)
                .is_some_and(|existing| existing != item)
            {
                return Err(CostError::InvalidRatePack {
                    reason: format!("conflicting duplicate rate code '{code}' while merging"),
                });
            }
        }
        for (region, &bps) in &other.region_factors_bps {
            self.region_factors_bps.entry(region.clone()).or_insert(bps);
        }
        for (code, item) in &other.items {
            if !self.items.contains_key(code) {
                self.items.insert(code.clone(), item.clone());
            }
        }
        if !self.pack_id.contains(&other.pack_id) {
            self.pack_id = format!("{}+{}", self.pack_id, other.pack_id);
        }
        if !self.edition.contains(&other.edition) {
            self.edition = format!("{} + {}", self.edition, other.edition);
        }
        if !self.citation.contains(&other.citation) {
            self.citation = format!("{}; {}", self.citation, other.citation);
        }
        Ok(())
    }

    /// Looks up a [`RateItem`] by its rate code.
    #[inline]
    pub fn get(&self, code: &str) -> Option<&RateItem> {
        self.items.get(code)
    }

    /// Returns the regional basis-point multiplier for `region`.
    pub fn region_factor_bps(&self, region: &RegionCode) -> Result<u32, CostError> {
        let normalized = RegionCode::new(&region.0)?;
        let factor_bps = *self.region_factors_bps.get(&normalized).ok_or_else(|| {
            CostError::InvalidRatePack {
                reason: format!("missing region factor for '{normalized}'"),
            }
        })?;
        if factor_bps == 0 {
            return Err(CostError::InvalidRatePack {
                reason: format!("region factor for '{normalized}' must be > 0 bps"),
            });
        }
        Ok(factor_bps)
    }

    /// Returns the region-adjusted integer minor-unit rate for `code` in `region`.
    pub fn rate_minor_for(&self, code: &str, region: &RegionCode) -> Result<i64, CostError> {
        let item = self
            .items
            .get(code)
            .ok_or_else(|| CostError::UnknownRateCode {
                code: code.to_owned(),
            })?;
        let factor_bps = self.region_factor_bps(region)?;

        let scaled = (i128::from(item.base_rate_minor) * i128::from(factor_bps) + BPS_HALF)
            / BPS_DENOMINATOR;
        i64::try_from(scaled).map_err(|_| CostError::InvalidRatePack {
            reason: format!("region-scaled rate overflows signed 64-bit minor units for '{code}'"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{RateBook, RegionCode};
    use crate::error::CostError;
    use crate::units::CurrencyCode;

    #[test]
    fn region_code_validates_and_normalizes() -> Result<(), CostError> {
        assert_eq!(RegionCode::default().as_str(), "DEFAULT");
        assert_eq!(RegionCode::new(" my-sl ")?.as_str(), "MY-SL");
        assert_eq!(RegionCode::new("my-swk")?.as_str(), "MY-SWK");
        assert_eq!(RegionCode::new("us-ca")?.as_str(), "US-CA");
        assert_eq!(RegionCode::new("gb-ldn")?.as_str(), "GB-LDN");
        assert_eq!(RegionCode::new("sg")?.as_str(), "SG");

        assert!(RegionCode::new("").is_err());
        assert!(RegionCode::new("a").is_err());
        assert!(RegionCode::new("-MY").is_err());
        assert!(RegionCode::new("MY-").is_err());
        assert!(RegionCode::new("MY--10").is_err());
        assert!(RegionCode::new("MY 10").is_err());
        assert!(RegionCode::new("MY/10").is_err());
        Ok(())
    }

    #[test]
    fn loads_iso_generic_and_optional_malaysia_packs() -> Result<(), CostError> {
        assert_eq!(RateBook::builtin_pack_ids().len(), 3);

        let iso = RateBook::builtin_pack("iso/generic")?;
        assert_eq!(iso.currency, CurrencyCode::usd());
        assert_eq!(iso.region_factors_bps.len(), 1);
        assert!(iso.get("ISO-CONC-C25").is_some());
        assert!(iso.get("ISO-BRK-115").is_some());
        assert!(iso.get("ISO-CIV-E-CUT").is_some());
        assert!(iso.get("ISO-CIV-I-DN150-D2").is_some());
        assert_eq!(
            iso.rate_minor_for("ISO-CONC-C25", &RegionCode::default())?,
            14_500
        );

        let mut jkr = RateBook::builtin_pack("my/jkr-building")?;
        assert_eq!(jkr.currency, CurrencyCode::new("MYR")?);
        assert_eq!(jkr.region_factors_bps.len(), 17);
        assert!(jkr.get("JKR-CONC-G25").is_some());
        assert!(jkr.get("JKR-BRK-115").is_some());
        assert!(jkr.get("JKR-PAINT-EMUL").is_some());

        let civil = RateBook::builtin_pack("my/mycesmm2-civil")?;
        assert_eq!(civil.currency, CurrencyCode::new("MYR")?);
        assert_eq!(civil.region_factors_bps.len(), 17);
        assert!(civil.get("MYC-E-CUT").is_some());
        assert!(civil.get("MYC-I-DN150-D1").is_some());
        assert!(civil.get("MYC-R-ACWC").is_some());
        assert!(civil.get("MYC-K-DRAIN-600").is_some());

        jkr.merge(&civil)?;
        assert!(jkr.get("JKR-CONC-G25").is_some());
        assert!(jkr.get("MYC-E-CUT").is_some());

        assert!(matches!(
            jkr.merge(&iso),
            Err(CostError::InvalidRatePack { .. })
        ));
        assert!(matches!(
            RateBook::builtin_pack("nonexistent/pack"),
            Err(CostError::InvalidRatePack { .. })
        ));
        Ok(())
    }

    #[test]
    fn applies_region_factor_multipliers_deterministically() -> Result<(), CostError> {
        let jkr = RateBook::builtin_pack("my/jkr-building")?;
        let default_region = RegionCode::default();
        let my10 = RegionCode::new("MY-10")?;
        let my13 = RegionCode::new("MY-13")?;
        let my15 = RegionCode::new("MY-15")?;

        let baseline = jkr.rate_minor_for("JKR-CONC-G25", &default_region)?;
        let selangor = jkr.rate_minor_for("JKR-CONC-G25", &my10)?;
        let sarawak = jkr.rate_minor_for("JKR-CONC-G25", &my13)?;
        let labuan = jkr.rate_minor_for("JKR-CONC-G25", &my15)?;

        assert_eq!(baseline, 34_500);
        assert_eq!(selangor, 34_500);
        assert_eq!(sarawak, 41_400);
        assert_eq!(labuan, 42_090);
        assert!(sarawak > selangor);

        assert!(matches!(
            jkr.rate_minor_for("NO-SUCH-CODE", &my10),
            Err(CostError::UnknownRateCode { .. })
        ));
        let unknown_region = RegionCode::new("ZZ-99")?;
        assert!(matches!(
            jkr.rate_minor_for("JKR-CONC-G25", &unknown_region),
            Err(CostError::InvalidRatePack { .. })
        ));
        Ok(())
    }

    #[test]
    fn parses_custom_json_rate_pack_with_custom_standard() -> Result<(), CostError> {
        let json = r#"{
            "pack_id": "uk-nrm2-custom",
            "edition": "NRM2 Custom Sample",
            "citation": "RICS NRM2",
            "currency": "gbp",
            "region_factors_bps": {
                "default": 10000,
                "gb-ldn": 11500
            },
            "items": [
                {
                    "code": "NRM-WALL-BRK",
                    "standard": "NRM2",
                    "section": "masonry",
                    "description": "Facing brickwork wall",
                    "unit": "m2",
                    "base_rate_minor": 8000,
                    "citation": "RICS NRM2 Section 14"
                }
            ]
        }"#;
        let book = RateBook::from_json_str(json)?;
        assert_eq!(book.currency.as_str(), "GBP");
        let london = RegionCode::new("GB-LDN")?;
        assert_eq!(book.rate_minor_for("NRM-WALL-BRK", &london)?, 9_200);
        Ok(())
    }
}
