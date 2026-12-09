//! Rule-driven timber and cold-formed steel framing for walls, floors, and roofs with B-Rep
//! solid generation, stock-bar cutting optimization, CSV export, and cost takeoff.

use std::collections::BTreeMap;
use std::fmt;

use aecr_cost::{ElementInput, ElementKind, LinearTakeoff, WorkSection};
use aecr_pig::ElementGuid;
use cadr::brep::{BrepModel, SolidId};
use serde::{Deserialize, Serialize};

use crate::error::ArchError;
use crate::geom::make_planar_polyhedron;
use crate::roof::{RoofEdge, RoofProfile, RoofSpec};
use crate::slab::SlabSpec;
use crate::wall::WallSpec;

const GEOM_TOL: f64 = 1e-6;
const MIN_MEMBER_LENGTH_M: f64 = 1e-4;

/// Structural framing material grade for timber and cold-formed light-gauge steel systems.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum FramingMaterial {
    /// Structural graded softwood timber (EN 338 strength class C24).
    TimberC24,
    /// Cold-formed galvanized structural steel (EN 10346 grade S350GD).
    ColdFormedSteelS350,
}

impl FramingMaterial {
    /// Returns a canonical short label for schedules and CSV cut lists.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TimberC24 => "TimberC24",
            Self::ColdFormedSteelS350 => "ColdFormedSteelS350",
        }
    }

    /// Returns the governing building [`WorkSection`] for BOQ pricing.
    pub const fn work_section(self) -> WorkSection {
        match self {
            Self::TimberC24 => WorkSection::CarpentryAndJoinery,
            Self::ColdFormedSteelS350 => WorkSection::Metalwork,
        }
    }
}

impl fmt::Display for FramingMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Functional role of an individual member inside a [`FramingAssembly`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum FramingMemberRole {
    /// Horizontal wall sole/bottom plate bearing on the floor structure.
    BottomPlate,
    /// Primary horizontal wall top plate.
    TopPlate,
    /// Secondary lapping wall top plate above `TopPlate`.
    DoubleTopPlate,
    /// Full-height field wall stud at standard center-to-center spacing.
    RegularStud,
    /// Full-height jamb stud flanking an opening outside jack studs.
    KingStud,
    /// Trimmer/jack stud supporting an opening header.
    JackStud,
    /// Structural lintel/header spanning above a door or window opening.
    Header,
    /// Horizontal sill member beneath a window opening.
    SillPlate,
    /// Short vertical cripple stud between an opening header and the top plate.
    TopCripple,
    /// Short vertical cripple stud between the bottom plate and a window sill plate.
    BottomCripple,
    /// Horizontal fire-stop or lateral-restraint nogging between adjacent studs.
    Nogging,
    /// Perimeter rim/band joist closing the floor framing boundary.
    RimJoist,
    /// Clipped interior floor joist spanning between supports.
    FieldJoist,
    /// Single or doubled trimmer/header joist framing around a slab void.
    TrimmerJoist,
    /// Roof purlin stepping along a roof slope plane.
    RoofPurlin,
}

/// Rectangular cross-section profile for a framing member.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FramingProfile {
    /// Human-readable section designation (for example, `"45x95 C24"` or `"C150x45x1.5 S350"`).
    pub name: String,
    /// Section face width in meters (`m`, strictly positive).
    pub width_m: f64,
    /// Section structural depth in meters (`m`, strictly positive).
    pub depth_m: f64,
    /// Structural material grade.
    pub material: FramingMaterial,
    /// Schedule rate code for BOQ pricing.
    pub rate_code: String,
}

impl FramingProfile {
    /// Validates non-empty profile name, finite positive dimensions, and non-empty rate code.
    pub fn validate(&self) -> Result<(), ArchError> {
        if self.name.trim().is_empty() {
            return Err(ArchError::InvalidDimensions(
                "framing profile name must not be empty".to_owned(),
            ));
        }
        if !self.width_m.is_finite()
            || self.width_m <= 0.0
            || !self.depth_m.is_finite()
            || self.depth_m <= 0.0
        {
            return Err(ArchError::InvalidDimensions(format!(
                "framing profile '{}' width_m ({}) and depth_m ({}) must be finite and > 0",
                self.name, self.width_m, self.depth_m
            )));
        }
        if self.rate_code.trim().is_empty() {
            return Err(ArchError::InvalidDimensions(format!(
                "framing profile '{}' rate_code must not be empty",
                self.name
            )));
        }
        Ok(())
    }
}

/// Parametric rule controlling stud, plate, opening framing, and nogging layout in a wall.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WallFramingRule {
    /// Center-to-center regular stud spacing in meters (`m`, typically `0.40` or `0.60`).
    pub stud_spacing_m: f64,
    /// Cross-section profile for regular, king, jack, and cripple studs and noggings.
    pub stud_profile: FramingProfile,
    /// Cross-section profile for bottom, top, double-top, and sill plates.
    pub plate_profile: FramingProfile,
    /// Cross-section profile for opening headers/lintels.
    pub header_profile: FramingProfile,
    /// When `true`, adds a second lapping top plate beneath the wall top elevation.
    pub double_top_plate: bool,
    /// Optional vertical center-to-center spacing of segmented horizontal noggings (`m`).
    pub nogging_spacing_m: Option<f64>,
    /// Number of jack/trimmer studs placed on each side of every opening (`>= 1`).
    pub jack_stud_count_per_side: usize,
}

