#![forbid(unsafe_code)]
//! End-to-end multiphysics verification tests for seismic response-spectrum, plastic-hinge
//! pushover with N2 performance point, shallow and pile group foundations, ISO 52016-1 annual
//! building energy, Perez daylight autonomy, and ISO 3382 room acoustics wired into `aecr-pig`.

use aecr_pig::physics::schema::{
    AcousticSurfaceSpec, DesignSpectrumSpec, ModalCombinationRuleSpec, PushoverHingeSpec,
    PushoverLateralLoadSpec, StructuralMaterialSpec, StructuralSectionSpec,
};
use aecr_pig::physics::{
    PigPhysicsSpec, StructuralEvalConfig, verify_mep_acoustics, verify_mep_thermal,
    verify_structural,
};
use aecr_pig::{
    ActorId, CheckKind, Command, CommandBus, ContentHash, ElementGuid, NodeId, NodeKind, PigError,
    PigNode, PigSnapshot, Tier2Config, VerificationPipeline, VerificationState,
    register_and_run_tier2_cpu, verify_snapshot_tier2_cpu,
};
use femr::core::DofMask;
use mepr::acoustics::SurfaceAxis;
use mepr::thermal::{
    GlazingAssembly, GlazingElement, InternalLoad, MaterialLayer, OpaqueAssembly, OpaqueWall,
    SurfaceFilm, ThermalZone, ZoneEnvelope,
};
use numr::runtime::Runtime;
use numr::runtime::cpu::{CpuDevice, CpuRuntime};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn spec_node(
    id: u64,
    name: &str,
    kind: NodeKind,
    inputs: Vec<NodeId>,
    spec: &PigPhysicsSpec,
) -> Result<PigNode, PigError> {
    Ok(PigNode {
        id: NodeId(id),
        guid: ElementGuid::from_seed(format!("mp-{id}-{name}").as_bytes()),
        name: name.to_owned(),
        kind,
        inputs,
        anchors: Vec::new(),
        payload: spec.to_payload()?,
        content_hash: ContentHash::ZERO,
    })
}

fn commit_nodes(nodes: Vec<PigNode>) -> Result<PigSnapshot, PigError> {
    let mut bus = CommandBus::new();
    let cmds: Vec<Command> = nodes
        .into_iter()
        .map(|node| Command::UpsertNode { node })
        .collect();
    bus.apply_batch(ActorId::new("multiphysics-test"), 1_000, cmds)?;
    Ok(bus.snapshot())
}

/// Builds a 2D single-bay portal frame with lumped roof mass suitable for modal, seismic
/// response-spectrum, and plastic-hinge pushover analysis.
fn build_portal_frame_nodes() -> Result<Vec<PigNode>, PigError> {
    let n1 = spec_node(
        1,
        "BaseLeft",
        NodeKind::Datum,
        vec![],
        &PigPhysicsSpec::StructuralNode {
            coords_m: Some([0.0, 0.0, 0.0]),
            restraint: DofMask::fixed(),
            lumped_mass_kg: [0.0; 6],
        },
    )?;
    let n2 = spec_node(
        2,
        "BaseRight",
        NodeKind::Datum,
        vec![],
        &PigPhysicsSpec::StructuralNode {
            coords_m: Some([6.0, 0.0, 0.0]),
            restraint: DofMask::fixed(),
            lumped_mass_kg: [0.0; 6],
        },
    )?;
    let n3 = spec_node(
        3,
        "RoofLeft",
        NodeKind::Datum,
        vec![],
        &PigPhysicsSpec::StructuralNode {
            coords_m: Some([0.0, 0.0, 4.0]),
            restraint: DofMask::free(),
            lumped_mass_kg: [25_000.0, 25_000.0, 25_000.0, 0.0, 0.0, 0.0],
        },
    )?;
    let n4 = spec_node(
        4,
        "RoofRight",
        NodeKind::Datum,
        vec![],
        &PigPhysicsSpec::StructuralNode {
            coords_m: Some([6.0, 0.0, 4.0]),
            restraint: DofMask::free(),
            lumped_mass_kg: [25_000.0, 25_000.0, 25_000.0, 0.0, 0.0, 0.0],
        },
    )?;

    let col_sec = StructuralSectionSpec::ISection {
        depth_m: 0.30,
        flange_width_m: 0.30,
        flange_thick_m: 0.019,
        web_thick_m: 0.011,
    };
    let beam_sec = StructuralSectionSpec::ISection {
        depth_m: 0.36,
        flange_width_m: 0.17,
        flange_thick_m: 0.013,
        web_thick_m: 0.008,
    };

    let c1 = spec_node(
        5,
        "ColLeft",
        NodeKind::Assembly,
        vec![NodeId(1), NodeId(3)],
        &PigPhysicsSpec::StructuralColumn {
            start_node: NodeId(1),
            end_node: NodeId(3),
            material: StructuralMaterialSpec::SteelS355,
            section: col_sec.clone(),
            member_design: None,
            ref_vector: None,
            timoshenko: false,
            story_drift_limit_ratio: None,
        },
    )?;
    let c2 = spec_node(
        6,
        "ColRight",
        NodeKind::Assembly,
        vec![NodeId(2), NodeId(4)],
        &PigPhysicsSpec::StructuralColumn {
            start_node: NodeId(2),
            end_node: NodeId(4),
            material: StructuralMaterialSpec::SteelS355,
            section: col_sec,
            member_design: None,
            ref_vector: None,
            timoshenko: false,
            story_drift_limit_ratio: None,
        },
    )?;
    let b1 = spec_node(
        7,
        "RoofBeam",
        NodeKind::Assembly,
        vec![NodeId(3), NodeId(4)],
        &PigPhysicsSpec::StructuralBeam {
            start_node: NodeId(3),
            end_node: NodeId(4),
            material: StructuralMaterialSpec::SteelS355,
            section: beam_sec,
            member_design: None,
            ref_vector: None,
            timoshenko: false,
        },
    )?;

    Ok(vec![n1, n2, n3, n4, c1, c2, b1])
}

