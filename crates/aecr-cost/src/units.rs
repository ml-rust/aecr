//! Measurement standards, configuration, currency codes, SI conversions, rebar masses, and integer minor-unit math.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::CostError;

const MICRO_SCALE: f64 = 1_000_000.0;
const MICRO_SCALE_I128: i128 = 1_000_000;
const MICRO_HALF_I128: i128 = 500_000;
const MAX_QUANTIFIABLE_VALUE: f64 = 1.0e12;

/// Default minimum opening or structural void area (`m2`) above which area is deducted.
pub const DEFAULT_OPENING_DEDUCTION_THRESHOLD_M2: f64 = 0.5;

/// Validated 3-letter uppercase ISO 4217 currency code (for example, `"USD"`, `"EUR"`, `"MYR"`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct CurrencyCode(
    /// Normalized uppercase 3-letter ISO 4217 currency code string.
    pub String,
);

impl CurrencyCode {
    /// Validates and normalizes a 3-letter ISO 4217 currency code to uppercase ASCII.
    pub fn new(code: impl AsRef<str>) -> Result<Self, CostError> {
        let normalized = code.as_ref().trim().to_ascii_uppercase();
        if normalized.len() != 3 || !normalized.bytes().all(|b| b.is_ascii_alphabetic()) {
            return Err(CostError::InvalidRatePack {
                reason: format!(
                    "invalid ISO 4217 currency code '{normalized}' (expected 3 ASCII letters)"
                ),
            });
        }
        Ok(Self(normalized))
    }

    /// Returns the neutral `"USD"` currency code.
    #[inline]
    pub fn usd() -> Self {
        Self("USD".to_owned())
    }

    /// Returns the uppercase 3-letter currency code string slice.
    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the ISO 4217 minor-unit decimal places (`0`, `2`, or `3`) for this currency.
    #[inline]
    pub fn decimals(&self) -> u8 {
        match self.0.to_ascii_uppercase().as_str() {
            "BIF" | "CLP" | "DJF" | "GNF" | "ISK" | "JPY" | "KMF" | "KRW" | "PYG" | "RWF"
            | "UGX" | "VND" | "VUV" | "XAF" | "XOF" | "XPF" => 0,
            "BHD" | "IQD" | "JOD" | "KWD" | "LYD" | "OMR" | "TND" => 3,
            _ => 2,
        }
    }
}

impl Default for CurrencyCode {
    fn default() -> Self {
        Self::usd()
    }
}

impl fmt::Display for CurrencyCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for CurrencyCode {
    #[inline]
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for CurrencyCode {
    type Err = CostError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl<'de> Deserialize<'de> for CurrencyCode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::new(&raw).map_err(serde::de::Error::custom)
    }
}

/// Configurable measurement rules applied during quantity takeoff.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeasurementConfig {
    /// Minimum opening or structural void area (`m2`) above which area is deducted.
    ///
    /// Openings with `area_m2 <= opening_deduction_threshold_m2` are kept.
    /// Defaults to `0.5` m2.
    pub opening_deduction_threshold_m2: f64,
}

impl Default for MeasurementConfig {
    fn default() -> Self {
        Self {
            opening_deduction_threshold_m2: DEFAULT_OPENING_DEDUCTION_THRESHOLD_M2,
        }
    }
}

impl MeasurementConfig {
    /// Creates a [`MeasurementConfig`] with a validated opening deduction threshold (`m2`).
    pub fn with_opening_deduction_threshold_m2(threshold_m2: f64) -> Result<Self, CostError> {
        let config = Self {
            opening_deduction_threshold_m2: threshold_m2,
        };
        config.validate()?;
        Ok(config)
    }

    /// Validates that measurement thresholds are finite and non-negative.
    pub fn validate(&self) -> Result<(), CostError> {
        if !self.opening_deduction_threshold_m2.is_finite()
            || self.opening_deduction_threshold_m2 < 0.0
        {
            return Err(CostError::InvalidGeometry {
                element_id: "measurement_config".to_owned(),
                reason: format!(
                    "opening_deduction_threshold_m2 must be finite and >= 0 (got {})",
                    self.opening_deduction_threshold_m2
                ),
            });
        }
        Ok(())
    }
}

