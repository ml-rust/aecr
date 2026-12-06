//! Parametric 3D reinforcing bar cages and BS 8666:2020 Bar Bending Schedule (BBS) compiler.

use std::collections::BTreeMap;
use std::f64::consts::FRAC_PI_4;
use std::fmt;
use std::fmt::Write as _;

use aecr_pig::ElementGuid;
use serde::{Deserialize, Serialize};

use crate::element::{ElementInput, ElementKind, RebarTakeoff};
use crate::error::CostError;
use crate::units::{kg_to_tonne, round_qty};

/// Minimum supported nominal reinforcing bar diameter in millimeters (`6 mm`).
pub const MIN_BAR_DIAMETER_MM: u16 = 6;

/// Maximum supported nominal reinforcing bar diameter in millimeters (`50 mm`).
pub const MAX_BAR_DIAMETER_MM: u16 = 50;

/// BS 4449 / ISO 6935-2 nominal steel density (`7850 kg/m3`).
const STEEL_DENSITY_KG_PER_M3: f64 = 7_850.0;

/// BS 8666:2020 Clause 7.3 cutting length rounding increment in millimeters (`25 mm`).
const CUTTING_LENGTH_ROUNDING_MM: f64 = 25.0;

/// Floating-point guard subtracted before `ceil()` to avoid bumping exact 25 mm multiples.
const ROUNDING_EPSILON_MM: f64 = 1.0e-9;

/// Standard CSV header for BS 8666:2020 bar bending schedules.
const BBS_CSV_HEADER: &str = "member_ref,bar_mark,type_size,num_members,bars_per_member,\
total_bars,cutting_length_mm,shape_code,a_mm,b_mm,c_mm,total_length_m,total_mass_kg";

/// Reinforcing steel grade per BS 4449 / BS 8666:2020 Table 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum RebarGrade {
    /// Grade B500A ribbed bar (BS 8666 notation `"H"`).
    B500A,
    /// Grade B500B high-ductility ribbed bar (BS 8666 notation `"B"`).
    B500B,
    /// Grade B500C seismic-ductility ribbed bar (BS 8666 notation `"C"`).
    B500C,
    /// Grade S250 plain round mild steel bar (BS 8666 notation `"R"`).
    S250,
}

impl RebarGrade {
    /// Returns the BS 8666:2020 single-letter bar type prefix (`"H"`, `"B"`, `"C"`, or `"R"`).
    #[inline]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::B500A => "H",
            Self::B500B => "B",
            Self::B500C => "C",
            Self::S250 => "R",
        }
    }

    /// Returns the BS 4449 / BS 8666:2020 steel grade designation (`"B500A"`, `"B500B"`,
    /// `"B500C"`, or `"S250"`).
    #[inline]
    pub const fn steel_grade(&self) -> &'static str {
        match self {
            Self::B500A => "B500A",
            Self::B500B => "B500B",
            Self::B500C => "B500C",
            Self::S250 => "S250",
        }
    }
}

impl fmt::Display for RebarGrade {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

/// Standard BS 8666:2020 bar shape codes and leg dimensions in millimeters (`mm`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "shape_code", rename_all = "snake_case")]
pub enum Bs8666ShapeCode {
    /// Shape 00 — straight bar (`L = A`).
    Shape00 {
        /// Straight length `A` in millimeters (`mm`).
        a_mm: f64,
    },
    /// Shape 11 — L-bar with one 90-degree bend (`L = A + B - 0.5r - d`).
    Shape11 {
        /// Primary leg `A` in millimeters (`mm`).
        a_mm: f64,
        /// Bent leg `B` in millimeters (`mm`).
        b_mm: f64,
    },
    /// Shape 21 — U-bar with two 90-degree bends (`L = A + B + C - r - 2d`).
    Shape21 {
        /// First leg `A` in millimeters (`mm`).
        a_mm: f64,
        /// Web leg `B` in millimeters (`mm`).
        b_mm: f64,
        /// Return leg `C` in millimeters (`mm`).
        c_mm: f64,
    },
    /// Shape 51 — closed rectangular link/stirrup with 135-degree seismic hooks
    /// (`L = 2(A + B) + 20d`, accounting for two `10d` seismic hook anchorages).
    Shape51 {
        /// Link external width `A` in millimeters (`mm`).
        a_mm: f64,
        /// Link external depth `B` in millimeters (`mm`).
        b_mm: f64,
    },
}

impl Bs8666ShapeCode {
    /// Returns the two-digit BS 8666:2020 shape code string (`"00"`, `"11"`, `"21"`, or `"51"`).
    #[inline]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Shape00 { .. } => "00",
            Self::Shape11 { .. } => "11",
            Self::Shape21 { .. } => "21",
            Self::Shape51 { .. } => "51",
        }
    }

    /// Returns the `(a_mm, b_mm, c_mm)` dimension tuple for schedule tabulation.
    #[inline]
    pub const fn dimensions_mm(&self) -> (f64, Option<f64>, Option<f64>) {
        match *self {
            Self::Shape00 { a_mm } => (a_mm, None, None),
            Self::Shape11 { a_mm, b_mm } | Self::Shape51 { a_mm, b_mm } => (a_mm, Some(b_mm), None),
            Self::Shape21 { a_mm, b_mm, c_mm } => (a_mm, Some(b_mm), Some(c_mm)),
        }
    }
}