#[test]
fn response_spectrum_ec8_cqc_and_asce7_srss_through_verify_structural() -> TestResult {
    let device = CpuDevice::new();
    let client = CpuRuntime::default_client(&device);

    // 1. Eurocode 8 CQC passing case
    let mut nodes_ec8 = build_portal_frame_nodes()?;
    nodes_ec8.push(spec_node(
        10,
        "EC8Spectrum",
        NodeKind::Parameter,
        vec![],
        &PigPhysicsSpec::StructuralResponseSpectrum {
            spectrum: DesignSpectrumSpec::Eurocode8 {
                ag_m_s2: 2.5,
                soil_s: 1.2,
                tb_s: 0.15,
                tc_s: 0.50,
                td_s: 2.00,
                behavior_q: 2.0,
                importance_gamma_i: 1.0,
            },
            direction: [1.0, 0.0, 0.0],
            combination: ModalCombinationRuleSpec::Cqc {
                damping_ratio: 0.05,
            },
            max_base_shear_kn: Some(500.0),
            min_effective_mass_ratio: Some(0.85),
        },
    )?);
    let snap_ec8 = commit_nodes(nodes_ec8)?;
    let cfg = StructuralEvalConfig {
        modal_modes: 6,
        ..StructuralEvalConfig::default()
    };
    let rep_ec8 = verify_structural::<CpuRuntime>(&client, &snap_ec8, &cfg)?;
    assert!(rep_ec8.active);
    let sum_ec8 = rep_ec8
        .summary
        .ok_or("expected structural summary for EC8 response spectrum")?;
    let base_shear_ec8 = sum_ec8
        .seismic_base_shear_kn
        .ok_or("expected seismic_base_shear_kn")?;
    let eff_mass_ec8 = sum_ec8
        .seismic_effective_mass_ratio
        .ok_or("expected seismic_effective_mass_ratio")?;
    assert!(base_shear_ec8 > 10.0 && base_shear_ec8 < 500.0);
    assert!(eff_mass_ec8 >= 0.85);
    assert!(
        !rep_ec8
            .diagnostics
            .iter()
            .any(|d| d.code == "FEMR_SEISMIC_SHEAR_EXCEEDED" || d.code == "FEMR_SEISMIC_MASS_LOW")
    );

    // 2. ASCE 7 SRSS with tight shear limit to trigger FEMR_SEISMIC_SHEAR_EXCEEDED
    let mut nodes_asce = build_portal_frame_nodes()?;
    nodes_asce.push(spec_node(
        11,
        "ASCE7Spectrum",
        NodeKind::Parameter,
        vec![],
        &PigPhysicsSpec::StructuralResponseSpectrum {
            spectrum: DesignSpectrumSpec::Asce7 {
                sds_g: 1.0,
                sd1_g: 0.6,
                tl_s: 8.0,
                r_factor: 3.0,
                importance_ie: 1.0,
            },
            direction: [1.0, 0.0, 0.0],
            combination: ModalCombinationRuleSpec::Srss,
            max_base_shear_kn: Some(1.0),
            min_effective_mass_ratio: Some(0.9999),
        },
    )?);
    let snap_asce = commit_nodes(nodes_asce)?;
    let rep_asce = verify_structural::<CpuRuntime>(&client, &snap_asce, &cfg)?;
    let sum_asce = rep_asce
        .summary
        .ok_or("expected structural summary for ASCE 7 response spectrum")?;
    assert!(sum_asce.seismic_base_shear_kn.unwrap_or(0.0) > 1.0);
    assert!(
        rep_asce
            .diagnostics
            .iter()
            .any(|d| d.code == "FEMR_SEISMIC_SHEAR_EXCEEDED")
    );
    Ok(())
}