impl WallFramingRule {
    /// Validates stud spacing, profiles, nogging spacing, and jack stud count.
    pub fn validate(&self) -> Result<(), ArchError> {
        if !self.stud_spacing_m.is_finite() || self.stud_spacing_m <= 0.0 {
            return Err(ArchError::InvalidDimensions(format!(
                "wall framing stud_spacing_m must be finite and > 0 (got {})",
                self.stud_spacing_m
            )));
        }
        self.stud_profile.validate()?;
        self.plate_profile.validate()?;
        self.header_profile.validate()?;
        if let Some(nog) = self.nogging_spacing_m
            && (!nog.is_finite() || nog <= 0.0)
        {
            return Err(ArchError::InvalidDimensions(format!(
                "wall framing nogging_spacing_m must be finite and > 0 (got {nog})"
            )));
        }
        if self.jack_stud_count_per_side == 0 {
            return Err(ArchError::InvalidDimensions(
                "wall framing jack_stud_count_per_side must be >= 1".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Parametric rule controlling rim joists, clipped field joists, and void trimmers in a floor slab.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FloorFramingRule {
    /// Center-to-center field joist spacing in meters (`m`, typically `0.40` or `0.45`).
    pub joist_spacing_m: f64,
    /// Cross-section profile for field joists and trimmer joists.
    pub joist_profile: FramingProfile,
    /// Cross-section profile for perimeter rim joists.
    pub rim_profile: FramingProfile,
    /// Plan direction angle (`rad`, `0.0` = `+X`, `pi/2` = `+Y`) along which field joists span.
    pub span_angle_rad: f64,
    /// When `true`, places doubled trimmer joists on each side of every [`SlabVoid`](crate::SlabVoid).
    pub double_trimmer_around_voids: bool,
}

impl FloorFramingRule {
    /// Validates joist spacing, profiles, and span angle.
    pub fn validate(&self) -> Result<(), ArchError> {
        if !self.joist_spacing_m.is_finite() || self.joist_spacing_m <= 0.0 {
            return Err(ArchError::InvalidDimensions(format!(
                "floor framing joist_spacing_m must be finite and > 0 (got {})",
                self.joist_spacing_m
            )));
        }
        if !self.span_angle_rad.is_finite() {
            return Err(ArchError::InvalidDimensions(
                "floor framing span_angle_rad must be finite".to_owned(),
            ));
        }
        self.joist_profile.validate()?;
        self.rim_profile.validate()?;
        Ok(())
    }
}

/// Parametric rule controlling roof purlin stepping along flat, mono-pitch, or gable slope planes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoofPurlinRule {
    /// Center-to-center purlin spacing measured along the inclined roof slope plane (`m`).
    pub purlin_spacing_m: f64,
    /// Cross-section profile for roof purlins.
    pub purlin_profile: FramingProfile,
    /// Inset from the lower eave edge measured along the roof slope (`m`, `>= 0.0`).
    pub eave_offset_m: f64,
    /// Inset from the ridge or high edge measured along the roof slope (`m`, `>= 0.0`).
    pub ridge_offset_m: f64,
}

impl RoofPurlinRule {
    /// Validates purlin spacing, offsets, and profile.
    pub fn validate(&self) -> Result<(), ArchError> {
        if !self.purlin_spacing_m.is_finite() || self.purlin_spacing_m <= 0.0 {
            return Err(ArchError::InvalidDimensions(format!(
                "roof purlin spacing must be finite and > 0 (got {})",
                self.purlin_spacing_m
            )));
        }
        if !self.eave_offset_m.is_finite()
            || self.eave_offset_m < 0.0
            || !self.ridge_offset_m.is_finite()
            || self.ridge_offset_m < 0.0
        {
            return Err(ArchError::InvalidDimensions(
                "roof purlin eave_offset_m and ridge_offset_m must be finite and >= 0".to_owned(),
            ));
        }
        self.purlin_profile.validate()?;
        Ok(())
    }
}

/// Single 3D structural framing member defined by centerline endpoints and orientation axis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FramingMember {
    /// Stable member identifier within its host assembly.
    pub id: String,
    /// Structural role of this member.
    pub role: FramingMemberRole,
    /// Cross-section profile and material.
    pub profile: FramingProfile,
    /// Centerline start point `[x, y, z]` in world meters (`m`).
    pub start_m: [f64; 3],
    /// Centerline end point `[x, y, z]` in world meters (`m`).
    pub end_m: [f64; 3],
    /// Unit vector defining the section `depth_m` axis perpendicular to `end_m - start_m`.
    pub up_axis: [f64; 3],
}

impl FramingMember {
    /// Returns the true 3D centerline length of this member in meters (`m`).
    pub fn length_m(&self) -> f64 {
        let dx = self.end_m[0] - self.start_m[0];
        let dy = self.end_m[1] - self.start_m[1];
        let dz = self.end_m[2] - self.start_m[2];
        (dx * dx + dy * dy + dz * dz).sqrt()
    }
}

/// Complete generated framing assembly attached to a host wall, slab, or roof.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FramingAssembly {
    /// Identifier of the host architectural element (wall, slab, or roof).
    pub host_id: String,
    /// Ordered list of generated structural framing members.
    pub members: Vec<FramingMember>,
}

impl FramingAssembly {
    /// Returns the total net linear length of all members in meters (`m`).
    pub fn total_length_m(&self) -> f64 {
        self.members.iter().map(FramingMember::length_m).sum()
    }
}

/// Generates rule-driven wall framing for `wall`: bottom plate, top/double-top plates, regular
/// studs, opening king/jack studs, headers, sill plates, top/bottom cripples, and segmented
/// noggings.
pub fn generate_wall_framing(
    wall: &WallSpec,
    rule: &WallFramingRule,
) -> Result<FramingAssembly, ArchError> {
    wall.validate()?;
    rule.validate()?;

    let wall_len = wall.length_m();
    let dx = wall.end[0] - wall.start[0];
    let dy = wall.end[1] - wall.start[1];
    let ux = dx / wall_len;
    let uy = dy / wall_len;
    let nx = -uy;
    let ny = ux;

    let z0 = wall.base_elevation_m;
    let t_plate = rule.plate_profile.width_m;
    let top_plate_count: usize = if rule.double_top_plate { 2 } else { 1 };
    let total_plate_h = t_plate * (1 + top_plate_count) as f64;
    if wall.height_m <= total_plate_h + MIN_MEMBER_LENGTH_M {
        return Err(ArchError::InvalidDimensions(format!(
            "wall '{}' height ({} m) must exceed combined plate thickness ({total_plate_h} m)",
            wall.id, wall.height_m
        )));
    }

    let z_stud_bot = z0 + t_plate;
    let z_stud_top = z0 + wall.height_m - t_plate * (top_plate_count as f64);
    let w_stud = rule.stud_profile.width_m;
    let pt_at =
        |s: f64, z: f64| -> [f64; 3] { [wall.start[0] + s * ux, wall.start[1] + s * uy, z] };
    let normal_axis = [nx, ny, 0.0];
    let vertical_axis = [0.0, 0.0, 1.0];

    let mut members = Vec::new();

    // Bottom plate segments (cut out at floor-flush openings whose sill <= plate thickness).
    let mut bot_intervals = vec![(0.0, wall_len)];
    for opening in &wall.openings {
        if opening.sill_m <= t_plate + GEOM_TOL {
            bot_intervals = subtract_interval(
                &bot_intervals,
                opening.offset_along_m,
                opening.offset_along_m + opening.width_m,
            );
        }
    }
    let z_bot_mid = z0 + 0.5 * t_plate;
    for (idx, (s0, s1)) in bot_intervals.iter().enumerate() {
        if s1 - s0 > MIN_MEMBER_LENGTH_M {
            members.push(FramingMember {
                id: format!("{}-BPL-{:02}", wall.id, idx + 1),
                role: FramingMemberRole::BottomPlate,
                profile: rule.plate_profile.clone(),
                start_m: pt_at(*s0, z_bot_mid),
                end_m: pt_at(*s1, z_bot_mid),
                up_axis: normal_axis,
            });
        }
    }

    // Primary top plate and optional double top plate.
    let z_top_1 = z_stud_top + 0.5 * t_plate;
    members.push(FramingMember {
        id: format!("{}-TPL-01", wall.id),
        role: FramingMemberRole::TopPlate,
        profile: rule.plate_profile.clone(),
        start_m: pt_at(0.0, z_top_1),
        end_m: pt_at(wall_len, z_top_1),
        up_axis: normal_axis,
    });
    if rule.double_top_plate {
        let z_top_2 = z_stud_top + 1.5 * t_plate;
        members.push(FramingMember {
            id: format!("{}-DTPL-01", wall.id),
            role: FramingMemberRole::DoubleTopPlate,
            profile: rule.plate_profile.clone(),
            start_m: pt_at(0.0, z_top_2),
            end_m: pt_at(wall_len, z_top_2),
            up_axis: normal_axis,
        });
    }

    // Sort openings by offset along wall for deterministic member numbering.
    let mut openings: Vec<&crate::opening::OpeningSpec> = wall.openings.iter().collect();
    openings.sort_by(|a, b| a.offset_along_m.total_cmp(&b.offset_along_m));

    // Track occupied vertical stud X-positions (for collision avoidance and nogging bays).
    let mut occupied_stud_x: Vec<f64> = Vec::new();
    let mut full_height_stud_x: Vec<f64> = Vec::new();

    // Opening framing: jack studs, king studs, header, sill plate, top & bottom cripples.
    for (op_idx, opening) in openings.iter().enumerate() {
        let s_left = opening.offset_along_m;
        let s_right = opening.offset_along_m + opening.width_m;
        let z_sill = z0 + opening.sill_m;
        let z_head = (z0 + opening.head_m).min(z_stud_top);

        let jack_count = rule.jack_stud_count_per_side;
        for k in 0..jack_count {
            let offset = (k as f64 + 0.5) * w_stud;
            let left_x = s_left - offset;
            if left_x >= 0.5 * w_stud - GEOM_TOL && z_head - z_stud_bot > MIN_MEMBER_LENGTH_M {
                members.push(FramingMember {
                    id: format!("{}-OP{:02}-JACK-L{:02}", wall.id, op_idx + 1, k + 1),
                    role: FramingMemberRole::JackStud,
                    profile: rule.stud_profile.clone(),
                    start_m: pt_at(left_x, z_stud_bot),
                    end_m: pt_at(left_x, z_head),
                    up_axis: normal_axis,
                });
                occupied_stud_x.push(left_x);
            }
            let right_x = s_right + offset;
            if right_x <= wall_len - 0.5 * w_stud + GEOM_TOL
                && z_head - z_stud_bot > MIN_MEMBER_LENGTH_M
            {
                members.push(FramingMember {
                    id: format!("{}-OP{:02}-JACK-R{:02}", wall.id, op_idx + 1, k + 1),
                    role: FramingMemberRole::JackStud,
                    profile: rule.stud_profile.clone(),
                    start_m: pt_at(right_x, z_stud_bot),
                    end_m: pt_at(right_x, z_head),
                    up_axis: normal_axis,
                });
                occupied_stud_x.push(right_x);
            }
        }

        // King studs immediately outside the jack studs.
        let king_offset = (jack_count as f64 + 0.5) * w_stud;
        let king_left_x = s_left - king_offset;
        if king_left_x >= 0.5 * w_stud - GEOM_TOL {
            members.push(FramingMember {
                id: format!("{}-OP{:02}-KING-L", wall.id, op_idx + 1),
                role: FramingMemberRole::KingStud,
                profile: rule.stud_profile.clone(),
                start_m: pt_at(king_left_x, z_stud_bot),
                end_m: pt_at(king_left_x, z_stud_top),
                up_axis: normal_axis,
            });
            occupied_stud_x.push(king_left_x);
            full_height_stud_x.push(king_left_x);
        }
        let king_right_x = s_right + king_offset;
        if king_right_x <= wall_len - 0.5 * w_stud + GEOM_TOL {
            members.push(FramingMember {
                id: format!("{}-OP{:02}-KING-R", wall.id, op_idx + 1),
                role: FramingMemberRole::KingStud,
                profile: rule.stud_profile.clone(),
                start_m: pt_at(king_right_x, z_stud_bot),
                end_m: pt_at(king_right_x, z_stud_top),
                up_axis: normal_axis,
            });
            occupied_stud_x.push(king_right_x);
            full_height_stud_x.push(king_right_x);
        }

        // Structural header spanning across the opening and bearing on jack studs.
        let jack_bearing = (jack_count as f64) * w_stud;
        let hdr_s0 = (s_left - jack_bearing).max(0.0);
        let hdr_s1 = (s_right + jack_bearing).min(wall_len);
        let hdr_h = rule
            .header_profile
            .depth_m
            .min((z_stud_top - z_head).max(0.0));
        let z_hdr_top = z_head + hdr_h;
        if hdr_s1 - hdr_s0 > MIN_MEMBER_LENGTH_M && hdr_h > MIN_MEMBER_LENGTH_M {
            let mut hdr_profile = rule.header_profile.clone();
            hdr_profile.depth_m = hdr_h;
            members.push(FramingMember {
                id: format!("{}-OP{:02}-HDR", wall.id, op_idx + 1),
                role: FramingMemberRole::Header,
                profile: hdr_profile,
                start_m: pt_at(hdr_s0, z_head + 0.5 * hdr_h),
                end_m: pt_at(hdr_s1, z_head + 0.5 * hdr_h),
                up_axis: vertical_axis,
            });
        }

        // Sill plate beneath window openings.
        let has_sill = z_sill > z_stud_bot + t_plate + MIN_MEMBER_LENGTH_M;
        let z_sill_bot = if has_sill {
            let sb = z_sill - t_plate;
            members.push(FramingMember {
                id: format!("{}-OP{:02}-SILL", wall.id, op_idx + 1),
                role: FramingMemberRole::SillPlate,
                profile: rule.plate_profile.clone(),
                start_m: pt_at(s_left, sb + 0.5 * t_plate),
                end_m: pt_at(s_right, sb + 0.5 * t_plate),
                up_axis: normal_axis,
            });
            sb
        } else {
            z_stud_bot
        };

        // Top and bottom cripples aligned to the regular stud module inside (s_left, s_right).
        let mut cripple_idx = 0usize;
        let mut s_mod = rule.stud_spacing_m;
        while s_mod < s_right - 0.5 * w_stud - GEOM_TOL {
            if s_mod > s_left + 0.5 * w_stud + GEOM_TOL {
                cripple_idx += 1;
                if z_stud_top - z_hdr_top > MIN_MEMBER_LENGTH_M {
                    members.push(FramingMember {
                        id: format!("{}-OP{:02}-TCRIP-{:02}", wall.id, op_idx + 1, cripple_idx),
                        role: FramingMemberRole::TopCripple,
                        profile: rule.stud_profile.clone(),
                        start_m: pt_at(s_mod, z_hdr_top),
                        end_m: pt_at(s_mod, z_stud_top),
                        up_axis: normal_axis,
                    });
                }
                if has_sill && z_sill_bot - z_stud_bot > MIN_MEMBER_LENGTH_M {
                    members.push(FramingMember {
                        id: format!("{}-OP{:02}-BCRIP-{:02}", wall.id, op_idx + 1, cripple_idx),
                        role: FramingMemberRole::BottomCripple,
                        profile: rule.stud_profile.clone(),
                        start_m: pt_at(s_mod, z_stud_bot),
                        end_m: pt_at(s_mod, z_sill_bot),
                        up_axis: normal_axis,
                    });
                }
            }
            s_mod += rule.stud_spacing_m;
        }
    }

    // Regular studs at start, standard spacing grid, and end, skipping openings and occupied jambs.
    let mut candidate_x = Vec::new();
    let start_x = 0.5 * w_stud;
    let end_x = wall_len - 0.5 * w_stud;
    if start_x <= end_x + GEOM_TOL {
        candidate_x.push(start_x);
        let mut s_cur = rule.stud_spacing_m;
        while s_cur < end_x - w_stud {
            candidate_x.push(s_cur);
            s_cur += rule.stud_spacing_m;
        }
        if (end_x - start_x) > w_stud {
            candidate_x.push(end_x);
        }
    }

    let mut reg_idx = 0usize;
    for sx in candidate_x {
        let in_opening = openings.iter().any(|op| {
            sx > op.offset_along_m - 0.5 * w_stud + GEOM_TOL
                && sx < op.offset_along_m + op.width_m + 0.5 * w_stud - GEOM_TOL
        });
        let hits_occupied = occupied_stud_x
            .iter()
            .any(|&ox| (sx - ox).abs() < w_stud - GEOM_TOL);
        if !in_opening && !hits_occupied {
            reg_idx += 1;
            members.push(FramingMember {
                id: format!("{}-STUD-{:02}", wall.id, reg_idx),
                role: FramingMemberRole::RegularStud,
                profile: rule.stud_profile.clone(),
                start_m: pt_at(sx, z_stud_bot),
                end_m: pt_at(sx, z_stud_top),
                up_axis: normal_axis,
            });
            full_height_stud_x.push(sx);
        }
    }

    // Segmented horizontal noggings between adjacent full-height studs.
    if let Some(nog_step) = rule.nogging_spacing_m {
        full_height_stud_x.sort_by(f64::total_cmp);
        full_height_stud_x.dedup_by(|a, b| (*a - *b).abs() < GEOM_TOL);

        let mut nog_idx = 0usize;
        let mut z_nog = z_stud_bot + nog_step;
        while z_nog < z_stud_top - 0.5 * w_stud - GEOM_TOL {
            for bay in full_height_stud_x.windows(2) {
                let s_a = bay[0] + 0.5 * w_stud;
                let s_b = bay[1] - 0.5 * w_stud;
                if s_b - s_a <= MIN_MEMBER_LENGTH_M {
                    continue;
                }
                let blocked_by_opening = openings.iter().any(|op| {
                    let op_s0 = op.offset_along_m;
                    let op_s1 = op.offset_along_m + op.width_m;
                    let op_z0 = z0 + op.sill_m;
                    let op_z1 = z0 + op.head_m;
                    s_a < op_s1 - GEOM_TOL
                        && op_s0 < s_b - GEOM_TOL
                        && z_nog > op_z0 - 0.5 * w_stud
                        && z_nog < op_z1 + 0.5 * w_stud
                });
                if !blocked_by_opening {
                    nog_idx += 1;
                    members.push(FramingMember {
                        id: format!("{}-NOG-{:02}", wall.id, nog_idx),
                        role: FramingMemberRole::Nogging,
                        profile: rule.stud_profile.clone(),
                        start_m: pt_at(s_a, z_nog),
                        end_m: pt_at(s_b, z_nog),
                        up_axis: normal_axis,
                    });
                }
            }
            z_nog += nog_step;
        }
    }

    Ok(FramingAssembly {
        host_id: wall.id.clone(),
        members,
    })
}

/// Generates rule-driven floor framing for `slab`: perimeter rim joists, clipped field joists,
/// and single or doubled trimmer joists around every [`SlabVoid`](crate::SlabVoid).
pub fn generate_floor_framing(
    slab: &SlabSpec,
    rule: &FloorFramingRule,
) -> Result<FramingAssembly, ArchError> {
    slab.validate()?;
    rule.validate()?;

    let z_joist = slab.elevation_m - 0.5 * rule.joist_profile.depth_m;
    let z_rim = slab.elevation_m - 0.5 * rule.rim_profile.depth_m;
    let up_z = [0.0, 0.0, 1.0];

    let mut members = Vec::new();

    // Perimeter rim joists along every edge of the slab boundary.
    let n = slab.boundary_2d.len();
    for i in 0..n {
        let a = slab.boundary_2d[i];
        let b = slab.boundary_2d[(i + 1) % n];
        if (b[0] - a[0]).hypot(b[1] - a[1]) > MIN_MEMBER_LENGTH_M {
            members.push(FramingMember {
                id: format!("{}-RIM-{:02}", slab.id, i + 1),
                role: FramingMemberRole::RimJoist,
                profile: rule.rim_profile.clone(),
                start_m: [a[0], a[1], z_rim],
                end_m: [b[0], b[1], z_rim],
                up_axis: up_z,
            });
        }
    }

    // Orthonormal span frame: u = joist span direction, v = stepping direction.
    let u = [rule.span_angle_rad.cos(), rule.span_angle_rad.sin()];
    let v = [-u[1], u[0]];

    let mut v_min = f64::INFINITY;
    let mut v_max = f64::NEG_INFINITY;
    for pt in &slab.boundary_2d {
        let pv = dot2(*pt, v);
        v_min = v_min.min(pv);
        v_max = v_max.max(pv);
    }

    let uv_to_world = |pu: f64, pv: f64, z: f64| -> [f64; 3] {
        [pu * u[0] + pv * v[0], pu * u[1] + pv * v[1], z]
    };

    // Clipped field joists stepping across [v_min, v_max].
    let mut field_idx = 0usize;
    let mut v_cur = v_min + rule.joist_spacing_m;
    while v_cur < v_max - GEOM_TOL {
        let mut intervals = clip_line_to_polygon(&slab.boundary_2d, u, v, v_cur);
        for void in &slab.voids {
            let void_cuts = clip_line_to_polygon(&void.polygon_2d, u, v, v_cur);
            for (va, vb) in void_cuts {
                intervals = subtract_interval(&intervals, va, vb);
            }
        }
        for (ua, ub) in intervals {
            if ub - ua > MIN_MEMBER_LENGTH_M {
                field_idx += 1;
                members.push(FramingMember {
                    id: format!("{}-JST-{:02}", slab.id, field_idx),
                    role: FramingMemberRole::FieldJoist,
                    profile: rule.joist_profile.clone(),
                    start_m: uv_to_world(ua, v_cur, z_joist),
                    end_m: uv_to_world(ub, v_cur, z_joist),
                    up_axis: up_z,
                });
            }
        }
        v_cur += rule.joist_spacing_m;
    }

    // Trimmer joists framing around each slab void (doubled when configured).
    let trimmer_copies: usize = if rule.double_trimmer_around_voids {
        2
    } else {
        1
    };
    let w_j = rule.joist_profile.width_m;
    let mut trim_idx = 0usize;

    for void in &slab.voids {
        let mut vu_min = f64::INFINITY;
        let mut vu_max = f64::NEG_INFINITY;
        let mut vv_min = f64::INFINITY;
        let mut vv_max = f64::NEG_INFINITY;
        for pt in &void.polygon_2d {
            let pu = dot2(*pt, u);
            let pv = dot2(*pt, v);
            vu_min = vu_min.min(pu);
            vu_max = vu_max.max(pu);
            vv_min = vv_min.min(pv);
            vv_max = vv_max.max(pv);
        }

        // Side trimmer joists parallel to u along vv_min and vv_max.
        for copy in 0..trimmer_copies {
            let offset = (copy as f64 + 0.5) * w_j;
            for v_line in [vv_min - offset, vv_max + offset] {
                for (ua, ub) in clip_line_to_polygon(&slab.boundary_2d, u, v, v_line) {
                    if ub - ua > MIN_MEMBER_LENGTH_M {
                        trim_idx += 1;
                        members.push(FramingMember {
                            id: format!("{}-TRM-{:02}", slab.id, trim_idx),
                            role: FramingMemberRole::TrimmerJoist,
                            profile: rule.joist_profile.clone(),
                            start_m: uv_to_world(ua, v_line, z_joist),
                            end_m: uv_to_world(ub, v_line, z_joist),
                            up_axis: up_z,
                        });
                    }
                }
            }
        }

        // Header trimmer joists parallel to v along vu_min and vu_max spanning the void width.
        if vv_max - vv_min > MIN_MEMBER_LENGTH_M {
            for copy in 0..trimmer_copies {
                let offset = (copy as f64 + 0.5) * w_j;
                for u_line in [vu_min - offset, vu_max + offset] {
                    trim_idx += 1;
                    members.push(FramingMember {
                        id: format!("{}-TRM-{:02}", slab.id, trim_idx),
                        role: FramingMemberRole::TrimmerJoist,
                        profile: rule.joist_profile.clone(),
                        start_m: uv_to_world(u_line, vv_min, z_joist),
                        end_m: uv_to_world(u_line, vv_max, z_joist),
                        up_axis: up_z,
                    });
                }
            }
        }
    }

    Ok(FramingAssembly {
        host_id: slab.id.clone(),
        members,
    })
}

/// Generates roof purlins stepping along the slope planes of `Flat`, `MonoPitch`, or `Gable` roofs.
pub fn generate_roof_purlins(
    roof: &RoofSpec,
    rule: &RoofPurlinRule,
) -> Result<FramingAssembly, ArchError> {
    roof.validate()?;
    rule.validate()?;

    let x0 = roof.min_xy[0] - roof.overhang_m;
    let x1 = roof.max_xy[0] + roof.overhang_m;
    let y0 = roof.min_xy[1] - roof.overhang_m;
    let y1 = roof.max_xy[1] + roof.overhang_m;
    let z_eave = roof.eave_elevation_m;
    let half_d = 0.5 * rule.purlin_profile.depth_m;

    let mut members = Vec::new();

    match roof.profile {
        RoofProfile::Flat { slope_rad } => {
            // Single slope rising along +X from x0 to x1 at slope_rad.
            let run_x = x1 - x0;
            let slope_len = run_x / slope_rad.cos();
            let normal = normalize3([-slope_rad.sin(), 0.0, slope_rad.cos()])?;
            let positions = step_slope_positions(
                slope_len,
                rule.purlin_spacing_m,
                rule.eave_offset_m,
                rule.ridge_offset_m,
            )?;
            for (idx, s) in positions.iter().enumerate() {
                let x = x0 + s * slope_rad.cos() + half_d * normal[0];
                let z = z_eave + s * slope_rad.sin() + half_d * normal[2];
                members.push(FramingMember {
                    id: format!("{}-PRL-{:02}", roof.id, idx + 1),
                    role: FramingMemberRole::RoofPurlin,
                    profile: rule.purlin_profile.clone(),
                    start_m: [x, y0, z],
                    end_m: [x, y1, z],
                    up_axis: normal,
                });
            }
        }
        RoofProfile::MonoPitch {
            pitch_deg,
            high_edge,
        } => {
            let theta = pitch_deg.to_radians();
            let (cos_t, sin_t) = (theta.cos(), theta.sin());
            let (run, normal) = match high_edge {
                RoofEdge::MaxX => (x1 - x0, normalize3([-sin_t, 0.0, cos_t])?),
                RoofEdge::MinX => (x1 - x0, normalize3([sin_t, 0.0, cos_t])?),
                RoofEdge::MaxY => (y1 - y0, normalize3([0.0, -sin_t, cos_t])?),
                RoofEdge::MinY => (y1 - y0, normalize3([0.0, sin_t, cos_t])?),
            };
            let slope_len = run / cos_t;
            let positions = step_slope_positions(
                slope_len,
                rule.purlin_spacing_m,
                rule.eave_offset_m,
                rule.ridge_offset_m,
            )?;
            for (idx, s) in positions.iter().enumerate() {
                let (start_m, end_m) = match high_edge {
                    RoofEdge::MaxX => {
                        let x = x0 + s * cos_t + half_d * normal[0];
                        let z = z_eave + s * sin_t + half_d * normal[2];
                        ([x, y0, z], [x, y1, z])
                    }
                    RoofEdge::MinX => {
                        let x = x1 - s * cos_t + half_d * normal[0];
                        let z = z_eave + s * sin_t + half_d * normal[2];
                        ([x, y0, z], [x, y1, z])
                    }
                    RoofEdge::MaxY => {
                        let y = y0 + s * cos_t + half_d * normal[1];
                        let z = z_eave + s * sin_t + half_d * normal[2];
                        ([x0, y, z], [x1, y, z])
                    }
                    RoofEdge::MinY => {
                        let y = y1 - s * cos_t + half_d * normal[1];
                        let z = z_eave + s * sin_t + half_d * normal[2];
                        ([x0, y, z], [x1, y, z])
                    }
                };
                members.push(FramingMember {
                    id: format!("{}-PRL-{:02}", roof.id, idx + 1),
                    role: FramingMemberRole::RoofPurlin,
                    profile: rule.purlin_profile.clone(),
                    start_m,
                    end_m,
                    up_axis: normal,
                });
            }
        }
        RoofProfile::Gable {
            pitch_deg,
            ridge_along_x,
        } => {
            let theta = pitch_deg.to_radians();
            let (cos_t, sin_t) = (theta.cos(), theta.sin());
            let half_run = if ridge_along_x {
                0.5 * (y1 - y0)
            } else {
                0.5 * (x1 - x0)
            };
            let slope_len = half_run / cos_t;
            let positions = step_slope_positions(
                slope_len,
                rule.purlin_spacing_m,
                rule.eave_offset_m,
                rule.ridge_offset_m,
            )?;

            if ridge_along_x {
                let n_south = normalize3([0.0, -sin_t, cos_t])?;
                let n_north = normalize3([0.0, sin_t, cos_t])?;
                for (idx, s) in positions.iter().enumerate() {
                    let y_s = y0 + s * cos_t + half_d * n_south[1];
                    let z_s = z_eave + s * sin_t + half_d * n_south[2];
                    members.push(FramingMember {
                        id: format!("{}-PRL-A{:02}", roof.id, idx + 1),
                        role: FramingMemberRole::RoofPurlin,
                        profile: rule.purlin_profile.clone(),
                        start_m: [x0, y_s, z_s],
                        end_m: [x1, y_s, z_s],
                        up_axis: n_south,
                    });

                    let y_n = y1 - s * cos_t + half_d * n_north[1];
                    let z_n = z_eave + s * sin_t + half_d * n_north[2];
                    members.push(FramingMember {
                        id: format!("{}-PRL-B{:02}", roof.id, idx + 1),
                        role: FramingMemberRole::RoofPurlin,
                        profile: rule.purlin_profile.clone(),
                        start_m: [x0, y_n, z_n],
                        end_m: [x1, y_n, z_n],
                        up_axis: n_north,
                    });
                }
            } else {
                let n_west = normalize3([-sin_t, 0.0, cos_t])?;
                let n_east = normalize3([sin_t, 0.0, cos_t])?;
                for (idx, s) in positions.iter().enumerate() {
                    let x_w = x0 + s * cos_t + half_d * n_west[0];
                    let z_w = z_eave + s * sin_t + half_d * n_west[2];
                    members.push(FramingMember {
                        id: format!("{}-PRL-A{:02}", roof.id, idx + 1),
                        role: FramingMemberRole::RoofPurlin,
                        profile: rule.purlin_profile.clone(),
                        start_m: [x_w, y0, z_w],
                        end_m: [x_w, y1, z_w],
                        up_axis: n_west,
                    });

                    let x_e = x1 - s * cos_t + half_d * n_east[0];
                    let z_e = z_eave + s * sin_t + half_d * n_east[2];
                    members.push(FramingMember {
                        id: format!("{}-PRL-B{:02}", roof.id, idx + 1),
                        role: FramingMemberRole::RoofPurlin,
                        profile: rule.purlin_profile.clone(),
                        start_m: [x_e, y0, z_e],
                        end_m: [x_e, y1, z_e],
                        up_axis: n_east,
                    });
                }
            }
        }
    }

    Ok(FramingAssembly {
        host_id: roof.id.clone(),
        members,
    })
}

/// Builds Euler-valid exact rational B-Rep solids for every member in `assembly`.
pub fn build_framing_breps(
    assembly: &FramingAssembly,
) -> Result<(BrepModel, Vec<SolidId>), ArchError> {
    let mut model = BrepModel::new();
    let mut solids = Vec::with_capacity(assembly.members.len());

    let faces = [
        vec![0, 3, 2, 1],
        vec![4, 5, 6, 7],
        vec![0, 1, 5, 4],
        vec![3, 7, 6, 2],
        vec![0, 4, 7, 3],
        vec![1, 2, 6, 5],
    ];

    for member in &assembly.members {
        member.profile.validate()?;
        let diff = sub3(member.end_m, member.start_m);
        let len = len3(diff);
        if !len.is_finite() || len <= MIN_MEMBER_LENGTH_M {
            return Err(ArchError::InvalidDimensions(format!(
                "framing member '{}' length must be > {MIN_MEMBER_LENGTH_M} m (got {len})",
                member.id
            )));
        }
        let e1 = [diff[0] / len, diff[1] / len, diff[2] / len];
        let proj = dot3(member.up_axis, e1);
        let up_perp = [
            member.up_axis[0] - proj * e1[0],
            member.up_axis[1] - proj * e1[1],
            member.up_axis[2] - proj * e1[2],
        ];
        let e3 = normalize3(up_perp)?;
        let e2 = normalize3(cross3(e3, e1))?;

        let hw = 0.5 * member.profile.width_m;
        let hd = 0.5 * member.profile.depth_m;

        let corner = |origin: [f64; 3], sw: f64, sd: f64| -> [f64; 3] {
            [
                origin[0] + sw * hw * e2[0] + sd * hd * e3[0],
                origin[1] + sw * hw * e2[1] + sd * hd * e3[1],
                origin[2] + sw * hw * e2[2] + sd * hd * e3[2],
            ]
        };

        let verts = [
            corner(member.start_m, -1.0, -1.0),
            corner(member.start_m, 1.0, -1.0),
            corner(member.start_m, 1.0, 1.0),
            corner(member.start_m, -1.0, 1.0),
            corner(member.end_m, -1.0, -1.0),
            corner(member.end_m, 1.0, -1.0),
            corner(member.end_m, 1.0, 1.0),
            corner(member.end_m, -1.0, 1.0),
        ];

        let solid = make_planar_polyhedron(&mut model, &verts, &faces)?;
        solids.push(solid);
    }

    Ok((model, solids))
}

/// Stock-bar cutting summary for a single `(profile, material, rate_code)` framing group.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FramingCutLine {
    /// Framing profile designation.
    pub profile_name: String,
    /// Framing material grade.
    pub material: FramingMaterial,
    /// Schedule rate code referencing the active rate book.
    pub rate_code: String,
    /// Number of cut members in this group.
    pub member_count: usize,
    /// Total net cut length in meters (`m`).
    pub net_length_m: f64,
    /// Stock bar length in meters (`m`).
    pub stock_length_m: f64,
    /// Number of stock bars required after First-Fit Decreasing packing.
    pub stock_bars_required: usize,
    /// Total gross stock bar length purchased in meters (`m`).
    pub gross_stock_length_m: f64,
    /// Total offcut waste length in meters (`m`).
    pub waste_length_m: f64,
    /// Offcut waste as a percentage of gross stock length (`%`).
    pub waste_percent: f64,
    /// Per-bar cut lengths (`m`) assigned by First-Fit Decreasing bin packing.
    pub bar_cuts_m: Vec<Vec<f64>>,
}

/// Aggregated framing cut list with stock-bar optimization, CSV export, and BOQ element bridge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FramingCutList {
    /// Standard stock bar length used for cutting optimization (`m`).
    pub stock_length_m: f64,
    /// Grouped cut lines sorted deterministically by `(profile_name, material, rate_code)`.
    pub lines: Vec<FramingCutLine>,
    /// Sum of net cut lengths across all groups (`m`).
    pub total_net_length_m: f64,
    /// Sum of gross stock lengths across all groups (`m`).
    pub total_gross_stock_length_m: f64,
    /// Sum of offcut waste lengths across all groups (`m`).
    pub total_waste_length_m: f64,
    /// Overall waste percentage across all stock bars (`%`).
    pub overall_waste_percent: f64,
}

