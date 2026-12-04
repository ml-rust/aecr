//! Measurement standards, SI unit conversions, MS 146 rebar masses, and integer-sen MYR math.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::CostError;

const MICRO_SCALE: f64 = 1_000_000.0;
const MICRO_SCALE_I128: i128 = 1_000_000;
const MICRO_HALF_I128: i128 = 500_000;
const MAX_QUANTIFIABLE_VALUE: f64 = 1.0e12;

/// Measurement standard applied when compiling geometry into Bill of Quantities items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeasurementStandard {
    /// Malaysian Standard Method of Measurement of Building Works (SMM2).
    Smm2,
    /// Malaysian Civil Engineering Standard Method of Measurement (MyCESMM2 / MS 2701).
    #[serde(rename = "mycesmm2")]
    MyCesmm2,
}

impl MeasurementStandard {
    /// Returns the human-readable standard name.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Smm2 => "SMM2",
            Self::MyCesmm2 => "MyCESMM2",
        }
    }
}

impl fmt::Display for MeasurementStandard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Canonical measurement units used in SMM2 and MyCESMM2 Bills of Quantities.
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

/// Returns the nominal mass per linear meter (`kg/m`) per MS 146 / BS 4449 Table 2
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
                "unsupported MS 146 / BS 4449 bar diameter {diameter_mm} mm \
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

/// Formats an integer-sen amount into an exact MYR currency string
/// (for example, `"MYR 123.45"`).
pub fn format_myr_from_sen(sen: i64) -> String {
    let abs_sen = sen.unsigned_abs();
    let ringgit = abs_sen / 100;
    let cents = abs_sen % 100;
    if sen < 0 {
        format!("-MYR {ringgit}.{cents:02}")
    } else {
        format!("MYR {ringgit}.{cents:02}")
    }
}

/// Computes `qty * rate_sen` rounded to nearest sen using integer-sen `i128` arithmetic.
pub fn compute_amount_sen(qty: f64, rate_sen: i64) -> Result<i64, CostError> {
    if !qty.is_finite() || qty < 0.0 || qty > MAX_QUANTIFIABLE_VALUE {
        return Err(CostError::InvalidGeometry {
            element_id: "quantity".to_owned(),
            reason: format!("quantity {qty} must be finite, non-negative, and <= 1e12"),
        });
    }
    if rate_sen < 0 {
        return Err(CostError::InvalidRatePack {
            reason: format!("negative rate_sen {rate_sen} is not allowed"),
        });
    }

    let qty_micro = (qty * MICRO_SCALE).round() as i128;
    let numerator = qty_micro * i128::from(rate_sen);
    let rounded = (numerator + MICRO_HALF_I128) / MICRO_SCALE_I128;

    i64::try_from(rounded).map_err(|_| CostError::InvalidGeometry {
        element_id: "quantity".to_owned(),
        reason: format!("computed amount overflows signed 64-bit sen for qty={qty}"),
    })
}

#[cfg(test)]
mod tests {
    use super::{
        MeasureUnit, MeasurementStandard, compute_amount_sen, format_myr_from_sen, kg_to_tonne,
        mm_to_m, mm2_to_m2, mm3_to_m3, rebar_nominal_mass_kg_per_m, round_qty,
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
        assert_ne!(MeasurementStandard::Smm2, MeasurementStandard::MyCesmm2);
        assert_eq!(MeasureUnit::M2.as_str(), "m2");
    }

    #[test]
    fn ms146_rebar_nominal_masses_match_standard_sizes() -> Result<(), CostError> {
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
    fn integer_sen_arithmetic_eliminates_float_drift() -> Result<(), CostError> {
        assert_eq!(compute_amount_sen(10.25, 34_500)?, 353_625);
        assert_eq!(compute_amount_sen(0.05328, 410_000)?, 21_845);
        assert_eq!(compute_amount_sen(0.0, 410_000)?, 0);

        assert_eq!(format_myr_from_sen(353_625), "MYR 3536.25");
        assert_eq!(format_myr_from_sen(5), "MYR 0.05");
        assert_eq!(format_myr_from_sen(-12_345), "-MYR 123.45");
        assert_eq!(format_myr_from_sen(i64::MIN), "-MYR 92233720368547758.08");

        assert!(matches!(
            compute_amount_sen(-1.0, 100),
            Err(CostError::InvalidGeometry { .. })
        ));
        assert!(matches!(
            compute_amount_sen(f64::NAN, 100),
            Err(CostError::InvalidGeometry { .. })
        ));
        assert!(matches!(
            compute_amount_sen(1.0, -50),
            Err(CostError::InvalidRatePack { .. })
        ));
        Ok(())
    }
}