#[test]
fn pushover_with_n2_performance_point_through_verify_structural() -> TestResult {
    let device = CpuDevice::new();
    let client = CpuRuntime::default_client(&device);

    let mut nodes = build_portal_frame_nodes()?;
    nodes.push(spec_node(
        10,
        "EC8Spectrum",
        NodeKind::Parameter,
        vec![],
        &PigPhysicsSpec::StructuralResponseSpectrum {
            spectrum: DesignSpectrumSpec::Eurocode8 {
                ag_m_s2: 2.5,
                soil_s: 1.2,
                tb_s: 0.15,
                tc_s: 0.50,
                td_s: 2.00,
                behavior_q: 1.0,
                importance_gamma_i: 1.0,
            },
            direction: [1.0, 0.0, 0.0],
            combination: ModalCombinationRuleSpec::Cqc {
                damping_ratio: 0.05,
            },
            max_base_shear_kn: None,
            min_effective_mass_ratio: Some(0.50),
        },
    )?);
    nodes.push(spec_node(
        11,
        "PushoverX",
        NodeKind::Parameter,
        vec![],
        &PigPhysicsSpec::StructuralPushover {
            control_node_key: "RoofLeft".to_owned(),
            control_dof: 0,
            target_displacement_m: 0.12,
            initial_steps: 12,
            lateral_loads: vec![
                PushoverLateralLoadSpec {
                    node_key: "RoofLeft".to_owned(),
                    fx_n: 50_000.0,
                    fy_n: 0.0,
                    fz_n: 0.0,
                },
                PushoverLateralLoadSpec {
                    node_key: "RoofRight".to_owned(),
                    fx_n: 50_000.0,
                    fy_n: 0.0,
                    fz_n: 0.0,
                },
            ],
            hinges: vec![
                PushoverHingeSpec {
                    member_key: "ColLeft".to_owned(),
                    yield_moment_n_m: 150_000.0,
                    post_yield_hardening_alpha: 0.05,
                    ultimate_rotation_rad: 0.04,
                },
                PushoverHingeSpec {
                    member_key: "ColRight".to_owned(),
                    yield_moment_n_m: 150_000.0,
                    post_yield_hardening_alpha: 0.05,
                    ultimate_rotation_rad: 0.04,
                },
            ],
            max_ductility_demand: Some(10.0),
        },
    )?);

    let snap = commit_nodes(nodes)?;
    let cfg = StructuralEvalConfig {
        modal_modes: 6,
        ..StructuralEvalConfig::default()
    };
    let rep = verify_structural::<CpuRuntime>(&client, &snap, &cfg)?;
    let sum = rep
        .summary
        .ok_or("expected structural summary for pushover")?;
    let peak_kn = sum
        .pushover_peak_base_shear_kn
        .ok_or("expected pushover_peak_base_shear_kn")?;
    let ductility = sum
        .pushover_ductility_demand
        .ok_or("expected pushover_ductility_demand from N2 performance point")?;
    assert!(peak_kn > 50.0);
    assert!(ductility > 0.0 && ductility.is_finite());
    assert!(
        !rep.diagnostics
            .iter()
            .any(|d| d.code == "FEMR_PUSHOVER_FAILED"
                || d.code == "FEMR_PUSHOVER_DUCTILITY_EXCEEDED")
    );

    // Tight ductility ceiling triggers FEMR_PUSHOVER_DUCTILITY_EXCEEDED
    let mut nodes_fail = build_portal_frame_nodes()?;
    nodes_fail.push(spec_node(
        10,
        "EC8Spectrum",
        NodeKind::Parameter,
        vec![],
        &PigPhysicsSpec::StructuralResponseSpectrum {
            spectrum: DesignSpectrumSpec::Eurocode8 {
                ag_m_s2: 2.5,
                soil_s: 1.2,
                tb_s: 0.15,
                tc_s: 0.50,
                td_s: 2.00,
                behavior_q: 1.0,
                importance_gamma_i: 1.0,
            },
            direction: [1.0, 0.0, 0.0],
            combination: ModalCombinationRuleSpec::Srss,
            max_base_shear_kn: None,
            min_effective_mass_ratio: Some(0.50),
        },
    )?);
    nodes_fail.push(spec_node(
        11,
        "PushoverTight",
        NodeKind::Parameter,
        vec![],
        &PigPhysicsSpec::StructuralPushover {
            control_node_key: "RoofLeft".to_owned(),
            control_dof: 0,
            target_displacement_m: 0.12,
            initial_steps: 12,
            lateral_loads: vec![
                PushoverLateralLoadSpec {
                    node_key: "RoofLeft".to_owned(),
                    fx_n: 50_000.0,
                    fy_n: 0.0,
                    fz_n: 0.0,
                },
                PushoverLateralLoadSpec {
                    node_key: "RoofRight".to_owned(),
                    fx_n: 50_000.0,
                    fy_n: 0.0,
                    fz_n: 0.0,
                },
            ],
            hinges: vec![
                PushoverHingeSpec {
                    member_key: "ColLeft".to_owned(),
                    yield_moment_n_m: 150_000.0,
                    post_yield_hardening_alpha: 0.05,
                    ultimate_rotation_rad: 0.04,
                },
                PushoverHingeSpec {
                    member_key: "ColRight".to_owned(),
                    yield_moment_n_m: 150_000.0,
                    post_yield_hardening_alpha: 0.05,
                    ultimate_rotation_rad: 0.04,
                },
            ],
            max_ductility_demand: Some(0.01),
        },
    )?);
    let snap_fail = commit_nodes(nodes_fail)?;
    let rep_fail = verify_structural::<CpuRuntime>(&client, &snap_fail, &cfg)?;
    assert!(
        rep_fail
            .diagnostics
            .iter()
            .any(|d| d.code == "FEMR_PUSHOVER_DUCTILITY_EXCEEDED")
    );
    Ok(())
}

