use std::f64::consts::PI;

use super::{
    DEFAULT_LAP_DIAMETER_MULTIPLIER, H10, H12, H16, H20, H25, REBAR_MASS_FACTOR_KG_PER_M_MM2,
    RebarCage3D, RebarMemberKind, RebarPolyline3D, RebarSpec, STANDARD_BS8666_STOCK_LENGTH_M,
    centerline_bend_radius_mm, mandrel_diameter_mm, polyline_length_m, rebar_mass_kg,
};
use crate::error::CostError;
use crate::rebar::{RebarGrade, bbs_to_csv};

fn fail(msg: impl Into<String>) -> CostError {
    CostError::InvalidGeometry {
        element_id: "rebar_cage_test".to_owned(),
        reason: msg.into(),
    }
}

fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn norm3(a: [f64; 3]) -> f64 {
    dot3(a, a).sqrt()
}

fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn circumradius_3pts(a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> Result<f64, CostError> {
    let ab = sub3(b, a);
    let bc = sub3(c, b);
    let ca = sub3(a, c);
    let denom = 2.0 * norm3(cross3(ab, bc));
    if denom <= 1.0e-12 {
        return Err(fail("collinear points have no finite circumradius"));
    }
    Ok(norm3(ab) * norm3(bc) * norm3(ca) / denom)
}

fn assert_all_within_cover(cage: &RebarCage3D) -> Result<(), CostError> {
    cage.validate_invariants()?;
    let (min_b, max_b) = cage.concrete_bounds_m;
    for bar in &cage.bars {
        let half_d = 0.5 * f64::from(bar.diameter_mm) * 1.0e-3;
        for pt in &bar.points_m {
            for (axis, &val) in pt.iter().enumerate() {
                assert!(val.is_finite());
                let lo = min_b[axis] + cage.cover_m + half_d;
                let hi = max_b[axis] - cage.cover_m - half_d;
                assert!(
                    val >= lo - 1.0e-12 && val <= hi + 1.0e-12,
                    "mark {} axis {axis}: {val} outside [{lo}, {hi}]",
                    bar.bar_mark
                );
            }
        }
    }
    Ok(())
}

fn verify_135_hook_in_yz(link: &RebarPolyline3D) -> Result<(), CostError> {
    let pts = &link.points_m;
    if pts.len() < 10 {
        return Err(fail("Shape51 link has too few points"));
    }
    // Hook 1 start tail (points[0] -> points[1]) enters top-right bend and exits along -Y.
    let v_hook1 = [0.0, pts[1][1] - pts[0][1], pts[1][2] - pts[0][2]];
    let v_top_leg = [0.0, -1.0, 0.0];
    let cos1 = dot3(v_hook1, v_top_leg) / norm3(v_hook1);
    let angle1_deg = cos1.acos().to_degrees();
    assert!(
        (angle1_deg - 135.0).abs() < 1.0e-6,
        "expected 135 deg hook1 angle, got {angle1_deg}"
    );

    // Hook 2 tail (points[n-2] -> points[n-1]) bends 135 deg from +Z right leg inward.
    let n = pts.len();
    let v_right_leg = [0.0, 0.0, 1.0];
    let v_hook2 = [
        0.0,
        pts[n - 1][1] - pts[n - 2][1],
        pts[n - 1][2] - pts[n - 2][2],
    ];
    let cos2 = dot3(v_right_leg, v_hook2) / norm3(v_hook2);
    let angle2_deg = cos2.acos().to_degrees();
    assert!(
        (angle2_deg - 135.0).abs() < 1.0e-6,
        "expected 135 deg hook2 angle, got {angle2_deg}"
    );

    // Verify helical longitudinal separation between Hook 1 and Hook 2 equals d_link.
    let x_sep = (pts[n - 1][0] - pts[0][0]).abs();
    let expected_sep = f64::from(link.diameter_mm) * 1.0e-3;
    assert!(
        (x_sep - expected_sep).abs() < 1.0e-9,
        "expected longitudinal hook separation {expected_sep} m, got {x_sep} m"
    );

    // Verify bend arc circumradius equals BS 8666 centerline bend radius.
    let r_expected = centerline_bend_radius_mm(link.diameter_mm)? * 1.0e-3;
    let r_measured = circumradius_3pts(pts[1], pts[3], pts[5])?;
    assert!(
        (r_measured - r_expected).abs() < 1.0e-9,
        "expected link bend radius {r_expected} m, got {r_measured} m"
    );
    Ok(())
}

#[test]
fn beam_cage_cover_end_zones_hooks_and_bbs_reconcile() -> Result<(), CostError> {
    let spec = RebarSpec::beam("B-101", 0.30, 0.60, 6.00, 0.035, 2, H16, 3, H20, H10, 0.20)
        .with_side_bars(2, H12)
        .with_end_zone_links(0.10, Some(1.20))
        .with_end_hooks(true);

    let cage = RebarCage3D::generate_beam(&spec)?;
    assert_all_within_cover(&cage)?;

    assert_eq!(cage.kind, RebarMemberKind::Beam);
    assert_eq!(cage.grade, RebarGrade::B500B);
    assert!((spec.c_nom_m() - 0.035).abs() < 1.0e-12);

    let top: Vec<_> = cage.bars.iter().filter(|b| b.bar_mark == "01").collect();
    let bot: Vec<_> = cage.bars.iter().filter(|b| b.bar_mark == "02").collect();
    let side: Vec<_> = cage.bars.iter().filter(|b| b.bar_mark == "03").collect();
    let links: Vec<_> = cage.bars.iter().filter(|b| b.bar_mark == "04").collect();

    assert_eq!(top.len(), 2);
    assert_eq!(bot.len(), 3);
    assert_eq!(side.len(), 2);
    assert!(!links.is_empty());
    assert_eq!(cage.bar_count(), 2 + 3 + 2 + links.len());

    // End-zone spacing (0.10 m over two 1.20 m zones) produces more links than uniform 0.20 m.
    let uniform_spec = RebarSpec::beam(
        "B-101-UNIF",
        0.30,
        0.60,
        6.00,
        0.035,
        2,
        H16,
        3,
        H20,
        H10,
        0.20,
    );
    let uniform_cage = RebarCage3D::generate_beam(&uniform_spec)?;
    let uniform_links = uniform_cage
        .bars
        .iter()
        .filter(|b| b.bar_mark == "03")
        .count();
    assert!(links.len() > uniform_links);

    // Check stirrup station spacing in end zones vs mid-span.
    let mut xs: Vec<f64> = links.iter().map(|l| l.points_m[0][0]).collect();
    xs.sort_by(|a, b| a.total_cmp(b));
    assert!((xs[0] - (0.035 + 0.005)).abs() < 1.0e-12);
    if let Some(&last_x) = xs.last() {
        assert!((last_x - (6.00 - 0.035 - 0.005)).abs() < 1.0e-12);
    }
    for pair in xs.windows(2) {
        let gap = pair[1] - pair[0];
        if pair[1] <= 0.04 + 1.20 + 1.0e-9 || pair[0] >= 5.96 - 1.20 - 1.0e-9 {
            assert!(gap <= 0.10 + 1.0e-9, "end zone gap {gap} exceeded 0.10 m");
        } else {
            assert!(gap <= 0.20 + 1.0e-9, "mid zone gap {gap} exceeded 0.20 m");
        }
    }

    // Check shape codes, mandrel diameters, 135-degree hooks, and 90-degree U-bar bends.
    for bar in &top {
        assert_eq!(bar.shape_code, "21");
        assert!((bar.mandrel_diameter_mm - 4.0 * 16.0).abs() < 1.0e-9);
    }
    for bar in &bot {
        assert_eq!(bar.shape_code, "21");
        assert!((bar.mandrel_diameter_mm - 7.0 * 20.0).abs() < 1.0e-9);
        let r_u = circumradius_3pts(bar.points_m[1], bar.points_m[3], bar.points_m[5])?;
        assert!((r_u - 4.0 * 0.020).abs() < 1.0e-9);
    }
    for bar in &side {
        assert_eq!(bar.shape_code, "21");
        assert!((bar.mandrel_diameter_mm - 4.0 * 12.0).abs() < 1.0e-9);
    }
    for link in &links {
        assert_eq!(link.shape_code, "51");
        assert!((link.mandrel_diameter_mm - 4.0 * 10.0).abs() < 1.0e-9);
        verify_135_hook_in_yz(link)?;
    }

    // Straight longitudinal bars produce Shape00 with exact cover + d/2 end clearance.
    for bar in uniform_cage
        .bars
        .iter()
        .filter(|b| b.bar_mark == "01" || b.bar_mark == "02")
    {
        assert_eq!(bar.shape_code, "00");
        assert_eq!(bar.points_m.len(), 2);
        let d_m = f64::from(bar.diameter_mm) * 1.0e-3;
        assert!((bar.cut_length_m - (6.00 - 2.0 * 0.035 - d_m)).abs() < 1.0e-12);
    }

    // Mass and density ratio reconciliation.
    let expected_mass: f64 = cage
        .bars
        .iter()
        .map(|b| REBAR_MASS_FACTOR_KG_PER_M_MM2 * f64::from(b.diameter_mm).powi(2) * b.cut_length_m)
        .sum();
    assert!((REBAR_MASS_FACTOR_KG_PER_M_MM2 - 0.006_165).abs() < 1.0e-12);
    assert!((cage.total_mass_kg() - expected_mass).abs() < 1.0e-12);
    let expected_ratio = expected_mass / (0.30 * 0.60 * 6.00);
    assert!((cage.rebar_ratio_kg_per_m3() - expected_ratio).abs() < 1.0e-12);

    // 1:1 BS 8666:2020 BBS reconciliation.
    let bbs = cage.compile_bbs("Beam Frame")?;
    assert_eq!(bbs.lines.len(), 4);
    let bbs_total_bars: usize = bbs.lines.iter().map(|l| l.total_bars as usize).sum();
    assert_eq!(bbs_total_bars, cage.bar_count());
    let csv = bbs_to_csv(&bbs);
    assert!(csv.contains("B-101,01,B16,"));
    assert!(csv.contains("B-101,04,B10,"));
    let rel_diff = (bbs.total_mass_kg - cage.total_mass_kg()).abs() / cage.total_mass_kg();
    assert!(
        rel_diff < 0.02,
        "BBS rounded mass ({:.3} kg) drifted from 3D mass ({:.3} kg)",
        bbs.total_mass_kg,
        cage.total_mass_kg()
    );
    Ok(())
}

#[test]
fn column_cage_with_seismic_links_and_8_bars_reconciles() -> Result<(), CostError> {
    let spec = RebarSpec::column("C1", 0.45, 0.45, 3.60, 0.040, 3, 3, H25, H10, 0.20)
        .with_side_bars(2, H25)
        .with_end_zone_links(0.10, None);

    let cage = RebarCage3D::generate_column(&spec)?;
    assert_all_within_cover(&cage)?;

    let main_bars: Vec<_> = cage.bars.iter().filter(|b| b.bar_mark == "01").collect();
    let links: Vec<_> = cage.bars.iter().filter(|b| b.bar_mark == "02").collect();
    assert_eq!(main_bars.len(), 8);
    assert!(!links.is_empty());

    // All 8 vertical bars span clear height with cover + d/2 end clearance and H25 mandrel compliance.
    let expected_len = 3.60 - 2.0 * 0.040 - 0.025;
    for bar in &main_bars {
        assert_eq!(bar.shape_code, "00");
        assert!((bar.cut_length_m - expected_len).abs() < 1.0e-12);
        assert!((bar.mandrel_diameter_mm - 7.0 * 25.0).abs() < 1.0e-9);
        assert!((bar.centerline_bend_radius_mm - 4.0 * 25.0).abs() < 1.0e-9);
        assert!((bar.mass_kg - 0.006_165 * 625.0 * expected_len).abs() < 1.0e-12);
    }

    // Verify denser bottom/top confinement spacing vs mid-height spacing.
    let mut zs: Vec<f64> = links.iter().map(|l| l.points_m[0][2]).collect();
    zs.sort_by(|a, b| a.total_cmp(b));
    let mut end_gaps = 0_usize;
    let mut mid_gaps = 0_usize;
    for pair in zs.windows(2) {
        let gap = pair[1] - pair[0];
        if gap <= 0.10 + 1.0e-9 {
            end_gaps += 1;
        } else {
            assert!(gap <= 0.20 + 1.0e-9);
            mid_gaps += 1;
        }
    }
    assert!(end_gaps >= 12);
    assert!(mid_gaps >= 10);

    // Check 135-degree hook angle in X-Y plane on first column link.
    let pts = &links[0].points_m;
    let n = pts.len();
    let v_hook1 = [pts[1][0] - pts[0][0], pts[1][1] - pts[0][1], 0.0];
    let v_top = [-1.0, 0.0, 0.0];
    let ang1 = (dot3(v_hook1, v_top) / norm3(v_hook1)).acos().to_degrees();
    assert!((ang1 - 135.0).abs() < 1.0e-6);

    let v_right = [0.0, 1.0, 0.0];
    let v_hook2 = [
        pts[n - 1][0] - pts[n - 2][0],
        pts[n - 1][1] - pts[n - 2][1],
        0.0,
    ];
    let ang2 = (dot3(v_right, v_hook2) / norm3(v_hook2))
        .acos()
        .to_degrees();
    assert!((ang2 - 135.0).abs() < 1.0e-6);

    // Mass reconciliation and BS 8666 BBS parity.
    let bbs = cage.compile_bbs("Column Package")?;
    assert_eq!(bbs.lines.len(), 2);
    assert_eq!(bbs.lines[0].total_bars, 8);
    assert_eq!(bbs.lines[1].total_bars as usize, links.len());
    assert!(cage.rebar_ratio_kg_per_m3() > 50.0);
    Ok(())
}

#[test]
fn pad_footing_bottom_and_doubly_reinforced_cages_reconcile() -> Result<(), CostError> {
    // Bottom-only pad footing with 90-degree U-bar upstands (Shape21).
    let spec_bot =
        RebarSpec::pad_footing("F1", 2.40, 0.55, 2.00, 0.050, 10, H16).with_side_bars(12, H16);
    let cage_bot = RebarCage3D::generate_pad_footing(&spec_bot)?;
    assert_all_within_cover(&cage_bot)?;
    assert_eq!(cage_bot.bar_count(), 22);

    let x_bars: Vec<_> = cage_bot
        .bars
        .iter()
        .filter(|b| b.bar_mark == "01")
        .collect();
    let y_bars: Vec<_> = cage_bot
        .bars
        .iter()
        .filter(|b| b.bar_mark == "02")
        .collect();
    assert_eq!(x_bars.len(), 10);
    assert_eq!(y_bars.len(), 12);

    // Bottom Y layer sits cleanly on top of bottom X layer without centerline clash.
    let min_z_x = x_bars[0]
        .points_m
        .iter()
        .map(|p| p[2])
        .fold(f64::INFINITY, f64::min);
    let min_z_y = y_bars[0]
        .points_m
        .iter()
        .map(|p| p[2])
        .fold(f64::INFINITY, f64::min);
    assert!((min_z_x - (0.050 + 0.008)).abs() < 1.0e-12);
    assert!((min_z_y - (0.050 + 0.016 + 0.008)).abs() < 1.0e-12);
    for bar in x_bars.iter().chain(y_bars.iter()) {
        assert_eq!(bar.shape_code, "21");
        assert!((bar.mandrel_diameter_mm - 4.0 * 16.0).abs() < 1.0e-9);
        let r = circumradius_3pts(bar.points_m[1], bar.points_m[3], bar.points_m[5])?;
        assert!((r - 2.5 * 0.016).abs() < 1.0e-9);
    }

    // Doubly reinforced pad footing with top H12 mat and zero-side fallback.
    let spec_dbl = RebarSpec::pad_footing("F2", 2.20, 0.60, 2.20, 0.050, 9, H20)
        .with_side_bars(0, H20)
        .with_top_bars(7, H12)
        .with_end_hooks(false);
    let cage_dbl = RebarCage3D::generate(&spec_dbl)?;
    assert_all_within_cover(&cage_dbl)?;
    // side_bar_count == 0 mirrors bottom_bar_count (9 + 9) plus top mat (7 + 7) = 32 bars.
    assert_eq!(cage_dbl.bar_count(), 32);

    for bar in &cage_dbl.bars {
        assert_eq!(bar.shape_code, "00");
        let d_m = f64::from(bar.diameter_mm) * 1.0e-3;
        assert!((bar.cut_length_m - (2.20 - 2.0 * 0.050 - d_m)).abs() < 1.0e-12);
    }
    let expected_mass = 18.0 * 0.006_165 * 400.0 * (2.20 - 0.10 - 0.020)
        + 14.0 * 0.006_165 * 144.0 * (2.20 - 0.10 - 0.012);
    assert!((cage_dbl.total_mass_kg() - expected_mass).abs() < 1.0e-11);

    let bbs = cage_dbl.compile_bbs("Footing Pad")?;
    assert_eq!(bbs.lines.len(), 4);
    Ok(())
}

#[test]
fn mandrel_compliance_diameters_and_serde_roundtrip() -> Result<(), CostError> {
    let cases = [
        (H10, 40.0_f64, 25.0_f64),
        (H12, 48.0, 30.0),
        (H16, 64.0, 40.0),
        (H20, 140.0, 80.0),
        (H25, 175.0, 100.0),
    ];
    for (dia, exp_mandrel, exp_center_r) in cases {
        assert!((mandrel_diameter_mm(dia)? - exp_mandrel).abs() < 1.0e-12);
        assert!((centerline_bend_radius_mm(dia)? - exp_center_r).abs() < 1.0e-12);
        let mass = rebar_mass_kg(dia, 1.0)?;
        assert!((mass - 0.006_165 * f64::from(dia).powi(2)).abs() < 1.0e-12);
    }

    let spec = RebarSpec::beam(
        "B-JSON", 0.35, 0.55, 5.00, 0.035, 2, H16, 4, H25, H10, 0.175,
    )
    .with_end_zone_links(0.10, None)
    .with_end_hooks(true)
    .with_grade(RebarGrade::B500C);
    let cage = RebarCage3D::generate(&spec)?;
    assert_all_within_cover(&cage)?;

    // Area check for IfcReinforcingBar compatibility.
    let h25_bar = cage
        .bars
        .iter()
        .find(|b| b.diameter_mm == H25)
        .ok_or_else(|| fail("missing H25 bar"))?;
    let expected_area = PI * 0.025_f64.powi(2) * 0.25;
    assert!((h25_bar.cross_section_area_m2() - expected_area).abs() < 1.0e-12);
    assert_eq!(h25_bar.type_size(), "C25");
    assert!(h25_bar.bs8666_cutting_length_mm()? >= 4900);

    // JSON round-trip preserves exact geometry and reconciliation.
    let json = serde_json::to_string(&cage)?;
    let decoded: RebarCage3D = serde_json::from_str(&json)?;
    assert_eq!(decoded.bar_count(), cage.bar_count());
    assert!((decoded.total_mass_kg() - cage.total_mass_kg()).abs() < 1.0e-12);
    assert!(
        (polyline_length_m(&decoded.bars[0].points_m) - decoded.bars[0].cut_length_m).abs()
            < 1.0e-12
    );
    Ok(())
}

#[test]
fn rejects_invalid_cover_dimensions_spacing_hooks_and_invariants() -> Result<(), CostError> {
    // Cover exceeds half section width.
    let bad_cover = RebarSpec::beam(
        "B-BAD-COV",
        0.20,
        0.50,
        4.0,
        0.10,
        2,
        H16,
        2,
        H16,
        H10,
        0.20,
    );
    assert!(RebarCage3D::generate_beam(&bad_cover).is_err());

    // Zero or negative cover.
    let zero_cover = RebarSpec::beam(
        "B-ZERO-COV",
        0.30,
        0.50,
        4.0,
        0.0,
        2,
        H16,
        2,
        H16,
        H10,
        0.20,
    );
    assert!(RebarCage3D::generate_beam(&zero_cover).is_err());

    // Non-finite dimension.
    let nan_dim = RebarSpec::column("C-NAN", f64::NAN, 0.40, 3.0, 0.04, 2, 2, H20, H10, 0.15);
    assert!(RebarCage3D::generate_column(&nan_dim).is_err());

    // Section too narrow for BS 8666 link bends.
    let narrow_link = RebarSpec::beam(
        "B-NARROW", 0.12, 0.40, 4.0, 0.035, 2, H16, 2, H16, H12, 0.15,
    );
    assert!(RebarCage3D::generate_beam(&narrow_link).is_err());

    // Combined end zones >= member length.
    let bad_zone = RebarSpec::beam("B-ZONE", 0.30, 0.50, 3.0, 0.035, 2, H16, 2, H16, H10, 0.20)
        .with_end_zone_links(0.10, Some(1.60));
    assert!(RebarCage3D::generate_beam(&bad_zone).is_err());

    // Shallow footing rejects H25 90-degree BS 8666 hook that cannot fit inside thickness.
    let shallow_hook = RebarSpec::pad_footing("F-SHALLOW", 1.5, 0.18, 1.5, 0.050, 6, H25);
    assert!(RebarCage3D::generate_pad_footing(&shallow_hook).is_err());

    // Unsupported diameters, zero bar counts, and kind mismatch.
    let bad_dia = RebarSpec::beam("B-DIA", 0.30, 0.50, 4.0, 0.035, 2, 4, 2, H20, H10, 0.20);
    assert!(RebarCage3D::generate_beam(&bad_dia).is_err());
    let bad_col_bars = RebarSpec::column("C-BARS", 0.40, 0.40, 3.0, 0.04, 1, 2, H20, H10, 0.15);
    assert!(RebarCage3D::generate_column(&bad_col_bars).is_err());
    let footing_spec = RebarSpec::pad_footing("F-MISMATCH", 2.0, 0.5, 2.0, 0.05, 6, H16);
    assert!(RebarCage3D::generate_beam(&footing_spec).is_err());
    assert!(RebarCage3D::generate_column(&footing_spec).is_err());

    // Tampered cage triggers validate_invariants failure.
    let valid_beam = RebarSpec::beam("B-OK", 0.30, 0.50, 4.0, 0.035, 2, H16, 2, H20, H10, 0.20);
    let mut tampered = RebarCage3D::generate_beam(&valid_beam)?;
    tampered.bars[0].points_m[0][2] = 0.499;
    assert!(tampered.validate_invariants().is_err());
    Ok(())
}

fn bar_x_bounds(bar: &RebarPolyline3D) -> Result<(f64, f64), CostError> {
    if bar.points_m.len() != 2 {
        return Err(fail(format!(
            "expected 2-point straight bar for {}, got {}",
            bar.bar_mark,
            bar.points_m.len()
        )));
    }
    let x0 = bar.points_m[0][0];
    let x1 = bar.points_m[1][0];
    Ok((x0.min(x1), x0.max(x1)))
}

fn bar_yz(bar: &RebarPolyline3D) -> [f64; 2] {
    [bar.points_m[0][1], bar.points_m[0][2]]
}

fn verify_spliced_beam_group(
    pieces: &[&RebarPolyline3D],
    expected_runs: usize,
    dia_mm: u16,
    x_min_expected: f64,
    x_max_expected: f64,
    max_len: f64,
) -> Result<Vec<(f64, f64)>, CostError> {
    assert_eq!(pieces.len(), expected_runs * 2);
    let d_m = f64::from(dia_mm) * 1.0e-3;
    let expected_lap = DEFAULT_LAP_DIAMETER_MULTIPLIER * d_m;
    let expected_lat_offset = 1.1 * d_m;

    let mut splice_intervals = Vec::with_capacity(expected_runs);
    let (chunk_pairs, remainder) = pieces.as_chunks::<2>();
    assert!(remainder.is_empty());
    for &[p0, p1] in chunk_pairs {
        assert_eq!(p0.shape_code, "00");
        assert_eq!(p1.shape_code, "00");
        assert!(p0.cut_length_m <= max_len + 1.0e-6);
        assert!(p1.cut_length_m <= max_len + 1.0e-6);

        let (s0, e0) = bar_x_bounds(p0)?;
        let (s1, e1) = bar_x_bounds(p1)?;
        assert!((s0 - x_min_expected).abs() < 1.0e-12);
        assert!((e1 - x_max_expected).abs() < 1.0e-12);

        let overlap = e0 - s1;
        assert!(
            (overlap - expected_lap).abs() < 1.0e-12,
            "expected {expected_lap} m lap overlap, got {overlap} m"
        );

        let yz0 = bar_yz(p0);
        let yz1 = bar_yz(p1);
        let lat_dist = ((yz1[0] - yz0[0]).powi(2) + (yz1[1] - yz0[1]).powi(2)).sqrt();
        assert!(
            (lat_dist - expected_lat_offset).abs() < 1.0e-12,
            "expected lateral lap offset {expected_lat_offset} m, got {lat_dist} m"
        );

        splice_intervals.push((s1, e0));
    }

    for pair in splice_intervals.windows(2) {
        let c0 = 0.5 * (pair[0].0 + pair[0].1);
        let c1 = 0.5 * (pair[1].0 + pair[1].1);
        let center_sep = (c1 - c0).abs();
        assert!(
            center_sep >= 1.3 * expected_lap,
            "adjacent parallel splices not staggered: {center_sep} m < {} m",
            1.3 * expected_lap
        );
        assert!(
            pair[0].1 < pair[1].0 || pair[1].1 < pair[0].0,
            "adjacent parallel lap zones must not fall at same cross-section: {:?} vs {:?}",
            pair[0],
            pair[1]
        );
    }

    Ok(splice_intervals)
}

#[test]
fn beam_18m_three_bay_bs8666_stock_length_lap_splices() -> Result<(), CostError> {
    assert!((STANDARD_BS8666_STOCK_LENGTH_M - 12.0).abs() < 1.0e-12);
    assert!((DEFAULT_LAP_DIAMETER_MULTIPLIER - 40.0).abs() < 1.0e-12);

    let cover = 0.035;
    let base_spec = RebarSpec::beam("B-18M", 0.35, 0.65, 18.0, cover, 2, H16, 3, H20, H10, 0.20)
        .with_side_bars(2, H12)
        .with_end_zone_links(0.10, Some(1.20));

    let unsplit_cage = RebarCage3D::generate_beam(&base_spec)?;
    assert_all_within_cover(&unsplit_cage)?;
    assert!(
        unsplit_cage
            .bars
            .iter()
            .filter(|b| b.bar_mark == "02")
            .all(|b| b.cut_length_m > STANDARD_BS8666_STOCK_LENGTH_M)
    );

    let spliced_spec = base_spec.with_stock_length_m(STANDARD_BS8666_STOCK_LENGTH_M);
    let cage = RebarCage3D::generate_beam(&spliced_spec)?;
    assert_all_within_cover(&cage)?;

    for bar in &cage.bars {
        assert!(
            bar.cut_length_m <= STANDARD_BS8666_STOCK_LENGTH_M + 1.0e-6,
            "bar {} length {} m exceeded stock length",
            bar.bar_mark,
            bar.cut_length_m
        );
    }

    let top: Vec<_> = cage.bars.iter().filter(|b| b.bar_mark == "01").collect();
    let bot: Vec<_> = cage.bars.iter().filter(|b| b.bar_mark == "02").collect();
    let side: Vec<_> = cage.bars.iter().filter(|b| b.bar_mark == "03").collect();
    let links: Vec<_> = cage.bars.iter().filter(|b| b.bar_mark == "04").collect();

    let _ = verify_spliced_beam_group(
        &top,
        2,
        H16,
        cover + 0.008,
        18.0 - cover - 0.008,
        STANDARD_BS8666_STOCK_LENGTH_M,
    )?;
    let _ = verify_spliced_beam_group(
        &bot,
        3,
        H20,
        cover + 0.010,
        18.0 - cover - 0.010,
        STANDARD_BS8666_STOCK_LENGTH_M,
    )?;
    let _ = verify_spliced_beam_group(
        &side,
        2,
        H12,
        cover + 0.006,
        18.0 - cover - 0.006,
        STANDARD_BS8666_STOCK_LENGTH_M,
    )?;
    assert_eq!(
        links.len(),
        unsplit_cage
            .bars
            .iter()
            .filter(|b| b.bar_mark == "04")
            .count()
    );

    // No two longitudinal bar pieces whose X intervals overlap may touch or clash in 3D.
    let long_bars: Vec<_> = cage.bars.iter().filter(|b| b.shape_code == "00").collect();
    for (i, a) in long_bars.iter().enumerate() {
        let (sa, ea) = bar_x_bounds(a)?;
        let yza = bar_yz(a);
        for b in long_bars.iter().skip(i + 1) {
            let (sb, eb) = bar_x_bounds(b)?;
            if sa.max(sb) < ea.min(eb) - 1.0e-9 {
                let yzb = bar_yz(b);
                let dist = ((yza[0] - yzb[0]).powi(2) + (yza[1] - yzb[1]).powi(2)).sqrt();
                let min_clear = 0.5 * f64::from(a.diameter_mm + b.diameter_mm) * 1.0e-3;
                assert!(
                    dist >= min_clear - 1.0e-12,
                    "longitudinal bar clash between {} and {}: dist={dist:.6} < {min_clear:.6}",
                    a.bar_mark,
                    b.bar_mark
                );
            }
        }
    }

    // Exact steel mass conservation: spliced mass == unsplit mass + exact 40d lap steel per splice.
    let expected_lap_mass = 2.0 * rebar_mass_kg(H16, 40.0 * 0.016)?
        + 3.0 * rebar_mass_kg(H20, 40.0 * 0.020)?
        + 2.0 * rebar_mass_kg(H12, 40.0 * 0.012)?;
    assert!(
        ((cage.total_mass_kg() - unsplit_cage.total_mass_kg()) - expected_lap_mass).abs() < 1.0e-11
    );

    // BBS entries and compile_bbs reconciliation.
    let entries = cage.to_bbs_entries()?;
    let entry_bars: usize = entries.iter().map(|e| e.bars_per_member as usize).sum();
    assert_eq!(entry_bars, cage.bar_count());

    let bbs = cage.compile_bbs("18m 3-Bay Beam")?;
    let bbs_bars: usize = bbs.lines.iter().map(|l| l.total_bars as usize).sum();
    assert_eq!(bbs_bars, cage.bar_count());
    for line in &bbs.lines {
        assert!(line.cutting_length_mm <= 12_000);
    }
    let rel_diff = (bbs.total_mass_kg - cage.total_mass_kg()).abs() / cage.total_mass_kg();
    assert!(
        rel_diff < 0.01,
        "BBS rounded mass ({:.3} kg) drifted from 3D mass ({:.3} kg)",
        bbs.total_mass_kg,
        cage.total_mass_kg()
    );
    Ok(())
}

#[test]
fn stock_length_stagger_fallback_column_dense_beam_and_hooked_bars() -> Result<(), CostError> {
    // 1. Near 2x stock length (clear bar length == 23.20 m = 2*12.0 - 0.80) forces midpoint stagger.
    let beam_23m_len = 23.20 + 2.0 * 0.035 + 0.020;
    let spec_23m = RebarSpec::beam(
        "B-23M",
        0.35,
        0.65,
        beam_23m_len,
        0.035,
        2,
        H20,
        2,
        H20,
        H10,
        0.20,
    )
    .with_stock_length_m(12.0);
    let cage_23m = RebarCage3D::generate_beam(&spec_23m)?;
    assert_all_within_cover(&cage_23m)?;
    for bar in &cage_23m.bars {
        assert!(bar.cut_length_m <= 12.0 + 1.0e-6);
    }
    let top_23m: Vec<_> = cage_23m
        .bars
        .iter()
        .filter(|b| b.bar_mark == "01")
        .collect();
    assert_eq!(top_23m.len(), 5);
    let c_even = 0.5 * (bar_x_bounds(top_23m[0])?.1 + bar_x_bounds(top_23m[1])?.0);
    let c_odd_1 = 0.5 * (bar_x_bounds(top_23m[2])?.1 + bar_x_bounds(top_23m[3])?.0);
    let c_odd_2 = 0.5 * (bar_x_bounds(top_23m[3])?.1 + bar_x_bounds(top_23m[4])?.0);
    assert!((c_even - c_odd_1).abs() >= 1.3 * 0.80);
    assert!((c_even - c_odd_2).abs() >= 1.3 * 0.80);

    // 2. Dense 5-bar bottom beam triggers inward Z-offset fallback cleanly.
    let dense_spec = RebarSpec::beam(
        "B-DENSE", 0.30, 0.60, 18.0, 0.035, 2, H16, 5, H20, H10, 0.20,
    )
    .with_stock_length_m(12.0);
    let dense_cage = RebarCage3D::generate_beam(&dense_spec)?;
    assert_all_within_cover(&dense_cage)?;
    let dense_bot: Vec<_> = dense_cage
        .bars
        .iter()
        .filter(|b| b.bar_mark == "02")
        .collect();
    let _ = verify_spliced_beam_group(
        &dense_bot,
        5,
        H20,
        0.035 + 0.010,
        18.0 - 0.035 - 0.010,
        12.0,
    )?;

    // 3. Tall 15.0 m column splits vertical Shape 00 bars along Z with inward lateral offsets.
    let col_spec = RebarSpec::column("C-15M", 0.45, 0.45, 15.0, 0.040, 3, 3, H25, H10, 0.20)
        .with_side_bars(2, H25)
        .with_stock_length_m(12.0);
    let col_cage = RebarCage3D::generate_column(&col_spec)?;
    assert_all_within_cover(&col_cage)?;
    let col_main: Vec<_> = col_cage
        .bars
        .iter()
        .filter(|b| b.bar_mark == "01")
        .collect();
    assert_eq!(col_main.len(), 16);
    for bar in &col_cage.bars {
        assert!(bar.cut_length_m <= 12.0 + 1.0e-6);
    }
    let (col_pairs, col_rem) = col_main.as_chunks::<2>();
    assert!(col_rem.is_empty());
    for &[p0, p1] in col_pairs {
        let z0_hi = p0.points_m[0][2].max(p0.points_m[1][2]);
        let z1_lo = p1.points_m[0][2].min(p1.points_m[1][2]);
        assert!(((z0_hi - z1_lo) - 40.0 * 0.025).abs() < 1.0e-12);
        let dx = p1.points_m[0][0] - p0.points_m[0][0];
        let dy = p1.points_m[0][1] - p0.points_m[0][1];
        assert!(((dx * dx + dy * dy).sqrt() - 1.1 * 0.025).abs() < 1.0e-12);
    }

    // 4. Pad footing with end_hooks=false and length > stock length splits X/Y mat Shape 00 bars.
    let strip_spec = RebarSpec::pad_footing("F-15M", 15.0, 0.60, 3.0, 0.050, 6, H16)
        .with_side_bars(10, H16)
        .with_end_hooks(false)
        .with_stock_length_m(12.0);
    let strip_cage = RebarCage3D::generate_pad_footing(&strip_spec)?;
    assert_all_within_cover(&strip_cage)?;
    for bar in &strip_cage.bars {
        assert!(bar.cut_length_m <= 12.0 + 1.0e-6);
    }
    assert_eq!(
        strip_cage
            .bars
            .iter()
            .filter(|b| b.bar_mark == "01")
            .count(),
        12
    );
    assert_eq!(
        strip_cage
            .bars
            .iter()
            .filter(|b| b.bar_mark == "02")
            .count(),
        10
    );

    // 5. Hooked Shape 21 bars remain unsplit, and legacy JSON without max_stock_length_m deserializes to None.
    let hooked_spec = RebarSpec::beam("B-HOOK", 0.35, 0.65, 18.0, 0.035, 2, H16, 3, H20, H10, 0.20)
        .with_end_hooks(true)
        .with_stock_length_m(12.0);
    let hooked_cage = RebarCage3D::generate_beam(&hooked_spec)?;
    assert_all_within_cover(&hooked_cage)?;
    assert_eq!(
        hooked_cage
            .bars
            .iter()
            .filter(|b| b.shape_code == "21")
            .count(),
        5
    );

    let mut json_val = serde_json::to_value(&hooked_spec)?;
    if let Some(obj) = json_val.as_object_mut() {
        let _ = obj.remove("max_stock_length_m");
    }
    let decoded_spec: RebarSpec = serde_json::from_value(json_val)?;
    assert_eq!(decoded_spec.max_stock_length_m, None);
    Ok(())
}

#[test]
fn rejects_invalid_max_stock_length_m() -> Result<(), CostError> {
    let base = RebarSpec::beam("B-INV", 0.35, 0.65, 18.0, 0.035, 2, H16, 3, H20, H10, 0.20);

    for bad_len in [0.0, -12.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let spec = base.clone().with_stock_length_m(bad_len);
        assert!(
            RebarCage3D::generate_beam(&spec).is_err(),
            "expected error for max_stock_length_m={bad_len}"
        );
    }

    // Stock length <= 40d lap length (0.80 m for H20, 0.64 m for H16) must be rejected.
    for too_short in [0.50, 0.80] {
        let spec = base.clone().with_stock_length_m(too_short);
        assert!(
            RebarCage3D::generate_beam(&spec).is_err(),
            "expected error for stock length <= 40d ({too_short} m)"
        );
    }

    // Tiny section unable to fit 1.1*d lateral offset for H25 within cover bounds must error.
    let tight_base = RebarSpec::beam(
        "B-TIGHT", 0.14, 0.16, 15.0, 0.035, 1, H25, 1, H25, H10, 0.20,
    );
    assert!(RebarCage3D::generate_beam(&tight_base).is_ok());
    let tight_spliced = tight_base.with_stock_length_m(12.0);
    assert!(RebarCage3D::generate_beam(&tight_spliced).is_err());

    Ok(())
}