/// Parametric reinforcement bar schedule input entry for one structural member bar mark.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RebarEntry {
    /// Structural member reference (for example, `"C1"` or `"B101"`).
    pub member_ref: String,
    /// Bar mark identifier within the member (for example, `"01"` or `"02"`).
    pub bar_mark: String,
    /// Steel reinforcement grade per BS 4449 / BS 8666.
    pub grade: RebarGrade,
    /// Nominal bar diameter in millimeters (`6..=50 mm`).
    pub diameter_mm: u16,
    /// BS 8666 shape code and bending dimensions.
    pub shape: Bs8666ShapeCode,
    /// Number of identical structural members.
    pub num_members: u32,
    /// Number of bars of this mark in each member.
    pub bars_per_member: u32,
}

/// Compiled BS 8666:2020 Bar Bending Schedule line item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BbsLine {
    /// Structural member reference.
    pub member_ref: String,
    /// Bar mark identifier within the member.
    pub bar_mark: String,
    /// Combined grade prefix and nominal diameter (for example, `"B16"` or `"H20"`).
    pub type_size: String,
    /// Number of identical structural members.
    pub num_members: u32,
    /// Number of bars per member.
    pub bars_per_member: u32,
    /// Total bar count (`num_members * bars_per_member`).
    pub total_bars: u32,
    /// Rounded cutting length per bar in millimeters (rounded up to nearest `25 mm`).
    pub cutting_length_mm: u32,
    /// Two-digit BS 8666:2020 shape code (`"00"`, `"11"`, `"21"`, `"51"`).
    pub shape_code: String,
    /// Leg dimension `A` in millimeters (`mm`).
    pub a_mm: f64,
    /// Optional leg dimension `B` in millimeters (`mm`).
    pub b_mm: Option<f64>,
    /// Optional leg dimension `C` in millimeters (`mm`).
    pub c_mm: Option<f64>,
    /// Total cutting length across all bars in meters (`m`).
    pub total_length_m: f64,
    /// Total nominal steel mass across all bars in kilograms (`kg`).
    pub total_mass_kg: f64,
}

/// Complete compiled BS 8666:2020 Bar Bending Schedule (BBS) with mass summaries by bar diameter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BarBendingSchedule {
    /// Project or structural package name.
    pub project_name: String,
    /// Compiled BS 8666 schedule lines in input order.
    pub lines: Vec<BbsLine>,
    /// Total reinforcement mass across all lines in kilograms (`kg`).
    pub total_mass_kg: f64,
    /// Total reinforcement mass across all lines in metric tonnes (`tonne`).
    pub total_tonnes: f64,
    /// Aggregated reinforcement mass in kilograms keyed by nominal bar diameter (`mm`).
    pub mass_by_diameter_kg: BTreeMap<u16, f64>,
}

pub(crate) fn ensure_positive_dim(
    element_id: &str,
    field: &str,
    value: f64,
) -> Result<f64, CostError> {
    if !value.is_finite() || value <= 0.0 {
        return Err(CostError::InvalidGeometry {
            element_id: element_id.to_owned(),
            reason: format!("{field} must be finite and > 0 (got {value})"),
        });
    }
    Ok(value)
}

pub(crate) fn validate_diameter_mm(diameter_mm: u16) -> Result<f64, CostError> {
    if !(MIN_BAR_DIAMETER_MM..=MAX_BAR_DIAMETER_MM).contains(&diameter_mm) {
        return Err(CostError::InvalidGeometry {
            element_id: format!("rebar-dia-{diameter_mm}mm"),
            reason: format!(
                "unsupported bar diameter {diameter_mm} mm (expected {MIN_BAR_DIAMETER_MM}..={MAX_BAR_DIAMETER_MM} mm)"
            ),
        });
    }
    Ok(f64::from(diameter_mm))
}

/// Returns the BS 8666:2020 Table 2 / Table 3 minimum bending mandrel radius `r` (`mm`).
///
/// Uses `r = 2.0 * d` for `d <= 16 mm` and `r = 3.5 * d` for `d >= 20 mm` (also applying the
/// conservative `3.5 * d` rule for intermediate diameters `17..=19 mm`). Rejects diameters
/// outside `6..=50 mm`.
pub fn min_mandrel_radius_mm(diameter_mm: u16) -> Result<f64, CostError> {
    let d = validate_diameter_mm(diameter_mm)?;
    if diameter_mm <= 16 {
        Ok(2.0 * d)
    } else {
        Ok(3.5 * d)
    }
}