#[test]
fn shallow_footing_and_pile_group_pass_and_fail_through_verify_structural() -> TestResult {
    let device = CpuDevice::new();
    let client = CpuRuntime::default_client(&device);
    let cfg = StructuralEvalConfig::default();

    // Passing shallow footing + 4-pile group
    let footing_pass = spec_node(
        1,
        "PadFooting1",
        NodeKind::Parameter,
        vec![],
        &PigPhysicsSpec::StructuralShallowFoundation {
            width_bx_m: 2.5,
            length_ly_m: 2.5,
            thickness_h_m: 0.65,
            embedment_d_m: 1.5,
            column_cx_m: 0.45,
            column_cy_m: 0.45,
            effective_depth_d_m: 0.56,
            cohesion_kpa: 10.0,
            friction_angle_deg: 32.0,
            unit_weight_kn_m3: 19.0,
            base_friction_coeff: 0.45,
            bearing_safety_factor: 3.0,
            axial_n_kn: 800.0,
            shear_vx_kn: 40.0,
            shear_vy_kn: 20.0,
            moment_mx_knm: 30.0,
            moment_my_knm: 40.0,
            fck_mpa: 30.0,
            code_pack_id: Some("eurocode-generic".to_owned()),
        },
    )?;
    let piles_pass = spec_node(
        2,
        "PileCap1",
        NodeKind::Parameter,
        vec![],
        &PigPhysicsSpec::StructuralPileFoundation {
            piles: vec![[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]],
            axial_capacity_kn: 1200.0,
            tension_capacity_kn: 300.0,
            lateral_capacity_kn: 150.0,
            pile_axial_stiffness_kn_m: 100_000.0,
            group_efficiency: 0.90,
            axial_n_kn: 2400.0,
            shear_vx_kn: 120.0,
            shear_vy_kn: 60.0,
            moment_mx_knm: 150.0,
            moment_my_knm: 200.0,
        },
    )?;

    let snap_pass = commit_nodes(vec![footing_pass, piles_pass])?;
    let rep_pass = verify_structural::<CpuRuntime>(&client, &snap_pass, &cfg)?;
    assert!(rep_pass.active);
    let sum_pass = rep_pass
        .summary
        .ok_or("expected structural summary for foundation checks")?;
    assert_eq!(sum_pass.foundations_checked, 2);
    let util_pass = sum_pass
        .max_foundation_utilization
        .ok_or("expected max_foundation_utilization")?;
    assert!(util_pass > 0.0 && util_pass <= 1.0);
    assert!(
        !rep_pass
            .diagnostics
            .iter()
            .any(|d| d.code == "FEMR_FOUNDATION_FAILED")
    );

    // Overloaded footing + overloaded 4-pile group trigger FEMR_FOUNDATION_FAILED
    let footing_fail = spec_node(
        3,
        "PadFootingOverloaded",
        NodeKind::Parameter,
        vec![],
        &PigPhysicsSpec::StructuralShallowFoundation {
            width_bx_m: 1.5,
            length_ly_m: 1.5,
            thickness_h_m: 0.40,
            embedment_d_m: 0.8,
            column_cx_m: 0.35,
            column_cy_m: 0.35,
            effective_depth_d_m: 0.32,
            cohesion_kpa: 5.0,
            friction_angle_deg: 25.0,
            unit_weight_kn_m3: 18.0,
            base_friction_coeff: 0.35,
            bearing_safety_factor: 3.0,
            axial_n_kn: 2500.0,
            shear_vx_kn: 300.0,
            shear_vy_kn: 0.0,
            moment_mx_knm: 0.0,
            moment_my_knm: 400.0,
            fck_mpa: 25.0,
            code_pack_id: Some("aci-generic".to_owned()),
        },
    )?;
    let piles_fail = spec_node(
        4,
        "PileCapOverloaded",
        NodeKind::Parameter,
        vec![],
        &PigPhysicsSpec::StructuralPileFoundation {
            piles: vec![[-0.8, -0.8], [0.8, -0.8], [0.8, 0.8], [-0.8, 0.8]],
            axial_capacity_kn: 500.0,
            tension_capacity_kn: 100.0,
            lateral_capacity_kn: 80.0,
            pile_axial_stiffness_kn_m: 80_000.0,
            group_efficiency: 0.85,
            axial_n_kn: 3200.0,
            shear_vx_kn: 400.0,
            shear_vy_kn: 0.0,
            moment_mx_knm: 0.0,
            moment_my_knm: 600.0,
        },
    )?;

    let snap_fail = commit_nodes(vec![footing_fail, piles_fail])?;
    let rep_fail = verify_structural::<CpuRuntime>(&client, &snap_fail, &cfg)?;
    let sum_fail = rep_fail
        .summary
        .ok_or("expected structural summary for failing foundations")?;
    assert_eq!(sum_fail.foundations_checked, 2);
    assert!(sum_fail.max_foundation_utilization.unwrap_or(0.0) > 1.0);
    let failed_count = rep_fail
        .diagnostics
        .iter()
        .filter(|d| d.code == "FEMR_FOUNDATION_FAILED")
        .count();
    assert_eq!(failed_count, 2);
    Ok(())
}