/// Measurement standard applied when compiling geometry into Bill of Quantities items.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MeasurementStandard {
    /// Building measurement standards (for example, SMM2, NRM2, or CSI).
    Building,
    /// Civil engineering measurement standards (for example, MyCESMM2 or CESMM4).
    Civil,
    /// Custom or project-specific measurement standard identifier.
    Custom(String),
}

impl MeasurementStandard {
    /// Returns the human-readable standard name.
    #[inline]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Building => "Building",
            Self::Civil => "Civil",
            Self::Custom(name) => name.as_str(),
        }
    }
}

impl fmt::Display for MeasurementStandard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for MeasurementStandard {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct StandardVisitor;

        impl<'de> serde::de::Visitor<'de> for StandardVisitor {
            type Value = MeasurementStandard;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(
                    "a measurement standard string ('building', 'civil', or custom) \
                     or map {\"custom\": \"...\"}",
                )
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    return Err(E::custom("measurement standard must not be empty"));
                }
                if trimmed.eq_ignore_ascii_case("building") {
                    Ok(MeasurementStandard::Building)
                } else if trimmed.eq_ignore_ascii_case("civil") {
                    Ok(MeasurementStandard::Civil)
                } else {
                    Ok(MeasurementStandard::Custom(trimmed.to_owned()))
                }
            }

            fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
            where
                M: serde::de::MapAccess<'de>,
            {
                let Some(key) = map.next_key::<String>()? else {
                    return Err(serde::de::Error::custom(
                        "expected measurement standard string or {\"custom\": \"...\"}",
                    ));
                };
                if key != "custom" {
                    return Err(serde::de::Error::unknown_field(&key, &["custom"]));
                }
                let val: String = map.next_value()?;
                let trimmed = val.trim();
                if trimmed.is_empty() {
                    return Err(serde::de::Error::custom(
                        "custom measurement standard must not be empty",
                    ));
                }
                if map.next_key::<String>()?.is_some() {
                    return Err(serde::de::Error::custom(
                        "unexpected extra field in custom measurement standard",
                    ));
                }
                Ok(MeasurementStandard::Custom(trimmed.to_owned()))
            }
        }

        deserializer.deserialize_any(StandardVisitor)
    }
}

/// Canonical measurement units used in building and civil Bills of Quantities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeasureUnit {
    /// Linear meter (`m`).
    M,
    /// Square meter (`m2`).
    #[serde(rename = "m2")]
    M2,
    /// Cubic meter (`m3`).
    #[serde(rename = "m3")]
    M3,
    /// Kilogram (`kg`).
    Kg,
    /// Metric tonne (`tonne`, 1000 kg).
    Tonne,
    /// Enumerated count (`nr`).
    Nr,
    /// Lump or provisional sum (`sum`).
    Sum,
    /// Unmeasured item (`item`).
    Item,
}

impl MeasureUnit {
    /// Returns the canonical lowercase BOQ unit symbol.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::M => "m",
            Self::M2 => "m2",
            Self::M3 => "m3",
            Self::Kg => "kg",
            Self::Tonne => "tonne",
            Self::Nr => "nr",
            Self::Sum => "sum",
            Self::Item => "item",
        }
    }
}

impl fmt::Display for MeasureUnit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Converts millimeters (`mm`) to meters (`m`).
#[inline]
pub fn mm_to_m(mm: f64) -> f64 {
    mm / 1_000.0
}

/// Converts square millimeters (`mm2`) to square meters (`m2`).
#[inline]
pub fn mm2_to_m2(mm2: f64) -> f64 {
    mm2 / 1_000_000.0
}

/// Converts cubic millimeters (`mm3`) to cubic meters (`m3`).
#[inline]
pub fn mm3_to_m3(mm3: f64) -> f64 {
    mm3 / 1_000_000_000.0
}

/// Converts kilograms (`kg`) to metric tonnes (`tonne`).
#[inline]
pub fn kg_to_tonne(kg: f64) -> f64 {
    kg / 1_000.0
}