fn ensure_positive_shape_dim(
    shape: &Bs8666ShapeCode,
    diameter_mm: u16,
    field: &str,
    value: f64,
) -> Result<f64, CostError> {
    if !value.is_finite() || value <= 0.0 {
        let id = format!("shape-{}-d{diameter_mm}", shape.code());
        return ensure_positive_dim(&id, field, value);
    }
    Ok(value)
}

/// Computes the BS 8666:2020 nominal cutting length in millimeters, rounded up to the nearest
/// `25 mm` per Clause 7.3.
///
/// Exact formulas before rounding:
/// - `Shape00`: `L = A`
/// - `Shape11`: `L = A + B - 0.5 * r - d`
/// - `Shape21`: `L = A + B + C - r - 2 * d`
/// - `Shape51`: `L = 2 * (A + B) + 20 * d` (closed rectangular link with 135-degree seismic hooks)
pub fn cutting_length_mm(shape: &Bs8666ShapeCode, diameter_mm: u16) -> Result<u32, CostError> {
    let r = min_mandrel_radius_mm(diameter_mm)?;
    let d = f64::from(diameter_mm);

    let raw_mm = match *shape {
        Bs8666ShapeCode::Shape00 { a_mm } => {
            ensure_positive_shape_dim(shape, diameter_mm, "a_mm", a_mm)?
        }
        Bs8666ShapeCode::Shape11 { a_mm, b_mm } => {
            let a = ensure_positive_shape_dim(shape, diameter_mm, "a_mm", a_mm)?;
            let b = ensure_positive_shape_dim(shape, diameter_mm, "b_mm", b_mm)?;
            a + b - 0.5 * r - d
        }
        Bs8666ShapeCode::Shape21 { a_mm, b_mm, c_mm } => {
            let a = ensure_positive_shape_dim(shape, diameter_mm, "a_mm", a_mm)?;
            let b = ensure_positive_shape_dim(shape, diameter_mm, "b_mm", b_mm)?;
            let c = ensure_positive_shape_dim(shape, diameter_mm, "c_mm", c_mm)?;
            a + b + c - r - 2.0 * d
        }
        Bs8666ShapeCode::Shape51 { a_mm, b_mm } => {
            let a = ensure_positive_shape_dim(shape, diameter_mm, "a_mm", a_mm)?;
            let b = ensure_positive_shape_dim(shape, diameter_mm, "b_mm", b_mm)?;
            2.0 * (a + b) + 20.0 * d
        }
    };

    if !raw_mm.is_finite() || raw_mm <= 0.0 {
        return Err(CostError::InvalidGeometry {
            element_id: format!("shape-{}-d{diameter_mm}", shape.code()),
            reason: format!(
                "computed cutting length {raw_mm} mm must be finite and > 0 after bend deductions"
            ),
        });
    }

    let rounded = ((raw_mm - ROUNDING_EPSILON_MM).max(0.0) / CUTTING_LENGTH_ROUNDING_MM).ceil()
        * CUTTING_LENGTH_ROUNDING_MM;
    if !rounded.is_finite() || rounded <= 0.0 || rounded > f64::from(u32::MAX) {
        return Err(CostError::InvalidGeometry {
            element_id: format!("shape-{}-d{diameter_mm}", shape.code()),
            reason: format!("rounded cutting length {rounded} mm overflows u32"),
        });
    }

    Ok(rounded as u32)
}

/// Returns the BS 4449 nominal steel bar mass per linear meter (`kg/m`) from
/// `rho_steel = 7850 kg/m3`: `m = (pi / 4) * (d / 1000)^2 * 7850 = 0.00616537558 * d^2`.
///
/// Rejects diameters outside `6..=50 mm`.
pub fn nominal_mass_kg_per_m(diameter_mm: u16) -> Result<f64, CostError> {
    let d_mm = validate_diameter_mm(diameter_mm)?;
    let d_m = d_mm * 1.0e-3;
    Ok(FRAC_PI_4 * d_m * d_m * STEEL_DENSITY_KG_PER_M3)
}