fn build_bestest_like_zone() -> Result<ThermalZone, Box<dyn std::error::Error>> {
    let wall_asm = OpaqueAssembly::new(
        "InsulatedWall",
        vec![
            MaterialLayer::new("Siding", 0.012, 0.14, 530.0, 900.0)?,
            MaterialLayer::new("Fiberglass", 0.066, 0.04, 12.0, 840.0)?,
            MaterialLayer::new("Plasterboard", 0.012, 0.16, 950.0, 840.0)?,
        ],
        SurfaceFilm::ashrae_wall_summer(),
    )?;

    let glazing_asm = GlazingAssembly::from_shgc("DoubleClear", 3.0, 0.789, 0.70)?;

    let mut envelope = ZoneEnvelope::new();
    envelope.walls.push(OpaqueWall::vertical(
        "SouthWall",
        wall_asm.clone(),
        10.6,
        180.0,
        0.6,
    )?);
    envelope.walls.push(OpaqueWall::vertical(
        "NorthWall",
        wall_asm.clone(),
        21.6,
        0.0,
        0.6,
    )?);
    envelope.walls.push(OpaqueWall::vertical(
        "EastWall",
        wall_asm.clone(),
        16.2,
        90.0,
        0.6,
    )?);
    envelope.walls.push(OpaqueWall::vertical(
        "WestWall", wall_asm, 16.2, 270.0, 0.6,
    )?);
    envelope.glazing.push(GlazingElement::window(
        "SouthWindow",
        glazing_asm,
        11.0,
        180.0,
    )?);

    let internal = InternalLoad {
        occupants: 0.0,
        lighting_w: 0.0,
        equipment_w: 200.0,
        ..InternalLoad::default()
    };
    let zone = ThermalZone::new(
        "BestestZone",
        envelope,
        48.0,
        24.0,
        0.50,
        20.0,
        internal,
        0.018,
        0.0,
    )?;
    Ok(zone)
}