/// Returns the nominal mass per linear meter (`kg/m`) per ISO 6935-2 / BS 4449 / MS 146
/// (`6..=40 mm`).
pub fn rebar_nominal_mass_kg_per_m(diameter_mm: u32) -> Result<f64, CostError> {
    match diameter_mm {
        6 => Ok(0.222),
        8 => Ok(0.395),
        10 => Ok(0.617),
        12 => Ok(0.888),
        16 => Ok(1.58),
        20 => Ok(2.47),
        25 => Ok(3.85),
        32 => Ok(6.31),
        40 => Ok(9.86),
        _ => Err(CostError::InvalidGeometry {
            element_id: format!("rebar-dia-{diameter_mm}mm"),
            reason: format!(
                "unsupported reinforcing bar diameter {diameter_mm} mm \
                 (supported: 6, 8, 10, 12, 16, 20, 25, 32, 40 mm)"
            ),
        }),
    }
}

/// Deterministically rounds `val` to `dp` decimal places (`dp` clamped to `12`),
/// normalizing `-0.0`.
pub fn round_qty(val: f64, dp: u8) -> f64 {
    if !val.is_finite() {
        return val;
    }
    let factor = 10_f64.powi(i32::from(dp.min(12)));
    let rounded = (val * factor).round() / factor;
    if rounded == 0.0 { 0.0 } else { rounded }
}

/// Formats an integer minor-unit amount into a decimal string using `currency` minor-unit
/// precision (for example, `"1234.50"` for 2-decimal currencies, `"1234"` for `"JPY"`).
pub fn format_minor_units(minor: i64, currency: &CurrencyCode) -> String {
    let abs_minor = minor.unsigned_abs();
    let sign = if minor < 0 { "-" } else { "" };
    match currency.decimals() {
        0 => format!("{sign}{abs_minor}"),
        3 => {
            let major = abs_minor / 1_000;
            let frac = abs_minor % 1_000;
            format!("{sign}{major}.{frac:03}")
        }
        _ => {
            let major = abs_minor / 100;
            let frac = abs_minor % 100;
            format!("{sign}{major}.{frac:02}")
        }
    }
}

/// Computes `qty * rate_minor` rounded to nearest minor unit using integer `i128` arithmetic.
pub fn compute_amount_minor(qty: f64, rate_minor: i64) -> Result<i64, CostError> {
    if !qty.is_finite() || qty < 0.0 || qty > MAX_QUANTIFIABLE_VALUE {
        return Err(CostError::InvalidGeometry {
            element_id: "quantity".to_owned(),
            reason: format!("quantity {qty} must be finite, non-negative, and <= 1e12"),
        });
    }
    if rate_minor < 0 {
        return Err(CostError::InvalidRatePack {
            reason: format!("negative rate_minor {rate_minor} is not allowed"),
        });
    }

    let qty_micro = (qty * MICRO_SCALE).round() as i128;
    let numerator = qty_micro * i128::from(rate_minor);
    let rounded = (numerator + MICRO_HALF_I128) / MICRO_SCALE_I128;

    i64::try_from(rounded).map_err(|_| CostError::InvalidGeometry {
        element_id: "quantity".to_owned(),
        reason: format!("computed amount overflows signed 64-bit minor units for qty={qty}"),
    })
}

#[cfg(test)]
mod tests {
    use super::{
        CurrencyCode, MeasureUnit, MeasurementConfig, MeasurementStandard, compute_amount_minor,
        format_minor_units, kg_to_tonne, mm_to_m, mm2_to_m2, mm3_to_m3,
        rebar_nominal_mass_kg_per_m, round_qty,
    };
    use crate::error::CostError;

    #[test]
    fn si_conversions_and_rounding_are_exact() {
        assert!((mm_to_m(1_500.0) - 1.5).abs() < 1e-12);
        assert!((mm2_to_m2(500_000.0) - 0.5).abs() < 1e-12);
        assert!((mm3_to_m3(250_000_000.0) - 0.25).abs() < 1e-12);
        assert!((kg_to_tonne(2_750.0) - 2.75).abs() < 1e-12);

        assert!((round_qty(12.3456, 2) - 12.35).abs() < 1e-12);
        assert!((round_qty(-0.0001, 2) - 0.0).abs() < 1e-12);
        assert!(round_qty(-0.0001, 2).is_sign_positive());
        assert_ne!(MeasurementStandard::Building, MeasurementStandard::Civil);
        assert_eq!(MeasureUnit::M2.as_str(), "m2");
    }

