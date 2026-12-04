//! Versioned Malaysian rate books (JKR Schedule of Rates & MyCESMM2) with state multipliers.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::CostError;
use crate::units::{MeasureUnit, MeasurementStandard};

const JKR_BUILDING_SAMPLE_JSON: &str =
    include_str!("../../../data/malaysia/rates/jkr_sor_building_sample.json");
const MYCESMM2_CIVIL_SAMPLE_JSON: &str =
    include_str!("../../../data/malaysia/rates/mycesmm2_civil_sample.json");
const BPS_DENOMINATOR: i128 = 10_000;
const BPS_HALF: i128 = 5_000;

/// All 13 states and 3 Federal Territories of Malaysia for JKR regional rate scaling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MalaysianState {
    /// Johor.
    Johor,
    /// Kedah.
    Kedah,
    /// Kelantan.
    Kelantan,
    /// Melaka.
    Melaka,
    /// Negeri Sembilan.
    NegeriSembilan,
    /// Pahang.
    Pahang,
    /// Perak.
    Perak,
    /// Perlis.
    Perlis,
    /// Pulau Pinang.
    PulauPinang,
    /// Sabah.
    Sabah,
    /// Sarawak.
    Sarawak,
    /// Selangor.
    Selangor,
    /// Terengganu.
    Terengganu,
    /// Wilayah Persekutuan Kuala Lumpur.
    WpKualaLumpur,
    /// Wilayah Persekutuan Labuan.
    WpLabuan,
    /// Wilayah Persekutuan Putrajaya.
    WpPutrajaya,
}

impl MalaysianState {
    /// All 16 Malaysian states and Federal Territories in canonical order.
    pub const ALL: [Self; 16] = [
        Self::Johor,
        Self::Kedah,
        Self::Kelantan,
        Self::Melaka,
        Self::NegeriSembilan,
        Self::Pahang,
        Self::Perak,
        Self::Perlis,
        Self::PulauPinang,
        Self::Sabah,
        Self::Sarawak,
        Self::Selangor,
        Self::Terengganu,
        Self::WpKualaLumpur,
        Self::WpLabuan,
        Self::WpPutrajaya,
    ];

    /// Returns the human-readable state or Federal Territory name.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Johor => "Johor",
            Self::Kedah => "Kedah",
            Self::Kelantan => "Kelantan",
            Self::Melaka => "Melaka",
            Self::NegeriSembilan => "Negeri Sembilan",
            Self::Pahang => "Pahang",
            Self::Perak => "Perak",
            Self::Perlis => "Perlis",
            Self::PulauPinang => "Pulau Pinang",
            Self::Sabah => "Sabah",
            Self::Sarawak => "Sarawak",
            Self::Selangor => "Selangor",
            Self::Terengganu => "Terengganu",
            Self::WpKualaLumpur => "W.P. Kuala Lumpur",
            Self::WpLabuan => "W.P. Labuan",
            Self::WpPutrajaya => "W.P. Putrajaya",
        }
    }
}

impl fmt::Display for MalaysianState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Single versioned schedule-of-rates line item priced in integer MYR sen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RateItem {
    /// Unique rate code within the rate book (for example, `"JKR-CONC-G25"`).
    pub code: String,
    /// Governing measurement standard (`Smm2` or `MyCesmm2`).
    pub standard: MeasurementStandard,
    /// Trade section or civil class identifier from the rate pack.
    pub section: String,
    /// Standard BOQ specification description for this rate item.
    pub description: String,
    /// Measurement unit expected by `base_rate_sen`.
    pub unit: MeasureUnit,
    /// Baseline unit rate in integer MYR sen (`100 sen = MYR 1.00`).
    pub base_rate_sen: i64,
    /// Authoritative publication/clause citation for this rate item.
    pub citation: String,
}

#[derive(Debug, Deserialize)]
struct RatePackFile {
    pack_id: String,
    edition: String,
    citation: String,
    currency: String,
    state_factors_bps: BTreeMap<MalaysianState, u32>,
    items: Vec<RateItem>,
}

/// Validated, versioned Malaysian rate book with state multiplier basis points.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RateBook {
    /// Stable rate pack identifier.
    pub pack_id: String,
    /// Publication edition label.
    pub edition: String,
    /// Official source citation string.
    pub citation: String,
    /// Currency code (must be `"MYR"`).
    pub currency: String,
    /// Regional multiplier per state in basis points (`10_000 bps = 1.0000x` baseline).
    pub state_factors_bps: BTreeMap<MalaysianState, u32>,
    /// Deterministic map of rate items keyed by `RateItem::code`.
    pub items: BTreeMap<String, RateItem>,
}