#[test]
fn iso52016_annual_energy_and_perez_daylight_through_verify_mep_thermal() -> TestResult {
    let zone = build_bestest_like_zone()?;

    let zone_node = spec_node(
        1,
        "ThermalZone1",
        NodeKind::Parameter,
        vec![],
        &PigPhysicsSpec::MepThermalZone {
            zone: Box::new(zone.clone()),
            climate_node: None,
            max_cooling_load_w: None,
            max_heating_load_w: None,
            check_ottv: false,
        },
    )?;
    let annual_node = spec_node(
        2,
        "AnnualEnergyCfg",
        NodeKind::Parameter,
        vec![],
        &PigPhysicsSpec::MepAnnualThermalConfig {
            heating_setpoint_c: 20.0,
            cooling_setpoint_c: 27.0,
            warmup_days: 7,
            ground_temp_c: 10.0,
            epw_content: None,
            tmy3_content: None,
            max_annual_heating_kwh: Some(25_000.0),
            max_annual_cooling_kwh: Some(25_000.0),
        },
    )?;
    let daylight_node = spec_node(
        3,
        "DaylightZone1",
        NodeKind::Parameter,
        vec![],
        &PigPhysicsSpec::MepDaylightZone {
            room_dims_m: [8.0, 6.0, 2.7],
            sensors: vec![
                [2.0, 1.5, 0.8],
                [4.0, 1.5, 0.8],
                [6.0, 1.5, 0.8],
                [2.0, 4.5, 0.8],
                [4.0, 4.5, 0.8],
                [6.0, 4.5, 0.8],
            ],
            occupied_start_hour: 8,
            occupied_end_hour: 18,
            min_sda_percent: Some(50.0),
            max_ase_percent: Some(100.0),
        },
    )?;

    let snap = commit_nodes(vec![zone_node, annual_node, daylight_node])?;
    let rep = verify_mep_thermal(&snap)?;
    assert!(rep.active);
    let sum = rep
        .summary
        .ok_or("expected MepThermalSummary with annual energy and daylight")?;
    let heat_kwh = sum
        .annual_heating_kwh
        .ok_or("expected annual_heating_kwh")?;
    let cool_kwh = sum
        .annual_cooling_kwh
        .ok_or("expected annual_cooling_kwh")?;
    let peak_heat_kw = sum
        .peak_annual_heating_kw
        .ok_or("expected peak_annual_heating_kw")?;
    let peak_cool_kw = sum
        .peak_annual_cooling_kw
        .ok_or("expected peak_annual_cooling_kw")?;
    let sda = sum
        .daylight_sda_percent
        .ok_or("expected daylight_sda_percent")?;
    let ase = sum
        .daylight_ase_percent
        .ok_or("expected daylight_ase_percent")?;

    assert!(heat_kwh > 500.0 && heat_kwh < 25_000.0);
    assert!(cool_kwh > 500.0 && cool_kwh < 25_000.0);
    assert!(peak_heat_kw > 0.5 && peak_cool_kw > 0.5);
    assert!((50.0..=100.0).contains(&sda));
    assert!((0.0..=100.0).contains(&ase));
    assert!(rep.diagnostics.is_empty());

    // Fail thresholds trigger MEPR_ANNUAL_HEATING_EXCEEDED, MEPR_ANNUAL_COOLING_EXCEEDED,
    // MEPR_DAYLIGHT_SDA_LOW, and MEPR_DAYLIGHT_ASE_HIGH
    let zone_node2 = spec_node(
        1,
        "ThermalZone1",
        NodeKind::Parameter,
        vec![],
        &PigPhysicsSpec::MepThermalZone {
            zone: Box::new(zone),
            climate_node: None,
            max_cooling_load_w: None,
            max_heating_load_w: None,
            check_ottv: false,
        },
    )?;
    let annual_fail = spec_node(
        2,
        "AnnualTight",
        NodeKind::Parameter,
        vec![],
        &PigPhysicsSpec::MepAnnualThermalConfig {
            heating_setpoint_c: 20.0,
            cooling_setpoint_c: 27.0,
            warmup_days: 3,
            ground_temp_c: 10.0,
            epw_content: None,
            tmy3_content: None,
            max_annual_heating_kwh: Some(10.0),
            max_annual_cooling_kwh: Some(10.0),
        },
    )?;
    let daylight_fail = spec_node(
        3,
        "DaylightTight",
        NodeKind::Parameter,
        vec![],
        &PigPhysicsSpec::MepDaylightZone {
            room_dims_m: [8.0, 6.0, 2.7],
            sensors: vec![[4.0, 1.0, 0.8]],
            occupied_start_hour: 8,
            occupied_end_hour: 18,
            min_sda_percent: Some(101.0),
            max_ase_percent: Some(-1.0),
        },
    )?;

    let snap_fail = commit_nodes(vec![zone_node2, annual_fail, daylight_fail])?;
    let rep_fail = verify_mep_thermal(&snap_fail)?;
    assert!(
        rep_fail
            .diagnostics
            .iter()
            .any(|d| d.code == "MEPR_ANNUAL_HEATING_EXCEEDED")
    );
    assert!(
        rep_fail
            .diagnostics
            .iter()
            .any(|d| d.code == "MEPR_ANNUAL_COOLING_EXCEEDED")
    );
    assert!(
        rep_fail
            .diagnostics
            .iter()
            .any(|d| d.code == "MEPR_DAYLIGHT_SDA_LOW")
    );
    assert!(
        rep_fail
            .diagnostics
            .iter()
            .any(|d| d.code == "MEPR_DAYLIGHT_ASE_HIGH")
    );
    Ok(())
}

