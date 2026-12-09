//! Architectural B-Rep builder FluxBench suite for `aecr-arch`.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::f64::consts::FRAC_PI_2;
use std::process::ExitCode;

use aecr::arch::{
    ArcWallSpec, CurtainGridSpacing, CurtainPanelKind, CurtainWallSpec, MullionProfile, RoofEdge,
    RoofProfile, RoofSpec, SlantedWallSpec, StairFlight, StairLanding, StairSpec,
    build_arc_wall_brep, build_curtain_wall_breps, build_slanted_wall_brep,
};
use aecr::pig::ElementGuid;
use fluxbench::flux;
use fluxbench::prelude::*;

#[flux::bench(group = "arch_brep", throughput_elements = 3)]
fn build_roof_brep(b: &mut Bencher) {
    let flat = RoofSpec {
        id: "ROOF-FLAT".to_owned(),
        guid: ElementGuid::from_seed(b"bench:roof-flat"),
        eave_elevation_m: 10.0,
        min_xy: [0.0, 0.0],
        max_xy: [18.0, 12.0],
        overhang_m: 0.6,
        thickness_m: 0.30,
        profile: RoofProfile::Flat { slope_rad: 0.02 },
        rate_code: "ROOF-FLAT-300".to_owned(),
        skylights: Vec::new(),
    };
    let monopitch = RoofSpec {
        id: "ROOF-MONO".to_owned(),
        guid: ElementGuid::from_seed(b"bench:roof-mono"),
        eave_elevation_m: 10.0,
        min_xy: [0.0, 0.0],
        max_xy: [14.0, 9.0],
        overhang_m: 0.5,
        thickness_m: 0.25,
        profile: RoofProfile::MonoPitch {
            pitch_deg: 15.0,
            high_edge: RoofEdge::MaxY,
        },
        rate_code: "ROOF-MONO-250".to_owned(),
        skylights: Vec::new(),
    };
    let gable = RoofSpec {
        id: "ROOF-GABLE".to_owned(),
        guid: ElementGuid::from_seed(b"bench:roof-gable"),
        eave_elevation_m: 10.0,
        min_xy: [0.0, 0.0],
        max_xy: [16.0, 10.0],
        overhang_m: 0.6,
        thickness_m: 0.25,
        profile: RoofProfile::Gable {
            pitch_deg: 28.0,
            ridge_along_x: true,
        },
        rate_code: "ROOF-GABLE-250".to_owned(),
        skylights: Vec::new(),
    };

    b.iter(|| {
        let f_cnt = flat.build_brep().map_or(0, |(_, s)| s.len());
        let m_cnt = monopitch.build_brep().map_or(0, |(_, s)| s.len());
        let g_cnt = gable.build_brep().map_or(0, |(_, s)| s.len());
        f_cnt + m_cnt + g_cnt
    });
}

#[flux::bench(group = "arch_brep", throughput_elements = 1)]
fn build_stair_brep(b: &mut Bencher) {
    let stair = StairSpec {
        id: "STAIR-CORE-01".to_owned(),
        guid: ElementGuid::from_seed(b"bench:stair-core-01"),
        flights: vec![
            StairFlight {
                id: "FLT-01".to_owned(),
                origin: [0.0, 0.0, 0.0],
                direction: [1.0, 0.0],
                riser_count: 10,
                riser_height_mm: 165.0,
                tread_going_mm: 280.0,
                clear_width_mm: 1200.0,
                waist_thickness_mm: 175.0,
                nosing_mm: 20.0,
            },
            StairFlight {
                id: "FLT-02".to_owned(),
                origin: [2.8, 1.4, 1.65],
                direction: [-1.0, 0.0],
                riser_count: 10,
                riser_height_mm: 165.0,
                tread_going_mm: 280.0,
                clear_width_mm: 1200.0,
                waist_thickness_mm: 175.0,
                nosing_mm: 20.0,
            },
        ],
        landings: vec![StairLanding {
            id: "LND-MID".to_owned(),
            origin: [2.8, 0.0, 1.65],
            direction: [1.0, 0.0],
            length_mm: 1400.0,
            width_mm: 2600.0,
            thickness_mm: 200.0,
        }],
        is_accessible_route: false,
        has_closed_risers: true,
        has_handrails_both_sides: true,
    };

    b.iter(|| stair.build_brep().map_or(0, |(_, solids)| solids.len()));
}

#[flux::bench(group = "arch_brep", throughput_elements = 1)]
fn build_curtain_wall_breps_bench(b: &mut Bencher) {
    let mut panel_overrides = BTreeMap::new();
    for col in 0..8 {
        panel_overrides.insert(
            (col, 0),
            CurtainPanelKind::Spandrel {
                thickness_m: 0.08,
                material: "InsulatedAluminum".to_owned(),
            },
        );
    }
    let spec = CurtainWallSpec {
        name: "CW-SOUTH-L01".to_owned(),
        start_xy: [0.0, 0.0],
        end_xy: [12.0, 0.0],
        base_z_m: 0.0,
        height_m: 3.6,
        vertical_grid: CurtainGridSpacing::FixedDistance(1.5),
        horizontal_grid: CurtainGridSpacing::ExplicitOffsets(vec![0.9, 2.7]),
        mullion: MullionProfile {
            width_m: 0.06,
            depth_m: 0.15,
            material: "AnodizedAluminum".to_owned(),
        },
        default_panel: CurtainPanelKind::Glazed {
            thickness_m: 0.028,
            u_value_w_m2k: 1.4,
        },
        panel_overrides,
        merged_cells: BTreeMap::new(),
        mullion_overrides: BTreeMap::new(),
    };

    b.iter(|| build_curtain_wall_breps(&spec).map_or(0, |models| models.len()));
}

#[flux::bench(group = "arch_brep", throughput_elements = 1)]
fn build_slanted_wall_brep_bench(b: &mut Bencher) {
    let spec = SlantedWallSpec {
        start_xy: [0.0, 0.0],
        end_xy: [10.0, 0.0],
        base_z_m: 0.0,
        height_m: 4.2,
        thickness_m: 0.25,
        tilt_rad: 12.0_f64.to_radians(),
    };

    b.iter(|| build_slanted_wall_brep(&spec).map_or(0, |model| model.solids.len()));
}

#[flux::bench(group = "arch_brep", throughput_elements = 1)]
fn build_arc_wall_brep_bench(b: &mut Bencher) {
    let spec = ArcWallSpec {
        center_xy: [0.0, 0.0],
        radius_m: 8.0,
        start_angle_rad: 0.0,
        end_angle_rad: FRAC_PI_2,
        base_z_m: 0.0,
        height_m: 3.6,
        thickness_m: 0.25,
        segments: 24,
    };

    b.iter(|| build_arc_wall_brep(&spec).map_or(0, |model| model.solids.len()));
}

fn main() -> ExitCode {
    if let Err(err) = fluxbench::run() {
        eprintln!("fluxbench error: {err:#}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