impl FramingCutList {
    /// Compiles a stock-optimized [`FramingCutList`] from one or more [`FramingAssembly`] sets.
    ///
    /// Members longer than `stock_length_m` are spliced into full stock lengths plus remainder
    /// before First-Fit Decreasing (FFD) bin packing.
    pub fn from_assemblies(
        assemblies: &[FramingAssembly],
        stock_length_m: f64,
    ) -> Result<Self, ArchError> {
        if !stock_length_m.is_finite() || stock_length_m <= 0.0 {
            return Err(ArchError::InvalidDimensions(format!(
                "stock_length_m must be finite and > 0 (got {stock_length_m})"
            )));
        }

        type GroupKey = (String, FramingMaterial, String);
        let mut grouped: BTreeMap<GroupKey, (usize, Vec<f64>)> = BTreeMap::new();

        for assembly in assemblies {
            for member in &assembly.members {
                let len = member.length_m();
                if !len.is_finite() || len <= 0.0 {
                    return Err(ArchError::InvalidDimensions(format!(
                        "framing member '{}' has non-positive length {len}",
                        member.id
                    )));
                }
                let key = (
                    member.profile.name.clone(),
                    member.profile.material,
                    member.profile.rate_code.clone(),
                );
                let entry = grouped.entry(key).or_insert_with(|| (0, Vec::new()));
                entry.0 += 1;

                // Splice members exceeding stock_length_m into full bars + remainder.
                let mut rem = len;
                while rem > stock_length_m + GEOM_TOL {
                    entry.1.push(stock_length_m);
                    rem -= stock_length_m;
                }
                if rem > GEOM_TOL {
                    entry.1.push(rem.min(stock_length_m));
                }
            }
        }

        let mut lines = Vec::with_capacity(grouped.len());
        let mut total_net = 0.0_f64;
        let mut total_gross = 0.0_f64;

        for ((profile_name, material, rate_code), (member_count, mut cuts)) in grouped {
            // First-Fit Decreasing (FFD) 1D bin packing.
            cuts.sort_by(|a, b| b.total_cmp(a));
            let net_length_m: f64 = cuts.iter().sum();

            let mut bars: Vec<Vec<f64>> = Vec::new();
            let mut remaining: Vec<f64> = Vec::new();
            for cut in cuts {
                if let Some(pos) = remaining.iter().position(|&rem| rem + GEOM_TOL >= cut) {
                    bars[pos].push(cut);
                    remaining[pos] = (remaining[pos] - cut).max(0.0);
                } else {
                    bars.push(vec![cut]);
                    remaining.push((stock_length_m - cut).max(0.0));
                }
            }

            let stock_bars_required = bars.len();
            let gross_stock_length_m = (stock_bars_required as f64) * stock_length_m;
            let waste_length_m = (gross_stock_length_m - net_length_m).max(0.0);
            let waste_percent = if gross_stock_length_m > 0.0 {
                (waste_length_m / gross_stock_length_m) * 100.0
            } else {
                0.0
            };

            total_net += net_length_m;
            total_gross += gross_stock_length_m;

            lines.push(FramingCutLine {
                profile_name,
                material,
                rate_code,
                member_count,
                net_length_m,
                stock_length_m,
                stock_bars_required,
                gross_stock_length_m,
                waste_length_m,
                waste_percent,
                bar_cuts_m: bars,
            });
        }

        let total_waste_length_m = (total_gross - total_net).max(0.0);
        let overall_waste_percent = if total_gross > 0.0 {
            (total_waste_length_m / total_gross) * 100.0
        } else {
            0.0
        };

        Ok(Self {
            stock_length_m,
            lines,
            total_net_length_m: total_net,
            total_gross_stock_length_m: total_gross,
            total_waste_length_m,
            overall_waste_percent,
        })
    }