#[test]
fn iso3382_room_acoustics_pass_fail_and_tier2_orchestrator() -> TestResult {
    // 10m x 8m x 3m classroom (V = 240 m^3) with acoustic ceiling and carpet floor
    let treated_surfaces = vec![
        AcousticSurfaceSpec {
            name: "AcousticCeiling".to_owned(),
            area_m2: 80.0,
            absorption_alpha: [0.55, 0.70, 0.85, 0.90, 0.90, 0.85],
            axis: SurfaceAxis::Z,
        },
        AcousticSurfaceSpec {
            name: "CarpetFloor".to_owned(),
            area_m2: 80.0,
            absorption_alpha: [0.10, 0.15, 0.25, 0.35, 0.45, 0.50],
            axis: SurfaceAxis::Z,
        },
        AcousticSurfaceSpec {
            name: "EastWestWalls".to_owned(),
            area_m2: 48.0,
            absorption_alpha: [0.15, 0.20, 0.25, 0.30, 0.30, 0.25],
            axis: SurfaceAxis::X,
        },
        AcousticSurfaceSpec {
            name: "NorthSouthWalls".to_owned(),
            area_m2: 60.0,
            absorption_alpha: [0.15, 0.20, 0.25, 0.30, 0.30, 0.25],
            axis: SurfaceAxis::Y,
        },
    ];

    let room_pass = spec_node(
        1,
        "ClassroomTreated",
        NodeKind::Parameter,
        vec![],
        &PigPhysicsSpec::MepAcousticRoom {
            volume_m3: 240.0,
            surfaces: treated_surfaces,
            air_absorption_m: [0.0, 0.0, 0.0, 0.001, 0.002, 0.006],
            background_noise_db: [35.0, 33.0, 30.0, 28.0, 26.0, 25.0],
            source_power_db: [68.0, 72.0, 75.0, 72.0, 68.0, 62.0],
            listener_distance_m: 4.0,
            max_rt60_s: Some(0.60),
            min_sti: Some(0.60),
        },
    )?;

    let snap_pass = commit_nodes(vec![room_pass])?;
    let rep_pass = verify_mep_acoustics(&snap_pass)?;
    assert!(rep_pass.active);
    let sum_pass = rep_pass
        .summary
        .ok_or("expected MepAcousticsSummary for treated classroom")?;
    assert_eq!(sum_pass.rooms_checked, 1);
    assert!(sum_pass.max_mid_freq_rt60_s > 0.1 && sum_pass.max_mid_freq_rt60_s <= 0.60);
    assert!(sum_pass.min_sti >= 0.60 && sum_pass.min_sti <= 1.0);
    assert!(sum_pass.max_sabine_rt60_500hz_s > 0.1);
    assert!(sum_pass.max_fitzroy_rt60_500hz_s > 0.1);
    assert!(rep_pass.diagnostics.is_empty());

    // Also verify end-to-end through verify_snapshot_tier2_cpu and register_and_run_tier2_cpu
    let tier2 = verify_snapshot_tier2_cpu(&snap_pass, &Tier2Config::default())?;
    assert!(tier2.is_passed());
    assert!(tier2.mep_acoustics.active);
    assert_eq!(tier2.mep_acoustics.check, CheckKind::MepAcoustics);
    assert!(tier2.mep_acoustics_summary.is_some());

    let mut pipeline = VerificationPipeline::new();
    let _ = register_and_run_tier2_cpu(
        &snap_pass,
        snap_pass.revision,
        &mut pipeline,
        &Tier2Config::default(),
    )?;
    assert_eq!(
        pipeline.get(CheckKind::MepAcoustics).map(|r| r.state),
        Some(VerificationState::FreshPass)
    );

    // Untreated concrete reverberant hall triggers MEPR_ACOUSTICS_RT60_EXCEEDED and MEPR_ACOUSTICS_STI_LOW
    let reverberant_surfaces = vec![
        AcousticSurfaceSpec {
            name: "ConcreteCeiling".to_owned(),
            area_m2: 80.0,
            absorption_alpha: [0.02, 0.02, 0.03, 0.03, 0.04, 0.04],
            axis: SurfaceAxis::Z,
        },
        AcousticSurfaceSpec {
            name: "ConcreteFloor".to_owned(),
            area_m2: 80.0,
            absorption_alpha: [0.02, 0.02, 0.03, 0.03, 0.04, 0.04],
            axis: SurfaceAxis::Z,
        },
        AcousticSurfaceSpec {
            name: "ConcreteWallsX".to_owned(),
            area_m2: 48.0,
            absorption_alpha: [0.02, 0.02, 0.03, 0.03, 0.04, 0.04],
            axis: SurfaceAxis::X,
        },
        AcousticSurfaceSpec {
            name: "ConcreteWallsY".to_owned(),
            area_m2: 60.0,
            absorption_alpha: [0.02, 0.02, 0.03, 0.03, 0.04, 0.04],
            axis: SurfaceAxis::Y,
        },
    ];

    let room_fail = spec_node(
        2,
        "ConcreteHall",
        NodeKind::Parameter,
        vec![],
        &PigPhysicsSpec::MepAcousticRoom {
            volume_m3: 240.0,
            surfaces: reverberant_surfaces,
            air_absorption_m: [0.0; 6],
            background_noise_db: [55.0, 55.0, 55.0, 55.0, 55.0, 55.0],
            source_power_db: [65.0, 68.0, 70.0, 68.0, 65.0, 60.0],
            listener_distance_m: 6.0,
            max_rt60_s: Some(0.80),
            min_sti: Some(0.60),
        },
    )?;

    let snap_fail = commit_nodes(vec![room_fail])?;
    let tier2_fail = verify_snapshot_tier2_cpu(&snap_fail, &Tier2Config::default())?;
    assert!(!tier2_fail.is_passed());
    assert!(
        tier2_fail
            .mep_acoustics
            .diagnostics
            .iter()
            .any(|d| d.code == "MEPR_ACOUSTICS_RT60_EXCEEDED")
    );
    assert!(
        tier2_fail
            .mep_acoustics
            .diagnostics
            .iter()
            .any(|d| d.code == "MEPR_ACOUSTICS_STI_LOW")
    );
    Ok(())
}