/// Compiles a slice of [`RebarEntry`] records into a [`BarBendingSchedule`].
pub fn compile_bbs(
    project_name: &str,
    entries: &[RebarEntry],
) -> Result<BarBendingSchedule, CostError> {
    let mut lines = Vec::with_capacity(entries.len());
    let mut mass_by_diameter_kg: BTreeMap<u16, f64> = BTreeMap::new();
    let mut total_mass_kg = 0.0;

    for entry in entries {
        let member_ref = entry.member_ref.trim();
        let bar_mark = entry.bar_mark.trim();
        if member_ref.is_empty() || bar_mark.is_empty() {
            return Err(CostError::InvalidGeometry {
                element_id: format!("{member_ref}-{bar_mark}"),
                reason: "member_ref and bar_mark must be non-empty".to_owned(),
            });
        }

        if entry.num_members == 0 || entry.bars_per_member == 0 {
            return Err(CostError::InvalidGeometry {
                element_id: format!("{member_ref}-{bar_mark}"),
                reason: "num_members and bars_per_member must both be > 0".to_owned(),
            });
        }

        let total_bars = entry
            .num_members
            .checked_mul(entry.bars_per_member)
            .ok_or_else(|| CostError::InvalidGeometry {
                element_id: format!("{member_ref}-{bar_mark}"),
                reason: "num_members * bars_per_member overflows u32".to_owned(),
            })?;

        let cut_mm = cutting_length_mm(&entry.shape, entry.diameter_mm)?;
        let unit_mass = nominal_mass_kg_per_m(entry.diameter_mm)?;
        let line_length_m = f64::from(total_bars) * (f64::from(cut_mm) / 1_000.0);
        let line_mass_kg = line_length_m * unit_mass;

        let (a_mm, b_mm, c_mm) = entry.shape.dimensions_mm();
        let type_size = format!("{}{}", entry.grade.code(), entry.diameter_mm);

        *mass_by_diameter_kg.entry(entry.diameter_mm).or_insert(0.0) += line_mass_kg;
        total_mass_kg += line_mass_kg;

        lines.push(BbsLine {
            member_ref: member_ref.to_owned(),
            bar_mark: bar_mark.to_owned(),
            type_size,
            num_members: entry.num_members,
            bars_per_member: entry.bars_per_member,
            total_bars,
            cutting_length_mm: cut_mm,
            shape_code: entry.shape.code().to_owned(),
            a_mm,
            b_mm,
            c_mm,
            total_length_m: round_qty(line_length_m, 6),
            total_mass_kg: round_qty(line_mass_kg, 6),
        });
    }

    for mass in mass_by_diameter_kg.values_mut() {
        *mass = round_qty(*mass, 6);
    }

    let rounded_total_kg = round_qty(total_mass_kg, 6);
    let total_tonnes = round_qty(kg_to_tonne(total_mass_kg), 6);

    Ok(BarBendingSchedule {
        project_name: project_name.to_owned(),
        lines,
        total_mass_kg: rounded_total_kg,
        total_tonnes,
        mass_by_diameter_kg,
    })
}

/// Generates a parametric 3D reinforced concrete column reinforcement cage.
///
/// Emits:
/// - Bar mark `"01"`: longitudinal straight bars (`Shape00`, `a_mm = height_mm - 2 * cover_mm`)
/// - Bar mark `"02"`: closed rectangular seismic links (`Shape51`,
///   `a_mm = width_mm - 2 * cover_mm`, `b_mm = depth_mm - 2 * cover_mm`),
///   spaced at `link_spacing_mm` along the clear column height (`floor(clear_h / spacing) + 1`).
#[allow(clippy::too_many_arguments)]
pub fn generate_column_cage(
    member_ref: &str,
    width_mm: f64,
    depth_mm: f64,
    height_mm: f64,
    cover_mm: f64,
    main_dia_mm: u16,
    main_count: u32,
    link_dia_mm: u16,
    link_spacing_mm: f64,
) -> Result<Vec<RebarEntry>, CostError> {
    let member_ref = member_ref.trim();
    if member_ref.is_empty() {
        return Err(CostError::InvalidGeometry {
            element_id: "column-cage".to_owned(),
            reason: "member_ref must be non-empty".to_owned(),
        });
    }

    let width = ensure_positive_dim(member_ref, "width_mm", width_mm)?;
    let depth = ensure_positive_dim(member_ref, "depth_mm", depth_mm)?;
    let height = ensure_positive_dim(member_ref, "height_mm", height_mm)?;
    let cover = ensure_positive_dim(member_ref, "cover_mm", cover_mm)?;
    let spacing = ensure_positive_dim(member_ref, "link_spacing_mm", link_spacing_mm)?;

    if main_count < 4 {
        return Err(CostError::InvalidGeometry {
            element_id: member_ref.to_owned(),
            reason: format!("column main_count must be >= 4 (got {main_count})"),
        });
    }

    validate_diameter_mm(main_dia_mm)?;
    validate_diameter_mm(link_dia_mm)?;

    let link_a_mm = width - 2.0 * cover;
    let link_b_mm = depth - 2.0 * cover;
    let clear_h_mm = height - 2.0 * cover;

    ensure_positive_dim(member_ref, "width_mm - 2*cover_mm", link_a_mm)?;
    ensure_positive_dim(member_ref, "depth_mm - 2*cover_mm", link_b_mm)?;
    ensure_positive_dim(member_ref, "height_mm - 2*cover_mm", clear_h_mm)?;

    let link_count = compute_link_count(member_ref, clear_h_mm, spacing)?;

    Ok(vec![
        RebarEntry {
            member_ref: member_ref.to_owned(),
            bar_mark: "01".to_owned(),
            grade: RebarGrade::B500B,
            diameter_mm: main_dia_mm,
            shape: Bs8666ShapeCode::Shape00 { a_mm: clear_h_mm },
            num_members: 1,
            bars_per_member: main_count,
        },
        RebarEntry {
            member_ref: member_ref.to_owned(),
            bar_mark: "02".to_owned(),
            grade: RebarGrade::B500B,
            diameter_mm: link_dia_mm,
            shape: Bs8666ShapeCode::Shape51 {
                a_mm: link_a_mm,
                b_mm: link_b_mm,
            },
            num_members: 1,
            bars_per_member: link_count,
        },
    ])
}