impl RateBook {
    /// Parses and validates a JSON rate pack payload into a [`RateBook`].
    pub fn from_json_str(json: &str) -> Result<Self, CostError> {
        let raw: RatePackFile = serde_json::from_str(json)?;
        if raw.currency != "MYR" {
            return Err(CostError::InvalidRatePack {
                reason: format!("unsupported currency '{}' (expected 'MYR')", raw.currency),
            });
        }
        if raw.pack_id.trim().is_empty()
            || raw.edition.trim().is_empty()
            || raw.citation.trim().is_empty()
        {
            return Err(CostError::InvalidRatePack {
                reason: "pack_id, edition, and citation must be non-empty".to_owned(),
            });
        }

        for state in MalaysianState::ALL {
            match raw.state_factors_bps.get(&state) {
                Some(&bps) if bps > 0 => {}
                Some(&bps) => {
                    return Err(CostError::InvalidRatePack {
                        reason: format!("state factor for {state} must be > 0 (got {bps})"),
                    });
                }
                None => {
                    return Err(CostError::InvalidRatePack {
                        reason: format!("missing state factor for {state}"),
                    });
                }
            }
        }

        let mut items = BTreeMap::new();
        for item in raw.items {
            if item.code.trim().is_empty() {
                return Err(CostError::InvalidRatePack {
                    reason: "rate item code must be non-empty".to_owned(),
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
            if item.base_rate_sen < 0 {
                return Err(CostError::InvalidRatePack {
                    reason: format!(
                        "rate item '{}' has negative base_rate_sen {}",
                        item.code, item.base_rate_sen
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
            currency: raw.currency,
            state_factors_bps: raw.state_factors_bps,
            items,
        })
    }

    /// Loads the embedded JKR Jadual Kadar Harga sample building rate pack.
    pub fn default_jkr_building_pack() -> Result<Self, CostError> {
        Self::from_json_str(JKR_BUILDING_SAMPLE_JSON)
    }

    /// Loads the embedded MyCESMM2 (MS 2701:2018) sample civil rate pack.
    pub fn default_mycesmm2_civil_pack() -> Result<Self, CostError> {
        Self::from_json_str(MYCESMM2_CIVIL_SAMPLE_JSON)
    }

    /// Loads a combined rate book containing both JKR building and MyCESMM2 civil packs.
    pub fn default_malaysia_combined() -> Result<Self, CostError> {
        let mut combined = Self::default_jkr_building_pack()?;
        let civil = Self::default_mycesmm2_civil_pack()?;
        combined.merge(&civil)?;
        Ok(combined)
    }

    /// Merges items from `other` into `self`, rejecting duplicate conflicting rate codes.
    pub fn merge(&mut self, other: &Self) -> Result<(), CostError> {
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

    /// Returns the state-adjusted integer-sen rate for `code` in `state`.
    pub fn rate_sen_for(&self, code: &str, state: MalaysianState) -> Result<i64, CostError> {
        let item = self
            .items
            .get(code)
            .ok_or_else(|| CostError::UnknownRateCode {
                code: code.to_owned(),
            })?;
        let factor_bps =
            *self
                .state_factors_bps
                .get(&state)
                .ok_or_else(|| CostError::InvalidRatePack {
                    reason: format!("missing state factor for {state}"),
                })?;

        if factor_bps == 0 {
            return Err(CostError::InvalidRatePack {
                reason: format!("state factor for {state} must be > 0 bps"),
            });
        }

        let scaled =
            (i128::from(item.base_rate_sen) * i128::from(factor_bps) + BPS_HALF) / BPS_DENOMINATOR;
        i64::try_from(scaled).map_err(|_| CostError::InvalidRatePack {
            reason: format!("state-scaled rate overflows signed 64-bit sen for '{code}'"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{MalaysianState, RateBook};
    use crate::error::CostError;

    #[test]
    fn loads_embedded_jkr_and_mycesmm2_packs_with_all_16_states() -> Result<(), CostError> {
        let jkr = RateBook::default_jkr_building_pack()?;
        assert_eq!(jkr.state_factors_bps.len(), 16);
        assert!(jkr.get("JKR-CONC-G25").is_some());
        assert!(jkr.get("JKR-BRK-115").is_some());
        assert!(jkr.get("JKR-PAINT-EMUL").is_some());

        let civil = RateBook::default_mycesmm2_civil_pack()?;
        assert_eq!(civil.state_factors_bps.len(), 16);
        assert!(civil.get("MYC-E-CUT").is_some());
        assert!(civil.get("MYC-I-DN150-D1").is_some());
        assert!(civil.get("MYC-R-ACWC").is_some());
        assert!(civil.get("MYC-K-DRAIN-600").is_some());

        let combined = RateBook::default_malaysia_combined()?;
        assert!(combined.get("JKR-CONC-G25").is_some());
        assert!(combined.get("MYC-E-CUT").is_some());
        Ok(())
    }

    #[test]
    fn applies_state_factor_multipliers_deterministically() -> Result<(), CostError> {
        let jkr = RateBook::default_jkr_building_pack()?;
        let selangor = jkr.rate_sen_for("JKR-CONC-G25", MalaysianState::Selangor)?;
        let sarawak = jkr.rate_sen_for("JKR-CONC-G25", MalaysianState::Sarawak)?;
        let labuan = jkr.rate_sen_for("JKR-CONC-G25", MalaysianState::WpLabuan)?;

        assert_eq!(selangor, 34_500);
        assert_eq!(sarawak, 41_400);
        assert_eq!(labuan, 42_090);
        assert!(sarawak > selangor);

        assert!(matches!(
            jkr.rate_sen_for("NO-SUCH-CODE", MalaysianState::Selangor),
            Err(CostError::UnknownRateCode { .. })
        ));
        Ok(())
    }
}