    /// Exports this cut list as deterministic RFC 4180 CSV text.
    pub fn to_csv(&self) -> String {
        let mut out = String::from(
            "profile,material,rate_code,member_count,net_length_m,stock_length_m,stock_bars,gross_stock_length_m,waste_length_m,waste_percent\n",
        );
        for line in &self.lines {
            out.push_str(&format!(
                "{},{},{},{},{:.4},{:.4},{},{:.4},{:.4},{:.2}\n",
                csv_escape(&line.profile_name),
                line.material.as_str(),
                csv_escape(&line.rate_code),
                line.member_count,
                line.net_length_m,
                line.stock_length_m,
                line.stock_bars_required,
                line.gross_stock_length_m,
                line.waste_length_m,
                line.waste_percent,
            ));
        }
        out
    }

    /// Converts each cut-list group into a linear [`ElementInput`] priced on gross stock length.
    pub fn to_cost_elements(&self) -> Vec<ElementInput> {
        self.lines
            .iter()
            .enumerate()
            .map(|(idx, line)| {
                let seed = format!(
                    "framing-cut:{}:{}:{}",
                    line.profile_name,
                    line.material.as_str(),
                    line.rate_code
                );
                ElementInput {
                    element_id: format!("FRM-{:02}-{}", idx + 1, line.profile_name),
                    node_id: None,
                    global_id: Some(ElementGuid::from_seed(seed.as_bytes())),
                    rate_code: line.rate_code.clone(),
                    description: format!(
                        "{} {} framing ({} bars @ {:.2} m, {:.1}% waste)",
                        line.material,
                        line.profile_name,
                        line.stock_bars_required,
                        line.stock_length_m,
                        line.waste_percent
                    ),
                    kind: ElementKind::Linear(LinearTakeoff {
                        work_section: line.material.work_section(),
                        length_m: line.gross_stock_length_m,
                    }),
                }
            })
            .collect()
    }
}