/// Generates a parametric 3D reinforced concrete beam reinforcement cage.
///
/// Emits:
/// - Bar mark `"01"`: top longitudinal anchored L-bars (`Shape11`,
///   `a_mm = span_mm - 2 * cover_mm`, `b_mm = min(12 * top_dia_mm, depth_mm - 2 * cover_mm)`)
/// - Bar mark `"02"`: bottom longitudinal anchored L-bars (`Shape11`,
///   `a_mm = span_mm - 2 * cover_mm`, `b_mm = min(12 * bot_dia_mm, depth_mm - 2 * cover_mm)`)
/// - Bar mark `"03"`: closed rectangular stirrups (`Shape51`,
///   `a_mm = width_mm - 2 * cover_mm`, `b_mm = depth_mm - 2 * cover_mm`),
///   spaced at `link_spacing_mm` along the clear span (`floor(clear_span / spacing) + 1`).
#[allow(clippy::too_many_arguments)]
pub fn generate_beam_cage(
    member_ref: &str,
    width_mm: f64,
    depth_mm: f64,
    span_mm: f64,
    cover_mm: f64,
    top_dia_mm: u16,
    top_count: u32,
    bot_dia_mm: u16,
    bot_count: u32,
    link_dia_mm: u16,
    link_spacing_mm: f64,
) -> Result<Vec<RebarEntry>, CostError> {
    let member_ref = member_ref.trim();
    if member_ref.is_empty() {
        return Err(CostError::InvalidGeometry {
            element_id: "beam-cage".to_owned(),
            reason: "member_ref must be non-empty".to_owned(),
        });
    }

    let width = ensure_positive_dim(member_ref, "width_mm", width_mm)?;
    let depth = ensure_positive_dim(member_ref, "depth_mm", depth_mm)?;
    let span = ensure_positive_dim(member_ref, "span_mm", span_mm)?;
    let cover = ensure_positive_dim(member_ref, "cover_mm", cover_mm)?;
    let spacing = ensure_positive_dim(member_ref, "link_spacing_mm", link_spacing_mm)?;

    if top_count == 0 || bot_count == 0 {
        return Err(CostError::InvalidGeometry {
            element_id: member_ref.to_owned(),
            reason: "beam top_count and bot_count must both be > 0".to_owned(),
        });
    }

    validate_diameter_mm(top_dia_mm)?;
    validate_diameter_mm(bot_dia_mm)?;
    validate_diameter_mm(link_dia_mm)?;

    let link_a_mm = width - 2.0 * cover;
    let link_b_mm = depth - 2.0 * cover;
    let clear_span_mm = span - 2.0 * cover;

    ensure_positive_dim(member_ref, "width_mm - 2*cover_mm", link_a_mm)?;
    ensure_positive_dim(member_ref, "depth_mm - 2*cover_mm", link_b_mm)?;
    ensure_positive_dim(member_ref, "span_mm - 2*cover_mm", clear_span_mm)?;

    let top_bob_mm = (12.0 * f64::from(top_dia_mm)).min(link_b_mm);
    let bot_bob_mm = (12.0 * f64::from(bot_dia_mm)).min(link_b_mm);
    let link_count = compute_link_count(member_ref, clear_span_mm, spacing)?;

    Ok(vec![
        RebarEntry {
            member_ref: member_ref.to_owned(),
            bar_mark: "01".to_owned(),
            grade: RebarGrade::B500B,
            diameter_mm: top_dia_mm,
            shape: Bs8666ShapeCode::Shape11 {
                a_mm: clear_span_mm,
                b_mm: top_bob_mm,
            },
            num_members: 1,
            bars_per_member: top_count,
        },
        RebarEntry {
            member_ref: member_ref.to_owned(),
            bar_mark: "02".to_owned(),
            grade: RebarGrade::B500B,
            diameter_mm: bot_dia_mm,
            shape: Bs8666ShapeCode::Shape11 {
                a_mm: clear_span_mm,
                b_mm: bot_bob_mm,
            },
            num_members: 1,
            bars_per_member: bot_count,
        },
        RebarEntry {
            member_ref: member_ref.to_owned(),
            bar_mark: "03".to_owned(),
            grade: RebarGrade::B500B,
            diameter_mm: link_dia_mm,
            shape: Bs8666ShapeCode::Shape51 {
                a_mm: link_a_mm,
                b_mm: link_b_mm,
            },
            num_members: 1,
            bars_per_member: link_count,
        },
    ])
}