    #[test]
    fn currency_code_validates_and_normalizes_iso_4217() -> Result<(), CostError> {
        let usd = CurrencyCode::default();
        assert_eq!(usd.as_str(), "USD");
        assert_eq!(usd.decimals(), 2);

        let myr = CurrencyCode::new(" myr ")?;
        assert_eq!(myr.as_str(), "MYR");
        assert_eq!(myr.decimals(), 2);

        let jpy = CurrencyCode::new("jpy")?;
        assert_eq!(jpy.as_str(), "JPY");
        assert_eq!(jpy.decimals(), 0);

        let kwd = CurrencyCode::new("KWD")?;
        assert_eq!(kwd.decimals(), 3);

        assert!(CurrencyCode::new("").is_err());
        assert!(CurrencyCode::new("US").is_err());
        assert!(CurrencyCode::new("USDD").is_err());
        assert!(CurrencyCode::new("US1").is_err());
        Ok(())
    }

    #[test]
    fn measurement_standard_and_config_round_trip() -> Result<(), CostError> {
        let cfg = MeasurementConfig::default();
        assert!((cfg.opening_deduction_threshold_m2 - 0.5).abs() < 1e-12);
        let custom_cfg = MeasurementConfig::with_opening_deduction_threshold_m2(1.25)?;
        assert!((custom_cfg.opening_deduction_threshold_m2 - 1.25).abs() < 1e-12);
        assert!(MeasurementConfig::with_opening_deduction_threshold_m2(-0.1).is_err());
        assert!(MeasurementConfig::with_opening_deduction_threshold_m2(f64::NAN).is_err());

        let custom = MeasurementStandard::Custom("NRM2".to_owned());
        let json = serde_json::to_string(&custom)?;
        let decoded: MeasurementStandard = serde_json::from_str(&json)?;
        assert_eq!(decoded, custom);

        let plain_custom: MeasurementStandard = serde_json::from_str("\"CSI\"")?;
        assert_eq!(plain_custom, MeasurementStandard::Custom("CSI".to_owned()));

        let building: MeasurementStandard = serde_json::from_str("\"building\"")?;
        assert_eq!(building, MeasurementStandard::Building);
        Ok(())
    }

    #[test]
    fn rebar_nominal_masses_match_standard_sizes() -> Result<(), CostError> {
        assert!((rebar_nominal_mass_kg_per_m(12)? - 0.888).abs() < 1e-12);
        assert!((rebar_nominal_mass_kg_per_m(16)? - 1.58).abs() < 1e-12);
        assert!((rebar_nominal_mass_kg_per_m(25)? - 3.85).abs() < 1e-12);

        assert!(matches!(
            rebar_nominal_mass_kg_per_m(13),
            Err(CostError::InvalidGeometry { .. })
        ));
        assert!(matches!(
            rebar_nominal_mass_kg_per_m(50),
            Err(CostError::InvalidGeometry { .. })
        ));
        Ok(())
    }

    #[test]
    fn integer_minor_arithmetic_eliminates_float_drift() -> Result<(), CostError> {
        let usd = CurrencyCode::usd();
        let myr = CurrencyCode::new("MYR")?;
        let jpy = CurrencyCode::new("JPY")?;
        let kwd = CurrencyCode::new("KWD")?;

        assert_eq!(compute_amount_minor(10.25, 34_500)?, 353_625);
        assert_eq!(compute_amount_minor(0.05328, 410_000)?, 21_845);
        assert_eq!(compute_amount_minor(0.0, 410_000)?, 0);

        assert_eq!(format_minor_units(353_625, &usd), "3536.25");
        assert_eq!(format_minor_units(5, &myr), "0.05");
        assert_eq!(format_minor_units(-12_345, &usd), "-123.45");
        assert_eq!(format_minor_units(i64::MIN, &usd), "-92233720368547758.08");
        assert_eq!(format_minor_units(15_000, &jpy), "15000");
        assert_eq!(format_minor_units(-250, &jpy), "-250");
        assert_eq!(format_minor_units(1_005, &kwd), "1.005");

        assert!(matches!(
            compute_amount_minor(-1.0, 100),
            Err(CostError::InvalidGeometry { .. })
        ));
        assert!(matches!(
            compute_amount_minor(f64::NAN, 100),
            Err(CostError::InvalidGeometry { .. })
        ));
        assert!(matches!(
            compute_amount_minor(1.0, -50),
            Err(CostError::InvalidRatePack { .. })
        ));
        Ok(())
    }
}