fn step_slope_positions(
    slope_len: f64,
    spacing: f64,
    eave_offset: f64,
    ridge_offset: f64,
) -> Result<Vec<f64>, ArchError> {
    let s_start = eave_offset;
    let s_end = slope_len - ridge_offset;
    if s_end < s_start - GEOM_TOL {
        return Err(ArchError::InvalidRoofGeometry(format!(
            "roof slope length ({slope_len:.3} m) is shorter than eave_offset + ridge_offset ({:.3} m)",
            eave_offset + ridge_offset
        )));
    }
    let mut positions = vec![s_start];
    let mut s = s_start + spacing;
    while s < s_end - GEOM_TOL {
        positions.push(s);
        s += spacing;
    }
    if s_end - s_start > GEOM_TOL {
        positions.push(s_end);
    }
    Ok(positions)
}

fn clip_line_to_polygon(
    poly: &[[f64; 2]],
    u: [f64; 2],
    v: [f64; 2],
    v_line: f64,
) -> Vec<(f64, f64)> {
    let n = poly.len();
    if n < 3 {
        return Vec::new();
    }
    let mut hits = Vec::new();
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        let va = dot2(a, v);
        let vb = dot2(b, v);
        let crosses = (va <= v_line && vb > v_line) || (vb <= v_line && va > v_line);
        if crosses {
            let t = (v_line - va) / (vb - va);
            let px = a[0] + t * (b[0] - a[0]);
            let py = a[1] + t * (b[1] - a[1]);
            hits.push(dot2([px, py], u));
        }
    }
    hits.sort_by(f64::total_cmp);
    let mut intervals = Vec::with_capacity(hits.len() / 2);
    for &[a, b] in hits.as_chunks::<2>().0 {
        if b - a > GEOM_TOL {
            intervals.push((a, b));
        }
    }
    intervals
}