fn compute_link_count(
    member_ref: &str,
    clear_len_mm: f64,
    spacing_mm: f64,
) -> Result<u32, CostError> {
    let intervals = (clear_len_mm / spacing_mm).floor();
    let count_f64 = intervals + 1.0;
    if !count_f64.is_finite() || count_f64 < 1.0 || count_f64 > f64::from(u32::MAX) {
        return Err(CostError::InvalidGeometry {
            element_id: member_ref.to_owned(),
            reason: format!("computed link count {count_f64} overflows u32"),
        });
    }
    Ok(count_f64 as u32)
}

fn push_csv_field(out: &mut String, field: &str) {
    if field.contains([',', '"', '\n', '\r']) {
        out.push('"');
        for ch in field.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
    } else {
        out.push_str(field);
    }
}

fn push_opt_mm(out: &mut String, value: Option<f64>) {
    if let Some(v) = value {
        let _ = write!(out, "{:.1}", round_qty(v, 3));
    }
}

/// Formats a [`BarBendingSchedule`] as a deterministic RFC 4180 BS 8666:2020 tabular CSV schedule.
pub fn bbs_to_csv(bbs: &BarBendingSchedule) -> String {
    let mut out = String::with_capacity(BBS_CSV_HEADER.len() + 1 + bbs.lines.len() * 96);
    out.push_str(BBS_CSV_HEADER);
    out.push('\n');

    for line in &bbs.lines {
        push_csv_field(&mut out, &line.member_ref);
        out.push(',');
        push_csv_field(&mut out, &line.bar_mark);
        out.push(',');
        push_csv_field(&mut out, &line.type_size);
        let _ = write!(
            out,
            ",{},{},{},{},",
            line.num_members, line.bars_per_member, line.total_bars, line.cutting_length_mm
        );
        push_csv_field(&mut out, &line.shape_code);
        let _ = write!(out, ",{:.1},", round_qty(line.a_mm, 3));
        push_opt_mm(&mut out, line.b_mm);
        out.push(',');
        push_opt_mm(&mut out, line.c_mm);
        let _ = writeln!(
            out,
            ",{:.3},{:.3}",
            round_qty(line.total_length_m, 3),
            round_qty(line.total_mass_kg, 3)
        );
    }

    out
}