fn subtract_interval(intervals: &[(f64, f64)], cut_a: f64, cut_b: f64) -> Vec<(f64, f64)> {
    let mut out = Vec::with_capacity(intervals.len() + 1);
    for &(a, b) in intervals {
        if cut_b <= a + GEOM_TOL || cut_a >= b - GEOM_TOL {
            out.push((a, b));
        } else {
            if cut_a > a + GEOM_TOL {
                out.push((a, cut_a));
            }
            if cut_b < b - GEOM_TOL {
                out.push((cut_b, b));
            }
        }
    }
    out
}

fn dot2(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn len3(v: [f64; 3]) -> f64 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

fn normalize3(v: [f64; 3]) -> Result<[f64; 3], ArchError> {
    let l = len3(v);
    if !l.is_finite() || l <= 1e-12 {
        return Err(ArchError::InvalidDimensions(
            "cannot normalize degenerate 3D framing axis".to_owned(),
        ));
    }
    Ok([v[0] / l, v[1] / l, v[2] / l])
}

fn csv_escape(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use aecr_cost::{ElementKind, WorkSection};
    use aecr_pig::{DatumAnchor, ElementGuid, NodeId};

    use super::{
        FloorFramingRule, FramingCutList, FramingMaterial, FramingMemberRole, FramingProfile,
        RoofPurlinRule, WallFramingRule, build_framing_breps, generate_floor_framing,
        generate_roof_purlins, generate_wall_framing,
    };
    use crate::error::ArchError;
    use crate::opening::{DoorSwing, OpeningKind, OpeningSpec};
    use crate::roof::{RoofEdge, RoofProfile, RoofSpec};
    use crate::slab::{SlabSpec, SlabVoid};
    use crate::wall::{LayerFunction, WallAssembly, WallLayer, WallSpec};

    fn timber_profile(name: &str, w: f64, d: f64) -> FramingProfile {
        FramingProfile {
            name: name.to_owned(),
            width_m: w,
            depth_m: d,
            material: FramingMaterial::TimberC24,
            rate_code: "ISO-TIMBER-C24".to_owned(),
        }
    }

    fn steel_profile(name: &str, w: f64, d: f64) -> FramingProfile {
        FramingProfile {
            name: name.to_owned(),
            width_m: w,
            depth_m: d,
            material: FramingMaterial::ColdFormedSteelS350,
            rate_code: "ISO-CFS-S350".to_owned(),
        }
    }

    fn sample_framed_wall() -> WallSpec {
        WallSpec {
            id: "W-FRM-01".to_owned(),
            guid: ElementGuid::from_seed(b"w-frm-01"),
            start: [0.0, 0.0],
            end: [5.0, 0.0],
            base_anchor: DatumAnchor::LevelDatum {
                level_id: NodeId(1),
                elevation_offset_m: 0.0,
            },
            top_anchor: None,
            start_grid: None,
            end_grid: None,
            base_elevation_m: 0.0,
            height_m: 2.8,
            assembly: WallAssembly {
                name: "Timber Stud Wall".to_owned(),
                layers: vec![WallLayer::new(
                    "Stud Core",
                    LayerFunction::Core,
                    0.095,
                    "C24",
                )],
            },
            openings: vec![
                OpeningSpec {
                    id: "DR-01".to_owned(),
                    guid: ElementGuid::from_seed(b"frm-dr-01"),
                    host_wall_id: "W-FRM-01".to_owned(),
                    kind: OpeningKind::Door {
                        swing: DoorSwing::LeftIn,
                        is_main_entrance: false,
                        leaf_clear_width_mm: 900.0,
                    },
                    offset_along_m: 0.6,
                    width_m: 0.9,
                    sill_m: 0.0,
                    head_m: 2.1,
                    frame_depth_m: 0.095,
                    rate_code: "ISO-DOOR-TIMBER".to_owned(),
                    phase: None,
                },
                OpeningSpec {
                    id: "WIN-01".to_owned(),
                    guid: ElementGuid::from_seed(b"frm-win-01"),
                    host_wall_id: "W-FRM-01".to_owned(),
                    kind: OpeningKind::Window {
                        glazing_ratio: 0.85,
                        openable_vent_ratio: 0.5,
                    },
                    offset_along_m: 2.6,
                    width_m: 1.2,
                    sill_m: 0.9,
                    head_m: 2.1,
                    frame_depth_m: 0.095,
                    rate_code: "ISO-WIN-ALUM".to_owned(),
                    phase: None,
                },
            ],
            work_section: WorkSection::CarpentryAndJoinery,
            rate_code: "ISO-TIMBER-WALL".to_owned(),
            phase: None,
        }
    }

    #[test]
    fn wall_framing_generates_all_member_roles_and_valid_breps() -> Result<(), ArchError> {
        let wall = sample_framed_wall();
        let rule = WallFramingRule {
            stud_spacing_m: 0.40,
            stud_profile: timber_profile("45x95", 0.045, 0.095),
            plate_profile: timber_profile("45x95", 0.045, 0.095),
            header_profile: timber_profile("45x195", 0.045, 0.195),
            double_top_plate: true,
            nogging_spacing_m: Some(1.2),
            jack_stud_count_per_side: 1,
        };

        let asm = generate_wall_framing(&wall, &rule)?;
        let count_role =
            |role: FramingMemberRole| asm.members.iter().filter(|m| m.role == role).count();

        assert_eq!(count_role(FramingMemberRole::BottomPlate), 2);
        assert_eq!(count_role(FramingMemberRole::TopPlate), 1);
        assert_eq!(count_role(FramingMemberRole::DoubleTopPlate), 1);
        assert!(count_role(FramingMemberRole::RegularStud) >= 5);
        assert_eq!(count_role(FramingMemberRole::KingStud), 4);
        assert_eq!(count_role(FramingMemberRole::JackStud), 4);
        assert_eq!(count_role(FramingMemberRole::Header), 2);
        assert_eq!(count_role(FramingMemberRole::SillPlate), 1);
        assert!(count_role(FramingMemberRole::TopCripple) >= 2);
        assert!(count_role(FramingMemberRole::BottomCripple) >= 2);
        assert!(count_role(FramingMemberRole::Nogging) >= 2);

        let (model, solids) = build_framing_breps(&asm)?;
        assert_eq!(solids.len(), asm.members.len());
        for solid in solids {
            let rep = model.check_manifold_and_euler(solid)?;
            assert_eq!(rep.genus, 0);
            assert!(rep.volume > 0.0);
        }
        Ok(())
    }

    #[test]
    fn floor_framing_clips_field_joists_and_doubles_void_trimmers() -> Result<(), ArchError> {
        let slab = SlabSpec {
            id: "SLAB-F01".to_owned(),
            guid: ElementGuid::from_seed(b"slab-f01"),
            level_anchor: DatumAnchor::LevelDatum {
                level_id: NodeId(1),
                elevation_offset_m: 0.0,
            },
            elevation_m: 3.0,
            thickness_m: 0.25,
            boundary_2d: vec![[0.0, 0.0], [6.0, 0.0], [6.0, 4.0], [0.0, 4.0]],
            voids: vec![SlabVoid {
                id: "STAIR-VOID".to_owned(),
                polygon_2d: vec![[2.0, 1.0], [4.0, 1.0], [4.0, 3.0], [2.0, 3.0]],
            }],
            is_structural: true,
            rate_code: "ISO-FLOOR".to_owned(),
            formwork_rate_code: None,
            skylights: Vec::new(),
        };
        let rule = FloorFramingRule {
            joist_spacing_m: 0.50,
            joist_profile: timber_profile("45x220", 0.045, 0.220),
            rim_profile: timber_profile("45x220", 0.045, 0.220),
            span_angle_rad: 0.0,
            double_trimmer_around_voids: true,
        };

        let asm = generate_floor_framing(&slab, &rule)?;
        let rims = asm
            .members
            .iter()
            .filter(|m| m.role == FramingMemberRole::RimJoist)
            .count();
        let trimmers = asm
            .members
            .iter()
            .filter(|m| m.role == FramingMemberRole::TrimmerJoist)
            .count();
        let clipped_short = asm
            .members
            .iter()
            .filter(|m| m.role == FramingMemberRole::FieldJoist && m.length_m() < 5.0)
            .count();

        assert_eq!(rims, 4);
        assert_eq!(trimmers, 8);
        assert!(clipped_short >= 4);

        let (model, solids) = build_framing_breps(&asm)?;
        assert_eq!(solids.len(), asm.members.len());
        for solid in solids {
            let rep = model.check_manifold_and_euler(solid)?;
            assert_eq!(rep.genus, 0);
        }
        Ok(())
    }

    #[test]
    fn roof_purlins_step_across_flat_monopitch_and_gable_planes() -> Result<(), ArchError> {
        let rule = RoofPurlinRule {
            purlin_spacing_m: 1.2,
            purlin_profile: steel_profile("Z150x65", 0.065, 0.150),
            eave_offset_m: 0.2,
            ridge_offset_m: 0.2,
        };

        for profile in [
            RoofProfile::Flat { slope_rad: 0.03 },
            RoofProfile::MonoPitch {
                pitch_deg: 15.0,
                high_edge: RoofEdge::MaxY,
            },
            RoofProfile::Gable {
                pitch_deg: 25.0,
                ridge_along_x: true,
            },
        ] {
            let roof = RoofSpec {
                id: "RF-01".to_owned(),
                guid: ElementGuid::from_seed(b"rf-purlin-01"),
                eave_elevation_m: 6.0,
                min_xy: [0.0, 0.0],
                max_xy: [8.0, 6.0],
                overhang_m: 0.5,
                thickness_m: 0.15,
                profile,
                rate_code: "ISO-ROOF".to_owned(),
                skylights: Vec::new(),
            };
            let asm = generate_roof_purlins(&roof, &rule)?;
            assert!(asm.members.len() >= 4);
            let (model, solids) = build_framing_breps(&asm)?;
            assert_eq!(solids.len(), asm.members.len());
            for solid in solids {
                let rep = model.check_manifold_and_euler(solid)?;
                assert_eq!(rep.genus, 0);
                assert!(rep.volume > 0.0);
            }
        }
        Ok(())
    }

    #[test]
    fn cut_list_optimizes_stock_bars_exports_csv_and_emits_cost_elements() -> Result<(), ArchError>
    {
        let wall = sample_framed_wall();
        let rule = WallFramingRule {
            stud_spacing_m: 0.60,
            stud_profile: timber_profile("45x95", 0.045, 0.095),
            plate_profile: timber_profile("45x95", 0.045, 0.095),
            header_profile: steel_profile("C150x45", 0.045, 0.150),
            double_top_plate: false,
            nogging_spacing_m: Some(1.2),
            jack_stud_count_per_side: 1,
        };
        let asm = generate_wall_framing(&wall, &rule)?;
        let cut_list = FramingCutList::from_assemblies(&[asm], 4.8)?;

        assert_eq!(cut_list.lines.len(), 2);
        assert!(cut_list.total_gross_stock_length_m >= cut_list.total_net_length_m);
        assert!(cut_list.overall_waste_percent >= 0.0 && cut_list.overall_waste_percent < 100.0);

        let csv = cut_list.to_csv();
        assert!(csv.starts_with("profile,material,rate_code,member_count,"));
        assert_eq!(csv.lines().count(), 3);

        let cost_items = cut_list.to_cost_elements();
        assert_eq!(cost_items.len(), 2);
        assert!(cost_items.iter().any(|item| matches!(
            item.kind,
            ElementKind::Linear(ref lin) if lin.work_section == WorkSection::CarpentryAndJoinery
        )));
        assert!(cost_items.iter().any(|item| matches!(
            item.kind,
            ElementKind::Linear(ref lin) if lin.work_section == WorkSection::Metalwork
        )));
        Ok(())
    }
}