/// Converts a compiled [`BarBendingSchedule`] into [`ElementInput`] items ready to feed directly
/// into [`BoqCompiler::compile`](crate::boq::BoqCompiler::compile).
///
/// Each [`BbsLine`] becomes one [`ElementKind::Rebar`] input with `lap_factor = 1.0`,
/// `bar_length_m = cutting_length_mm / 1000.0`, and `global_id = Some(source_guid)`.
pub fn bbs_to_quantity_items(
    bbs: &BarBendingSchedule,
    rate_code: &str,
    source_guid: ElementGuid,
) -> Vec<ElementInput> {
    bbs.lines
        .iter()
        .filter_map(|line| {
            let dia_str = line
                .type_size
                .trim_start_matches(|c: char| c.is_ascii_alphabetic());
            let bar_diameter_mm = dia_str.parse::<u32>().ok()?;
            Some(ElementInput {
                element_id: format!("{}-{}", line.member_ref, line.bar_mark),
                node_id: None,
                global_id: Some(source_guid.clone()),
                rate_code: rate_code.to_owned(),
                description: String::new(),
                kind: ElementKind::Rebar(RebarTakeoff {
                    bar_diameter_mm,
                    bar_length_m: f64::from(line.cutting_length_mm) / 1_000.0,
                    bar_count: line.total_bars,
                    lap_factor: 1.0,
                }),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use aecr_pig::ElementGuid;

    use super::{
        Bs8666ShapeCode, RebarEntry, RebarGrade, bbs_to_csv, bbs_to_quantity_items, compile_bbs,
        cutting_length_mm, generate_beam_cage, generate_column_cage, min_mandrel_radius_mm,
        nominal_mass_kg_per_m,
    };
    use crate::boq::BoqCompiler;
    use crate::error::CostError;
    use crate::rates::{RateBook, RegionCode};

    #[test]
    fn bs4449_nominal_mass_matches_standard_values() -> Result<(), CostError> {
        let expected = [
            (10_u16, 0.617_f64),
            (12, 0.888),
            (16, 1.578),
            (20, 2.466),
            (25, 3.853),
            (32, 6.313),
        ];
        for (dia, ref_mass) in expected {
            let mass = nominal_mass_kg_per_m(dia)?;
            let err = (mass - ref_mass).abs();
            assert!(
                err < 0.002,
                "H{dia}: expected {ref_mass} kg/m, got {mass:.6} kg/m (err={err:.6})"
            );
        }
        assert!(nominal_mass_kg_per_m(5).is_err());
        assert!(nominal_mass_kg_per_m(52).is_err());
        Ok(())
    }

    #[test]
    fn bs8666_mandrel_radius_jump_at_16mm_vs_20mm() -> Result<(), CostError> {
        assert!((min_mandrel_radius_mm(10)? - 20.0).abs() < 1e-12);
        assert!((min_mandrel_radius_mm(16)? - 32.0).abs() < 1e-12);
        assert!((min_mandrel_radius_mm(20)? - 70.0).abs() < 1e-12);
        assert!((min_mandrel_radius_mm(25)? - 87.5).abs() < 1e-12);
        assert!(min_mandrel_radius_mm(4).is_err());
        assert!(min_mandrel_radius_mm(60).is_err());
        Ok(())
    }

    #[test]
    fn bs8666_cutting_lengths_and_25mm_rounding() -> Result<(), CostError> {
        // Shape 00: exact multiple and non-multiple of 25 mm.
        assert_eq!(
            cutting_length_mm(&Bs8666ShapeCode::Shape00 { a_mm: 3000.0 }, 16)?,
            3000
        );
        assert_eq!(
            cutting_length_mm(&Bs8666ShapeCode::Shape00 { a_mm: 3001.0 }, 16)?,
            3025
        );

        // Shape 11: L = A + B - 0.5*r - d
        // d = 16 -> r = 32 -> L = 2000 + 500 - 16 - 16 = 2468 -> ceil25 = 2475
        assert_eq!(
            cutting_length_mm(
                &Bs8666ShapeCode::Shape11 {
                    a_mm: 2000.0,
                    b_mm: 500.0,
                },
                16
            )?,
            2475
        );
        // d = 20 -> r = 70 -> L = 2000 + 500 - 35 - 20 = 2445 -> ceil25 = 2450
        assert_eq!(
            cutting_length_mm(
                &Bs8666ShapeCode::Shape11 {
                    a_mm: 2000.0,
                    b_mm: 500.0,
                },
                20
            )?,
            2450
        );

        // Shape 21: L = A + B + C - r - 2*d
        // d = 12 -> r = 24 -> L = 500 + 1000 + 500 - 24 - 24 = 1952 -> ceil25 = 1975
        assert_eq!(
            cutting_length_mm(
                &Bs8666ShapeCode::Shape21 {
                    a_mm: 500.0,
                    b_mm: 1000.0,
                    c_mm: 500.0,
                },
                12
            )?,
            1975
        );
        // d = 25 -> r = 87.5 -> L = 500 + 1000 + 500 - 87.5 - 50 = 1862.5 -> ceil25 = 1875
        assert_eq!(
            cutting_length_mm(
                &Bs8666ShapeCode::Shape21 {
                    a_mm: 500.0,
                    b_mm: 1000.0,
                    c_mm: 500.0,
                },
                25
            )?,
            1875
        );

        // Shape 51: L = 2*(A + B) + 20*d
        // d = 10, A = 320, B = 320 -> L = 1280 + 200 = 1480 -> ceil25 = 1500
        assert_eq!(
            cutting_length_mm(
                &Bs8666ShapeCode::Shape51 {
                    a_mm: 320.0,
                    b_mm: 320.0,
                },
                10
            )?,
            1500
        );

        // Reject invalid dimensions.
        assert!(cutting_length_mm(&Bs8666ShapeCode::Shape00 { a_mm: 0.0 }, 16).is_err());
        assert!(cutting_length_mm(&Bs8666ShapeCode::Shape00 { a_mm: -10.0 }, 16).is_err());
        assert!(cutting_length_mm(&Bs8666ShapeCode::Shape00 { a_mm: f64::NAN }, 16).is_err());
        assert!(
            cutting_length_mm(
                &Bs8666ShapeCode::Shape11 {
                    a_mm: 10.0,
                    b_mm: 10.0,
                },
                20
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn rebar_grade_codes_match_bs8666() {
        assert_eq!(RebarGrade::B500A.code(), "H");
        assert_eq!(RebarGrade::B500B.code(), "B");
        assert_eq!(RebarGrade::B500C.code(), "C");
        assert_eq!(RebarGrade::S250.code(), "R");
    }

    #[test]
    fn column_and_beam_cages_compile_to_bbs_csv_and_boq_parity() -> Result<(), CostError> {
        let col_entries = generate_column_cage("C1", 400.0, 400.0, 3600.0, 40.0, 20, 8, 10, 150.0)?;
        assert_eq!(col_entries.len(), 2);

        let beam_entries =
            generate_beam_cage("B1", 300.0, 600.0, 6000.0, 35.0, 16, 3, 20, 4, 10, 175.0)?;
        assert_eq!(beam_entries.len(), 3);

        let mut all_entries = Vec::with_capacity(col_entries.len() + beam_entries.len());
        all_entries.extend(col_entries);
        all_entries.extend(beam_entries);

        let bbs = compile_bbs("Frame Package A", &all_entries)?;
        assert_eq!(bbs.lines.len(), 5);
        assert!(bbs.total_mass_kg > 0.0);
        assert!((bbs.total_tonnes - bbs.total_mass_kg / 1_000.0).abs() < 1e-5);

        // Sum of mass_by_diameter_kg equals total_mass_kg.
        let sum_by_dia: f64 = bbs.mass_by_diameter_kg.values().sum();
        assert!((sum_by_dia - bbs.total_mass_kg).abs() < 1e-4);
        assert!(bbs.mass_by_diameter_kg.contains_key(&10));
        assert!(bbs.mass_by_diameter_kg.contains_key(&16));
        assert!(bbs.mass_by_diameter_kg.contains_key(&20));

        // Verify CSV output structure and row count.
        let csv = bbs_to_csv(&bbs);
        let rows: Vec<&str> = csv.lines().collect();
        assert_eq!(rows.len(), 6);
        assert!(rows[0].starts_with("member_ref,bar_mark,type_size,"));
        assert!(rows[1].starts_with("C1,01,B20,"));
        assert!(rows[2].starts_with("C1,02,B10,"));
        assert!(rows[3].starts_with("B1,01,B16,"));
        assert!(rows[4].starts_with("B1,02,B20,"));
        assert!(rows[5].starts_with("B1,03,B10,"));

        // Feed BBS directly into BoqCompiler and verify tonnage and cost parity.
        let guid = ElementGuid::from_seed(b"frame-package-a");
        let items = bbs_to_quantity_items(&bbs, "ISO-REBAR-HY", guid);
        assert_eq!(items.len(), 5);

        let book = RateBook::builtin_pack("iso/generic")?;
        let compiler = BoqCompiler::new(book, RegionCode::default());
        let boq = compiler.compile("Frame Package A", &items)?;

        assert_eq!(boq.lines.len(), 1);
        let boq_tonnes = boq.lines[0].net_qty;
        // Exact pi*d^2*7850/4 vs BS 4449 3-sig-fig table values agree within 0.2%.
        let rel_diff = (boq_tonnes - bbs.total_tonnes).abs() / bbs.total_tonnes;
        assert!(
            rel_diff < 0.002,
            "BOQ tonnes ({boq_tonnes:.6}) vs BBS tonnes ({:.6}), rel_diff={rel_diff:.6}",
            bbs.total_tonnes
        );

        let expected_minor = (boq_tonnes * 135_000.0).round() as i64;
        assert!((boq.total_minor - expected_minor).abs() <= 1);
        Ok(())
    }

    #[test]
    fn cage_and_bbs_validation_rejects_bad_inputs() {
        assert!(generate_column_cage("", 400.0, 400.0, 3000.0, 40.0, 20, 4, 10, 150.0).is_err());
        assert!(generate_column_cage("C1", 400.0, 400.0, 3000.0, 40.0, 20, 2, 10, 150.0).is_err());
        assert!(generate_column_cage("C1", 80.0, 400.0, 3000.0, 40.0, 20, 4, 10, 150.0).is_err());
        assert!(
            generate_beam_cage("B1", 300.0, 500.0, 4000.0, 35.0, 16, 0, 20, 3, 10, 150.0).is_err()
        );
        assert!(
            generate_beam_cage("B1", 300.0, 70.0, 4000.0, 35.0, 16, 2, 20, 3, 10, 150.0).is_err()
        );

        let bad_entry = RebarEntry {
            member_ref: "C1".to_owned(),
            bar_mark: "01".to_owned(),
            grade: RebarGrade::B500B,
            diameter_mm: 16,
            shape: Bs8666ShapeCode::Shape00 { a_mm: 3000.0 },
            num_members: 0,
            bars_per_member: 4,
        };
        assert!(compile_bbs("Bad", &[bad_entry]).is_err());
    }
}
