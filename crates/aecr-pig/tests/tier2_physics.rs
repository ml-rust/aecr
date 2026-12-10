#![forbid(unsafe_code)]
//! Integration tests verifying Tier 2 real physics (`femr`, `electr`, `mepr`) wired into `aecr-pig`.

use aecr_pig::physics::schema::{
    ElectricalGeneratorSpec, ElectricalVoltageFactor, FrictionFormulaDto, MepPipeLinkKindDto,
    MepPipeNodeKindDto, PigBeamDistributedLoad, PigNodalLoad, StructuralMaterialSpec,
    StructuralMemberDesign, StructuralSectionSpec,
};
use aecr_pig::physics::{
    MepDuctEvalConfig, PigPhysicsSpec, StructuralEvalConfig, verify_mep_duct_tree,
    verify_structural,
};
use aecr_pig::{
    ActorId, CheckKind, Command, CommandBus, ContentHash, DatumAnchor, DiagnosticSeverity,
    ElementGuid, NodeId, NodeKind, NodePayload, PigError, PigNode, Tier2Config,
    VerificationPipeline, VerificationState, register_and_run_tier2_cpu, verify_snapshot_tier2,
    verify_snapshot_tier2_cpu,
};
use electr::core::BusKind;
use electr::protect::InstallationMethod;
use femr::core::DofMask;
use mepr::core::{ClimateDesignPack, FluidSpec, PipeRoughness};
use mepr::thermal::{
    GlazingAssembly, GlazingElement, InternalLoad, MaterialLayer, OpaqueAssembly, OpaqueWall,
    OttvConfig, RtsConfig, SurfaceFilm, ThermalZone, ZoneEnvelope,
};
use numr::dtype::DType;
use numr::runtime::Runtime;
use numr::runtime::cpu::{CpuDevice, CpuRuntime};

fn make_node(
    id: u64,
    name: &str,
    kind: NodeKind,
    inputs: Vec<NodeId>,
    anchors: Vec<DatumAnchor>,
    payload: NodePayload,
) -> PigNode {
    PigNode {
        id: NodeId(id),
        guid: ElementGuid::from_seed(format!("tier2-{id}-{name}").as_bytes()),
        name: name.to_owned(),
        kind,
        inputs,
        anchors,
        payload,
        content_hash: ContentHash::ZERO,
    }
}

fn spec_node(
    id: u64,
    name: &str,
    kind: NodeKind,
    inputs: Vec<NodeId>,
    anchors: Vec<DatumAnchor>,
    spec: &PigPhysicsSpec,
) -> Result<PigNode, PigError> {
    Ok(make_node(
        id,
        name,
        kind,
        inputs,
        anchors,
        spec.to_payload()?,
    ))
}

fn build_portal_frame_commands(beam_load_n_per_m: f64) -> Result<Vec<Command>, PigError> {
    let grid_a = make_node(
        1,
        "Grid A",
        NodeKind::Datum,
        vec![],
        vec![],
        NodePayload::GridAxis {
            start: [0.0, -2.0],
            end: [0.0, 2.0],
            label: "A".to_owned(),
        },
    );
    let grid_b = make_node(
        2,
        "Grid B",
        NodeKind::Datum,
        vec![],
        vec![],
        NodePayload::GridAxis {
            start: [6.0, -2.0],
            end: [6.0, 2.0],
            label: "B".to_owned(),
        },
    );
    let grid_1 = make_node(
        3,
        "Grid 1",
        NodeKind::Datum,
        vec![],
        vec![],
        NodePayload::GridAxis {
            start: [-2.0, 0.0],
            end: [8.0, 0.0],
            label: "1".to_owned(),
        },
    );
    let lvl_ground = make_node(
        4,
        "Ground",
        NodeKind::Datum,
        vec![],
        vec![],
        NodePayload::Level {
            elevation_m: 0.0,
            name: "Ground".to_owned(),
        },
    );
    let lvl_roof = make_node(
        5,
        "Roof",
        NodeKind::Datum,
        vec![],
        vec![],
        NodePayload::Level {
            elevation_m: 4.0,
            name: "Roof".to_owned(),
        },
    );

    let n10 = spec_node(
        10,
        "Base A1",
        NodeKind::Datum,
        vec![NodeId(1), NodeId(3), NodeId(4)],
        vec![DatumAnchor::GridIntersection {
            grid_u: NodeId(1),
            grid_v: NodeId(3),
            level: NodeId(4),
        }],
        &PigPhysicsSpec::StructuralNode {
            coords_m: None,
            restraint: DofMask::fixed(),
            lumped_mass_kg: [0.0; 6],
        },
    )?;
    let n11 = spec_node(
        11,
        "Base B1",
        NodeKind::Datum,
        vec![NodeId(2), NodeId(3), NodeId(4)],
        vec![DatumAnchor::GridIntersection {
            grid_u: NodeId(2),
            grid_v: NodeId(3),
            level: NodeId(4),
        }],
        &PigPhysicsSpec::StructuralNode {
            coords_m: None,
            restraint: DofMask::fixed(),
            lumped_mass_kg: [0.0; 6],
        },
    )?;
    let n12 = spec_node(
        12,
        "Eave A1",
        NodeKind::Datum,
        vec![NodeId(1), NodeId(3), NodeId(5)],
        vec![DatumAnchor::GridIntersection {
            grid_u: NodeId(1),
            grid_v: NodeId(3),
            level: NodeId(5),
        }],
        &PigPhysicsSpec::StructuralNode {
            coords_m: None,
            restraint: DofMask::free(),
            lumped_mass_kg: [0.0; 6],
        },
    )?;
    let n13 = spec_node(
        13,
        "Eave B1",
        NodeKind::Datum,
        vec![NodeId(2), NodeId(3), NodeId(5)],
        vec![DatumAnchor::GridIntersection {
            grid_u: NodeId(2),
            grid_v: NodeId(3),
            level: NodeId(5),
        }],
        &PigPhysicsSpec::StructuralNode {
            coords_m: None,
            restraint: DofMask::free(),
            lumped_mass_kg: [0.0; 6],
        },
    )?;

    let col_sec = StructuralSectionSpec::ISection {
        depth_m: 0.340,
        flange_width_m: 0.300,
        flange_thick_m: 0.0215,
        web_thick_m: 0.012,
    };
    let beam_sec = StructuralSectionSpec::ISection {
        depth_m: 0.300,
        flange_width_m: 0.150,
        flange_thick_m: 0.0107,
        web_thick_m: 0.0071,
    };
    let steel_design = StructuralMemberDesign::Steel {
        fy_pa: 355.0e6,
        effective_length_factor_y: 1.0,
        effective_length_factor_z: 1.0,
    };

    let col_left = spec_node(
        20,
        "Column Left",
        NodeKind::SolidFeature,
        vec![NodeId(10), NodeId(12)],
        vec![],
        &PigPhysicsSpec::StructuralColumn {
            start_node: NodeId(10),
            end_node: NodeId(12),
            material: StructuralMaterialSpec::SteelS355,
            section: col_sec.clone(),
            member_design: Some(steel_design),
            ref_vector: None,
            timoshenko: false,
            story_drift_limit_ratio: None,
        },
    )?;
    let col_right = spec_node(
        21,
        "Column Right",
        NodeKind::SolidFeature,
        vec![NodeId(11), NodeId(13)],
        vec![],
        &PigPhysicsSpec::StructuralColumn {
            start_node: NodeId(11),
            end_node: NodeId(13),
            material: StructuralMaterialSpec::SteelS355,
            section: col_sec,
            member_design: Some(steel_design),
            ref_vector: None,
            timoshenko: false,
            story_drift_limit_ratio: None,
        },
    )?;
    let beam = spec_node(
        22,
        "Roof Girder",
        NodeKind::SolidFeature,
        vec![NodeId(12), NodeId(13)],
        vec![],
        &PigPhysicsSpec::StructuralBeam {
            start_node: NodeId(12),
            end_node: NodeId(13),
            material: StructuralMaterialSpec::SteelS355,
            section: beam_sec,
            member_design: Some(steel_design),
            ref_vector: None,
            timoshenko: false,
        },
    )?;
    let code_pack = spec_node(
        29,
        "EC3 Pack",
        NodeKind::Parameter,
        vec![],
        vec![],
        &PigPhysicsSpec::StructuralCodePack {
            pack_id: Some("eurocode-generic".to_owned()),
            custom_pack: None,
            max_drift_ratio: Some(1.0 / 300.0),
        },
    )?;
    let load_case = spec_node(
        30,
        "ULS Gravity + Wind",
        NodeKind::Parameter,
        vec![NodeId(12), NodeId(22)],
        vec![],
        &PigPhysicsSpec::StructuralLoadCase {
            name: "ULS".to_owned(),
            nodal_loads: vec![PigNodalLoad {
                node: NodeId(12),
                forces_nm: [5_000.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            }],
            beam_loads: vec![PigBeamDistributedLoad {
                member: NodeId(22),
                local_force_n_per_m: [0.0, 0.0, beam_load_n_per_m],
            }],
            gravity_m_s2: None,
            load_factor: 1.0,
            pdelta: true,
        },
    )?;

    Ok(vec![
        Command::UpsertNode { node: grid_a },
        Command::UpsertNode { node: grid_b },
        Command::UpsertNode { node: grid_1 },
        Command::UpsertNode { node: lvl_ground },
        Command::UpsertNode { node: lvl_roof },
        Command::UpsertNode { node: n10 },
        Command::UpsertNode { node: n11 },
        Command::UpsertNode { node: n12 },
        Command::UpsertNode { node: n13 },
        Command::UpsertNode { node: col_left },
        Command::UpsertNode { node: col_right },
        Command::UpsertNode { node: beam },
        Command::UpsertNode { node: code_pack },
        Command::UpsertNode { node: load_case },
    ])
}

fn feeder_circuit_spec(cable_code: &str) -> PigPhysicsSpec {
    PigPhysicsSpec::ElectricalCircuit {
        from_panel: NodeId(103),
        to_panel: NodeId(105),
        length_m: 40.0,
        cable_spec: None,
        cable_code: Some(cable_code.to_owned()),
        n_parallel: 1,
        is_three_phase: true,
        cos_phi: 0.85,
        k_temp: 1.0,
        k_group: 1.0,
        max_v_drop_pct: 4.0,
        installation: InstallationMethod::ClippedDirect,
        t_clear_s: Some(0.1),
        design_current_a: None,
        r_pu: None,
        x_pu: None,
        b_charging_pu: 0.0,
        r0_pu: None,
        x0_pu: None,
        rating_mva: None,
        in_service: true,
    }
}

fn build_electrical_commands(
    cable_code: &str,
    lv_breaking_ka: f64,
) -> Result<Vec<Command>, PigError> {
    let cfg = spec_node(
        100,
        "Power Config",
        NodeKind::Parameter,
        vec![],
        vec![],
        &PigPhysicsSpec::ElectricalNetworkConfig {
            name: "Building Distribution".to_owned(),
            base_mva: 1.0,
            freq_hz: 50.0,
            max_iterations: 50,
            tolerance_pu: None,
            enforce_q_limits: true,
            voltage_factor: ElectricalVoltageFactor::Max,
        },
    )?;
    let mv_infeed = spec_node(
        101,
        "MV Utility Infeed",
        NodeKind::Assembly,
        vec![],
        vec![],
        &PigPhysicsSpec::ElectricalPanel {
            kind: BusKind::Slack,
            base_kv: 11.0,
            v_mag_pu: 1.0,
            v_ang_rad: 0.0,
            v_min_pu: 0.95,
            v_max_pu: 1.05,
            shunt_g_pu: 0.0,
            shunt_b_pu: 0.0,
            load_mw: 0.0,
            load_mvar: 0.0,
            diversity_factor: 1.0,
            breaking_capacity_ka: Some(31.5),
            generator: Some(ElectricalGeneratorSpec {
                p_mw: 0.0,
                q_mvar: 0.0,
                q_min_mvar: -10.0,
                q_max_mvar: 10.0,
                v_set_pu: 1.0,
                xd_subtransient_pu: 0.004,
                x2_pu: 0.004,
                x0_pu: 0.004,
                s_rated_mva: 1.0,
            }),
        },
    )?;
    let lv_main = spec_node(
        103,
        "Main LV Switchboard",
        NodeKind::Assembly,
        vec![],
        vec![],
        &PigPhysicsSpec::ElectricalPanel {
            kind: BusKind::Pq,
            base_kv: 0.4,
            v_mag_pu: 1.0,
            v_ang_rad: 0.0,
            v_min_pu: 0.94,
            v_max_pu: 1.06,
            shunt_g_pu: 0.0,
            shunt_b_pu: 0.0,
            load_mw: 0.0,
            load_mvar: 0.0,
            diversity_factor: 1.0,
            breaking_capacity_ka: Some(lv_breaking_ka),
            generator: None,
        },
    )?;
    let lv_sub = spec_node(
        105,
        "Floor Sub-Panel",
        NodeKind::Assembly,
        vec![],
        vec![],
        &PigPhysicsSpec::ElectricalPanel {
            kind: BusKind::Pq,
            base_kv: 0.4,
            v_mag_pu: 1.0,
            v_ang_rad: 0.0,
            v_min_pu: 0.90,
            v_max_pu: 1.06,
            shunt_g_pu: 0.0,
            shunt_b_pu: 0.0,
            load_mw: 0.05,
            load_mvar: 0.03,
            diversity_factor: 1.0,
            breaking_capacity_ka: Some(25.0),
            generator: None,
        },
    )?;
    let xfmr = spec_node(
        102,
        "TX1 1000kVA",
        NodeKind::Assembly,
        vec![NodeId(101), NodeId(103)],
        vec![],
        &PigPhysicsSpec::ElectricalTransformer {
            from_panel: NodeId(101),
            to_panel: NodeId(103),
            r_pu: 0.01,
            x_pu: 0.05,
            r0_pu: Some(0.01),
            x0_pu: Some(0.05),
            tap_ratio: 1.0,
            phase_shift_rad: 0.0,
            rating_mva: 1.0,
            vector_group: "Dyn11".to_owned(),
            in_service: true,
        },
    )?;
    let feeder = spec_node(
        104,
        "Feeder F1",
        NodeKind::Assembly,
        vec![NodeId(103), NodeId(105)],
        vec![],
        &feeder_circuit_spec(cable_code),
    )?;

    Ok(vec![
        Command::UpsertNode { node: cfg },
        Command::UpsertNode { node: mv_infeed },
        Command::UpsertNode { node: lv_main },
        Command::UpsertNode { node: lv_sub },
        Command::UpsertNode { node: xfmr },
        Command::UpsertNode { node: feeder },
    ])
}

fn build_mep_commands(
    max_cooling_load_w: f64,
    pipe_reservoir_head_m: f64,
    sprinkler_supply_head_m: f64,
) -> Result<Vec<Command>, PigError> {
    let pack = ClimateDesignPack::tropical_humid_sample();
    let rts_config = RtsConfig::from_climate_pack(&pack, 101.7, 172, 8.0)?;
    let ottv_config = Some(OttvConfig::tropical_reference()?);

    let wall_asm = OpaqueAssembly::new(
        "Insulated Concrete Wall",
        vec![
            MaterialLayer::new("Mineral Wool", 0.05, 0.038, 40.0, 840.0)?,
            MaterialLayer::new("Concrete", 0.15, 1.4, 2200.0, 880.0)?,
        ],
        SurfaceFilm::ashrae_wall_summer(),
    )?;
    let glass_asm = GlazingAssembly::from_shgc("Double Low-E", 2.0, 0.30, 0.60)?;
    let mut envelope = ZoneEnvelope::new();
    envelope.walls.push(OpaqueWall::vertical(
        "South Wall",
        wall_asm,
        40.0,
        180.0,
        0.5,
    )?);
    envelope.glazing.push(GlazingElement::window(
        "South Window",
        glass_asm,
        10.0,
        180.0,
    )?);

    let internal = InternalLoad {
        occupants: 4.0,
        lighting_w: 800.0,
        equipment_w: 1_000.0,
        ..InternalLoad::default()
    };
    let zone = ThermalZone::new(
        "Office Zone 1",
        envelope,
        100.0,
        24.0,
        0.55,
        20.0,
        internal,
        0.05,
        0.01,
    )?;

    let climate_node = spec_node(
        200,
        "Tropical Climate",
        NodeKind::Parameter,
        vec![],
        vec![],
        &PigPhysicsSpec::MepClimate {
            rts_config: Box::new(rts_config),
            ottv_config: ottv_config.map(Box::new),
        },
    )?;
    let zone_node = spec_node(
        201,
        "Office Zone 1",
        NodeKind::Space,
        vec![NodeId(200)],
        vec![],
        &PigPhysicsSpec::MepThermalZone {
            zone: Box::new(zone),
            climate_node: Some(NodeId(200)),
            max_cooling_load_w: Some(max_cooling_load_w),
            max_heating_load_w: Some(20_000.0),
            check_ottv: true,
        },
    )?;

    let lvl_piping = make_node(
        209,
        "Piping Level 10m",
        NodeKind::Datum,
        vec![],
        vec![],
        NodePayload::Level {
            elevation_m: 10.0,
            name: "Level 03".to_owned(),
        },
    );
    let fluid_cfg = spec_node(
        210,
        "Water Fluid Config",
        NodeKind::Parameter,
        vec![],
        vec![],
        &PigPhysicsSpec::MepFluidConfig {
            fluid: Some(FluidSpec::water_20c()),
            max_iterations: 100,
            min_pressure_pa: Some(150_000.0),
            max_velocity_m_s: Some(3.0),
        },
    )?;
    let res_node = spec_node(
        211,
        "Booster Supply",
        NodeKind::Assembly,
        vec![],
        vec![],
        &PigPhysicsSpec::MepPipeNode {
            system: None,
            kind: MepPipeNodeKindDto::Reservoir {
                total_head_m: pipe_reservoir_head_m,
            },
            min_pressure_pa: None,
        },
    )?;
    let junc_node = spec_node(
        212,
        "Riser Tap",
        NodeKind::Assembly,
        vec![NodeId(209)],
        vec![DatumAnchor::LevelDatum {
            level_id: NodeId(209),
            elevation_offset_m: 0.0,
        }],
        &PigPhysicsSpec::MepPipeNode {
            system: None,
            kind: MepPipeNodeKindDto::Junction {
                elevation_m: None,
                base_demand_m3_s: 0.005,
            },
            min_pressure_pa: None,
        },
    )?;
    let pipe_link = spec_node(
        213,
        "Domestic Supply Main",
        NodeKind::Assembly,
        vec![NodeId(211), NodeId(212)],
        vec![],
        &PigPhysicsSpec::MepPipeLink {
            system: None,
            from_node: NodeId(211),
            to_node: NodeId(212),
            kind: MepPipeLinkKindDto::Pipe {
                length_m: 100.0,
                diameter_m: 0.100,
                minor_loss_k: 1.5,
                formula: FrictionFormulaDto::RoughnessHazenWilliams {
                    roughness: PipeRoughness::DuctileIron,
                },
            },
            max_velocity_m_s: None,
        },
    )?;

    let fire_sys = spec_node(
        220,
        "Sprinkler System",
        NodeKind::Assembly,
        vec![NodeId(221)],
        vec![],
        &PigPhysicsSpec::MepSprinklerSystem {
            supply_node: NodeId(221),
            supply_head_m: Some(sprinkler_supply_head_m),
            hazard_class_id: Some("light_hazard".to_owned()),
            custom_hazard: None,
            hose_allowance_node: None,
            pipe_nodes: vec![NodeId(221), NodeId(222)],
            pipe_links: vec![NodeId(223)],
            heads: vec![NodeId(224)],
            fluid: None,
        },
    )?;
    let fire_supply = spec_node(
        221,
        "Fire Pump Header",
        NodeKind::Assembly,
        vec![],
        vec![],
        &PigPhysicsSpec::MepPipeNode {
            system: Some(NodeId(220)),
            kind: MepPipeNodeKindDto::Reservoir { total_head_m: 30.0 },
            min_pressure_pa: None,
        },
    )?;
    let fire_junc = spec_node(
        222,
        "Remote Head Junction",
        NodeKind::Assembly,
        vec![],
        vec![],
        &PigPhysicsSpec::MepPipeNode {
            system: Some(NodeId(220)),
            kind: MepPipeNodeKindDto::Junction {
                elevation_m: Some(5.0),
                base_demand_m3_s: 0.0,
            },
            min_pressure_pa: None,
        },
    )?;
    let fire_pipe = spec_node(
        223,
        "Branch Line",
        NodeKind::Assembly,
        vec![NodeId(221), NodeId(222)],
        vec![],
        &PigPhysicsSpec::MepPipeLink {
            system: Some(NodeId(220)),
            from_node: NodeId(221),
            to_node: NodeId(222),
            kind: MepPipeLinkKindDto::Pipe {
                length_m: 20.0,
                diameter_m: 0.065,
                minor_loss_k: 1.0,
                formula: FrictionFormulaDto::HazenWilliams { c_factor: 120.0 },
            },
            max_velocity_m_s: None,
        },
    )?;
    let fire_head = spec_node(
        224,
        "Sprinkler Head 1",
        NodeKind::Assembly,
        vec![NodeId(222)],
        vec![],
        &PigPhysicsSpec::MepSprinklerHead {
            system: Some(NodeId(220)),
            pipe_node: NodeId(222),
            k_factor_metric: 80.0,
            coverage_area_m2: 12.0,
            min_pressure_bar: 0.5,
        },
    )?;

    Ok(vec![
        Command::UpsertNode { node: climate_node },
        Command::UpsertNode { node: zone_node },
        Command::UpsertNode { node: lvl_piping },
        Command::UpsertNode { node: fluid_cfg },
        Command::UpsertNode { node: res_node },
        Command::UpsertNode { node: junc_node },
        Command::UpsertNode { node: pipe_link },
        Command::UpsertNode { node: fire_supply },
        Command::UpsertNode { node: fire_junc },
        Command::UpsertNode { node: fire_pipe },
        Command::UpsertNode { node: fire_head },
        Command::UpsertNode { node: fire_sys },
    ])
}

#[test]
fn structural_portal_frame_pass_to_overstressed_via_command_bus() -> Result<(), PigError> {
    let mut bus = CommandBus::new();
    let actor = ActorId::new("struct-eng");
    let rec1 = bus.apply_batch(
        actor.clone(),
        1_000,
        build_portal_frame_commands(-20_000.0)?,
    )?;

    let mut pipeline = VerificationPipeline::new();
    let rep1 = register_and_run_tier2_cpu(
        &bus.snapshot(),
        rec1.revision,
        &mut pipeline,
        &Tier2Config::default(),
    )?;
    assert!(
        rep1.is_passed(),
        "unexpected failure: {:?}",
        rep1.all_diagnostics()
    );
    assert_eq!(
        pipeline.get(CheckKind::GlobalFea).map(|r| r.state),
        Some(VerificationState::FreshPass)
    );

    // Increase roof girder UDL via CommandBus -> Stale invalidation -> FreshFail on exact beam NodeId(22).
    let overload_payload = PigPhysicsSpec::StructuralLoadCase {
        name: "ULS".to_owned(),
        nodal_loads: vec![PigNodalLoad {
            node: NodeId(12),
            forces_nm: [5_000.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        }],
        beam_loads: vec![PigBeamDistributedLoad {
            member: NodeId(22),
            local_force_n_per_m: [0.0, 0.0, -100_000.0],
        }],
        gravity_m_s2: None,
        load_factor: 1.0,
        pdelta: true,
    }
    .to_payload()?;

    let rec2 = bus.apply(
        actor,
        2_000,
        Command::SetPayload {
            id: NodeId(30),
            payload: overload_payload,
        },
    )?;
    pipeline.mark_stale_for_nodes(&rec2.affected_nodes);
    assert_eq!(
        pipeline.get(CheckKind::GlobalFea).map(|r| r.state),
        Some(VerificationState::Stale)
    );

    let rep2 = register_and_run_tier2_cpu(
        &bus.snapshot(),
        rec2.revision,
        &mut pipeline,
        &Tier2Config::default(),
    )?;
    assert!(!rep2.is_passed());
    assert_eq!(
        pipeline.get(CheckKind::GlobalFea).map(|r| r.state),
        Some(VerificationState::FreshFail)
    );
    assert!(rep2.structural.diagnostics.iter().any(|d| {
        d.node == Some(NodeId(22))
            && d.code == "FEMR_MEMBER_OVERSTRESSED"
            && d.severity == DiagnosticSeverity::Error
    }));
    Ok(())
}

#[test]
fn electrical_transformer_and_feeder_pass_to_cable_and_breaking_fail() -> Result<(), PigError> {
    let mut bus = CommandBus::new();
    let actor = ActorId::new("elec-eng");
    let rec1 = bus.apply_batch(
        actor.clone(),
        1_000,
        build_electrical_commands("CU-XLPE-70", 30.0)?,
    )?;

    let mut pipeline = VerificationPipeline::new();
    let rep1 = register_and_run_tier2_cpu(
        &bus.snapshot(),
        rec1.revision,
        &mut pipeline,
        &Tier2Config::default(),
    )?;
    assert!(
        rep1.is_passed(),
        "unexpected failure: {:?}",
        rep1.all_diagnostics()
    );
    assert_eq!(
        pipeline.get(CheckKind::ElectricalPower).map(|r| r.state),
        Some(VerificationState::FreshPass)
    );

    // Undersize feeder cable (NodeId 104) and lower LV switchboard breaking rating (NodeId 103).
    let rec2 = bus.apply_batch(
        actor,
        2_000,
        vec![
            Command::SetPayload {
                id: NodeId(104),
                payload: feeder_circuit_spec("CU-XLPE-4").to_payload()?,
            },
            Command::SetPayload {
                id: NodeId(103),
                payload: PigPhysicsSpec::ElectricalPanel {
                    kind: BusKind::Pq,
                    base_kv: 0.4,
                    v_mag_pu: 1.0,
                    v_ang_rad: 0.0,
                    v_min_pu: 0.94,
                    v_max_pu: 1.06,
                    shunt_g_pu: 0.0,
                    shunt_b_pu: 0.0,
                    load_mw: 0.0,
                    load_mvar: 0.0,
                    diversity_factor: 1.0,
                    breaking_capacity_ka: Some(25.0),
                    generator: None,
                }
                .to_payload()?,
            },
        ],
    )?;
    pipeline.mark_stale_for_nodes(&rec2.affected_nodes);

    let rep2 = register_and_run_tier2_cpu(
        &bus.snapshot(),
        rec2.revision,
        &mut pipeline,
        &Tier2Config::default(),
    )?;
    assert!(!rep2.is_passed());
    assert_eq!(
        pipeline.get(CheckKind::ElectricalPower).map(|r| r.state),
        Some(VerificationState::FreshFail)
    );
    assert!(rep2.electrical.diagnostics.iter().any(|d| {
        d.node == Some(NodeId(104))
            && d.code == "ELECTR_CABLE_FAIL"
            && d.severity == DiagnosticSeverity::Error
    }));
    assert!(rep2.electrical.diagnostics.iter().any(|d| {
        d.node == Some(NodeId(103))
            && d.code == "ELECTR_FAULT_EXCEEDS_BREAKING"
            && d.severity == DiagnosticSeverity::Error
    }));
    Ok(())
}

#[test]
fn mep_thermal_hydraulics_and_fire_pass_to_failure_diagnostics() -> Result<(), PigError> {
    let mut bus = CommandBus::new();
    let actor = ActorId::new("mep-eng");
    let rec1 = bus.apply_batch(
        actor.clone(),
        1_000,
        build_mep_commands(20_000.0, 40.0, 30.0)?,
    )?;

    let mut pipeline = VerificationPipeline::new();
    let rep1 = register_and_run_tier2_cpu(
        &bus.snapshot(),
        rec1.revision,
        &mut pipeline,
        &Tier2Config::default(),
    )?;
    assert!(
        rep1.is_passed(),
        "unexpected failure: {:?}",
        rep1.all_diagnostics()
    );
    for check in [
        CheckKind::MepThermal,
        CheckKind::MepHydraulics,
        CheckKind::FireSprinkler,
    ] {
        assert_eq!(
            pipeline.get(check).map(|r| r.state),
            Some(VerificationState::FreshPass)
        );
    }

    // Mutate all three subsystems into failure states via CommandBus.
    let rec2 = bus.apply_batch(actor, 2_000, build_mep_commands(500.0, 15.0, 7.0)?)?;
    pipeline.mark_stale_for_nodes(&rec2.affected_nodes);
    let rep2 = register_and_run_tier2_cpu(
        &bus.snapshot(),
        rec2.revision,
        &mut pipeline,
        &Tier2Config::default(),
    )?;
    assert!(!rep2.is_passed());
    assert!(
        rep2.mep_thermal
            .diagnostics
            .iter()
            .any(|d| { d.node == Some(NodeId(201)) && d.code == "MEPR_COOLING_EXCEEDED" })
    );
    assert!(
        rep2.mep_hydraulics
            .diagnostics
            .iter()
            .any(|d| { d.node == Some(NodeId(212)) && d.code == "MEPR_LOW_PRESSURE" })
    );
    assert!(
        rep2.fire_sprinkler
            .diagnostics
            .iter()
            .any(|d| { d.node == Some(NodeId(224)) && d.code == "MEPR_SPRINKLER_PRESSURE_FAIL" })
    );
    Ok(())
}

#[test]
fn watched_node_isolation_stale_revision_rejection_and_cde_gate() -> Result<(), PigError> {
    let mut bus = CommandBus::new();
    let actor = ActorId::new("bim-coord");

    let mut all_cmds = build_portal_frame_commands(-20_000.0)?;
    all_cmds.extend(build_electrical_commands("CU-XLPE-70", 30.0)?);
    all_cmds.extend(build_mep_commands(20_000.0, 40.0, 30.0)?);

    let rec1 = bus.apply_batch(actor.clone(), 1_000, all_cmds)?;
    let rev1 = rec1.revision;
    let snap1 = bus.snapshot();

    let mut pipeline = VerificationPipeline::new();
    let rep1 = register_and_run_tier2_cpu(&snap1, rev1, &mut pipeline, &Tier2Config::default())?;
    assert!(
        rep1.is_passed(),
        "unexpected failure: {:?}",
        rep1.all_diagnostics()
    );
    assert!(pipeline.can_promote_to_shared(rev1, 0).is_ok());

    // Mutate ONLY electrical feeder NodeId(104): ElectricalPower becomes Stale while
    // GlobalFea, MepThermal, MepHydraulics, and FireSprinkler stay FreshPass.
    let rec2 = bus.apply(
        actor.clone(),
        2_000,
        Command::SetPayload {
            id: NodeId(104),
            payload: feeder_circuit_spec("CU-XLPE-4").to_payload()?,
        },
    )?;
    let rev2 = rec2.revision;
    pipeline.mark_stale_for_nodes(&rec2.affected_nodes);

    assert_eq!(
        pipeline.get(CheckKind::ElectricalPower).map(|r| r.state),
        Some(VerificationState::Stale)
    );
    for untouched in [
        CheckKind::GlobalFea,
        CheckKind::MepThermal,
        CheckKind::MepHydraulics,
        CheckKind::FireSprinkler,
    ] {
        assert_eq!(
            pipeline.get(untouched).map(|r| r.state),
            Some(VerificationState::FreshPass)
        );
    }

    // Delayed Tier 2 writeback from snap1 (rev1) must be rejected at current rev2.
    let _ = register_and_run_tier2_cpu(&snap1, rev2, &mut pipeline, &Tier2Config::default())?;
    assert_eq!(
        pipeline.get(CheckKind::ElectricalPower).map(|r| r.state),
        Some(VerificationState::Stale)
    );
    assert!(pipeline.can_promote_to_shared(rev2, 0).is_err());

    // Running on snap2 records FreshFail for ElectricalPower and blocks CDE promotion.
    let _ = register_and_run_tier2_cpu(
        &bus.snapshot(),
        rev2,
        &mut pipeline,
        &Tier2Config::default(),
    )?;
    assert_eq!(
        pipeline.get(CheckKind::ElectricalPower).map(|r| r.state),
        Some(VerificationState::FreshFail)
    );
    let gate_err = pipeline.can_promote_to_shared(rev2, 0);
    assert!(
        matches!(gate_err, Err(ref diags) if diags.iter().any(|d| d.code == "ELECTR_CABLE_FAIL"))
    );

    // Restoring valid feeder cable at rev3 unblocks CDE promotion cleanly.
    let rec3 = bus.apply(
        actor,
        3_000,
        Command::SetPayload {
            id: NodeId(104),
            payload: feeder_circuit_spec("CU-XLPE-70").to_payload()?,
        },
    )?;
    pipeline.mark_stale_for_nodes(&rec3.affected_nodes);
    let _ = register_and_run_tier2_cpu(
        &bus.snapshot(),
        rec3.revision,
        &mut pipeline,
        &Tier2Config::default(),
    )?;
    assert!(pipeline.can_promote_to_shared(rec3.revision, 0).is_ok());
    Ok(())
}

#[test]
fn multi_dtype_f64_vs_f32_cpu_parity() -> Result<(), PigError> {
    let mut bus = CommandBus::new();
    let actor = ActorId::new("parity-eng");
    let mut all_cmds = build_portal_frame_commands(-20_000.0)?;
    all_cmds.extend(build_electrical_commands("CU-XLPE-70", 30.0)?);
    all_cmds.extend(build_mep_commands(20_000.0, 40.0, 30.0)?);
    let _ = bus.apply_batch(actor, 1_000, all_cmds)?;
    let snap = bus.snapshot();

    let device = CpuDevice::new();
    let client = CpuRuntime::default_client(&device);

    let rep64 = verify_snapshot_tier2::<CpuRuntime>(
        &client,
        &snap,
        &Tier2Config {
            dtype: DType::F64,
            ..Tier2Config::default()
        },
    )?;
    let rep32 = verify_snapshot_tier2::<CpuRuntime>(
        &client,
        &snap,
        &Tier2Config {
            dtype: DType::F32,
            ..Tier2Config::default()
        },
    )?;

    assert!(
        rep64.is_passed(),
        "F64 failed: {:?}",
        rep64.all_diagnostics()
    );
    assert!(
        rep32.is_passed(),
        "F32 failed: {:?}",
        rep32.all_diagnostics()
    );

    let s64 = rep64
        .structural_summary
        .ok_or_else(|| PigError::InvalidParameter("missing F64 structural summary".to_owned()))?;
    let s32 = rep32
        .structural_summary
        .ok_or_else(|| PigError::InvalidParameter("missing F32 structural summary".to_owned()))?;
    assert!(
        (s64.max_displacement_m - s32.max_displacement_m).abs() / s64.max_displacement_m < 1e-3
    );
    assert!((s64.max_utilization_ratio - s32.max_utilization_ratio).abs() < 1e-3);

    let e64 = rep64
        .electrical_summary
        .ok_or_else(|| PigError::InvalidParameter("missing F64 electrical summary".to_owned()))?;
    let e32 = rep32
        .electrical_summary
        .ok_or_else(|| PigError::InvalidParameter("missing F32 electrical summary".to_owned()))?;
    assert!((e64.min_v_mag_pu - e32.min_v_mag_pu).abs() < 1e-4);
    assert!((e64.max_cable_v_drop_pct - e32.max_cable_v_drop_pct).abs() < 1e-3);
    if let (Some(f64_ka), Some(f32_ka)) = (e64.max_fault_ka, e32.max_fault_ka) {
        assert!((f64_ka - f32_ka).abs() / f64_ka < 1e-4);
    }

    let h64 = rep64
        .mep_hydraulics_summary
        .ok_or_else(|| PigError::InvalidParameter("missing F64 hydraulics summary".to_owned()))?;
    let h32 = rep32
        .mep_hydraulics_summary
        .ok_or_else(|| PigError::InvalidParameter("missing F32 hydraulics summary".to_owned()))?;
    assert!(
        (h64.min_junction_pressure_pa - h32.min_junction_pressure_pa).abs()
            / h64.min_junction_pressure_pa
            < 1e-3
    );
    assert!((h64.max_velocity_m_s - h32.max_velocity_m_s).abs() < 1e-3);

    let f64_sum = rep64
        .fire_sprinkler_summary
        .ok_or_else(|| PigError::InvalidParameter("missing F64 fire summary".to_owned()))?;
    let f32_sum = rep32
        .fire_sprinkler_summary
        .ok_or_else(|| PigError::InvalidParameter("missing F32 fire summary".to_owned()))?;
    assert!((f64_sum.min_head_pressure_bar - f32_sum.min_head_pressure_bar).abs() < 1e-3);
    assert!((f64_sum.max_total_demand_l_min - f32_sum.max_total_demand_l_min).abs() < 0.2);

    // Unsupported integer dtype must fail cleanly.
    let bad = verify_snapshot_tier2::<CpuRuntime>(
        &client,
        &snap,
        &Tier2Config {
            dtype: DType::I32,
            ..Tier2Config::default()
        },
    );
    assert!(bad.is_err());
    Ok(())
}

#[test]
fn structural_portal_frame_pdelta_and_modal_eigenvalue_analysis() -> Result<(), PigError> {
    let mut bus = CommandBus::new();
    let actor = ActorId::new("struct-modal-eng");
    let _ = bus.apply_batch(actor, 1_000, build_portal_frame_commands(-20_000.0)?)?;
    let snap = bus.snapshot();

    let device = CpuDevice::new();
    let client = CpuRuntime::default_client(&device);

    let cfg = StructuralEvalConfig {
        enable_pdelta: true,
        modal_modes: 3,
        min_fundamental_freq_hz: Some(0.5),
        ..StructuralEvalConfig::default()
    };
    let rep = verify_structural::<CpuRuntime>(&client, &snap, &cfg)?;
    assert!(rep.active);
    assert!(
        !rep.diagnostics
            .iter()
            .any(|d| d.severity == DiagnosticSeverity::Error),
        "unexpected structural errors: {:?}",
        rep.diagnostics
    );

    let summary = rep
        .summary
        .ok_or_else(|| PigError::InvalidParameter("missing structural summary".to_owned()))?;
    assert_eq!(summary.pdelta_converged, Some(true));

    let f1 = summary
        .fundamental_freq_hz
        .ok_or_else(|| PigError::InvalidParameter("missing fundamental_freq_hz".to_owned()))?;
    let t1 = summary
        .fundamental_period_s
        .ok_or_else(|| PigError::InvalidParameter("missing fundamental_period_s".to_owned()))?;
    let mx = summary.modal_mass_participation_x.ok_or_else(|| {
        PigError::InvalidParameter("missing modal_mass_participation_x".to_owned())
    })?;
    let my = summary.modal_mass_participation_y.ok_or_else(|| {
        PigError::InvalidParameter("missing modal_mass_participation_y".to_owned())
    })?;

    assert!(f1.is_finite() && f1 > 0.0, "expected f1 > 0, got {f1}");
    assert!(t1.is_finite() && t1 > 0.0, "expected T1 > 0, got {t1}");
    assert!((t1 - 1.0 / f1).abs() < 1.0e-9);
    assert!(mx.is_finite() && (0.0..=1.0 + 1.0e-6).contains(&mx));
    assert!(my.is_finite() && (0.0..=1.0 + 1.0e-6).contains(&my));

    // Setting min_fundamental_freq_hz above f1 emits a frequency warning diagnostic.
    let strict_cfg = StructuralEvalConfig {
        enable_pdelta: true,
        modal_modes: 3,
        min_fundamental_freq_hz: Some(f1 + 10.0),
        ..StructuralEvalConfig::default()
    };
    let strict_rep = verify_structural::<CpuRuntime>(&client, &snap, &strict_cfg)?;
    assert!(strict_rep.diagnostics.iter().any(|d| {
        d.code == "FEMR_LOW_FUNDAMENTAL_FREQ" && d.severity == DiagnosticSeverity::Warning
    }));
    Ok(())
}

#[test]
fn mep_duct_tree_sizing_reports_pressure_fan_power_and_velocity_limits() -> Result<(), PigError> {
    let mut bus = CommandBus::new();
    let actor = ActorId::new("hvac-eng");

    let trunk = spec_node(
        301,
        "AHU Main Trunk",
        NodeKind::Assembly,
        vec![],
        vec![],
        &PigPhysicsSpec::MepDuctSection {
            section_id: "AHU-MAIN".to_owned(),
            parent_id: None,
            terminal_airflow_m3_s: 0.0,
            length_m: 12.0,
            local_loss_coeffs: vec![0.45],
            fittings: Vec::new(),
            aspect_ratio: None,
            max_velocity_m_s: None,
            terminal_pressure_drop_pa: 0.0,
        },
    )?;
    let branch_north = spec_node(
        302,
        "North Branch",
        NodeKind::Assembly,
        vec![NodeId(301)],
        vec![],
        &PigPhysicsSpec::MepDuctSection {
            section_id: "BRANCH-NORTH".to_owned(),
            parent_id: Some("AHU-MAIN".to_owned()),
            terminal_airflow_m3_s: 0.6,
            length_m: 15.0,
            local_loss_coeffs: vec![0.35, 0.25],
            fittings: Vec::new(),
            aspect_ratio: None,
            max_velocity_m_s: None,
            terminal_pressure_drop_pa: 0.0,
        },
    )?;
    let branch_south = spec_node(
        303,
        "South Branch",
        NodeKind::Assembly,
        vec![NodeId(301)],
        vec![],
        &PigPhysicsSpec::MepDuctSection {
            section_id: "BRANCH-SOUTH".to_owned(),
            parent_id: Some("AHU-MAIN".to_owned()),
            terminal_airflow_m3_s: 0.4,
            length_m: 10.0,
            local_loss_coeffs: vec![0.30],
            fittings: Vec::new(),
            aspect_ratio: None,
            max_velocity_m_s: None,
            terminal_pressure_drop_pa: 0.0,
        },
    )?;
    let branch_north_end = spec_node(
        304,
        "North Terminal Run",
        NodeKind::Assembly,
        vec![NodeId(302)],
        vec![],
        &PigPhysicsSpec::MepDuctSection {
            section_id: "BRANCH-NORTH-END".to_owned(),
            parent_id: Some("BRANCH-NORTH".to_owned()),
            terminal_airflow_m3_s: 0.5,
            length_m: 8.0,
            local_loss_coeffs: vec![0.50],
            fittings: Vec::new(),
            aspect_ratio: None,
            max_velocity_m_s: None,
            terminal_pressure_drop_pa: 0.0,
        },
    )?;

    let _ = bus.apply_batch(
        actor,
        1_000,
        vec![
            Command::UpsertNode { node: trunk },
            Command::UpsertNode { node: branch_north },
            Command::UpsertNode { node: branch_south },
            Command::UpsertNode {
                node: branch_north_end,
            },
        ],
    )?;
    let snap = bus.snapshot();

    let pass_cfg = MepDuctEvalConfig {
        max_velocity_m_s: Some(12.0),
        max_static_pressure_pa: Some(500.0),
        ..MepDuctEvalConfig::default()
    };
    let pass_rep = verify_mep_duct_tree(&snap, &pass_cfg)?;
    assert!(pass_rep.active);
    assert!(
        pass_rep.diagnostics.is_empty(),
        "unexpected duct diagnostics: {:?}",
        pass_rep.diagnostics
    );
    assert_eq!(pass_rep.watched_nodes.len(), 4);

    let summary = pass_rep
        .summary
        .ok_or_else(|| PigError::InvalidParameter("missing duct summary".to_owned()))?;
    assert_eq!(summary.sections_checked, 4);
    assert!((summary.total_airflow_m3_s - 1.5).abs() < 1.0e-9);
    assert!(
        summary.critical_path_static_pressure_pa.is_finite()
            && summary.critical_path_static_pressure_pa > 0.0
    );
    assert!(summary.fan_power_w.is_finite() && summary.fan_power_w > 0.0);
    assert!(summary.max_velocity_m_s.is_finite() && summary.max_velocity_m_s > 0.0);
    assert!(summary.all_velocity_compliant);

    // Tight velocity and static pressure limits trigger actionable error diagnostics.
    let fail_cfg = MepDuctEvalConfig {
        max_velocity_m_s: Some(2.0),
        max_static_pressure_pa: Some(1.0),
        ..MepDuctEvalConfig::default()
    };
    let fail_rep = verify_mep_duct_tree(&snap, &fail_cfg)?;
    assert!(fail_rep.active);
    assert!(fail_rep.diagnostics.iter().any(|d| {
        d.code == "MEPR_DUCT_VELOCITY_EXCEEDED" && d.severity == DiagnosticSeverity::Error
    }));
    assert!(fail_rep.diagnostics.iter().any(|d| {
        d.code == "MEPR_DUCT_PRESSURE_EXCEEDED" && d.severity == DiagnosticSeverity::Error
    }));
    let fail_summary = fail_rep
        .summary
        .ok_or_else(|| PigError::InvalidParameter("missing duct fail summary".to_owned()))?;
    assert!(!fail_summary.all_velocity_compliant);
    Ok(())
}

#[test]
fn structural_portal_frame_exposes_member_forces_and_nodal_displacements() -> Result<(), PigError> {
    let mut bus = CommandBus::new();
    let actor = ActorId::new("struct-forces-eng");
    let _ = bus.apply_batch(actor, 1_000, build_portal_frame_commands(-20_000.0)?)?;
    let snap = bus.snapshot();

    let device = CpuDevice::new();
    let client = CpuRuntime::default_client(&device);
    let rep = verify_structural::<CpuRuntime>(&client, &snap, &StructuralEvalConfig::default())?;
    assert!(rep.active);
    assert_eq!(rep.member_forces.len(), 3);
    assert_eq!(rep.nodal_displacements.len(), 4);

    let beam = rep
        .member_forces
        .iter()
        .find(|m| m.pig_id == NodeId(22))
        .ok_or_else(|| PigError::InvalidParameter("missing roof girder force record".to_owned()))?;
    assert_eq!(beam.load_case, "ULS");
    assert!(!beam.is_column);
    assert!((beam.length_m - 6.0).abs() < 1.0e-9);
    assert!(
        beam.m_ed_pos_nm > 0.0,
        "expected positive sagging moment, got {}",
        beam.m_ed_pos_nm
    );
    assert!(
        beam.m_ed_neg_nm < 0.0,
        "expected negative hogging moment, got {}",
        beam.m_ed_neg_nm
    );
    assert!(
        beam.v_ed_z_n > 0.0,
        "expected non-zero shear Vz, got {}",
        beam.v_ed_z_n
    );
    assert_eq!(beam.stations.len(), 9);
    assert!(beam.stations[0].x_m.abs() < 1.0e-9);
    assert!((beam.stations[8].x_m - 6.0).abs() < 1.0e-9);
    assert!(beam.stations.iter().all(|s| {
        s.x_m.is_finite()
            && s.shear_z_n.is_finite()
            && s.moment_y_nm.is_finite()
            && s.shear_y_n.is_finite()
            && s.moment_z_nm.is_finite()
    }));

    let base_a = rep
        .nodal_displacements
        .iter()
        .find(|n| n.pig_id == NodeId(10))
        .ok_or_else(|| PigError::InvalidParameter("missing base A1 displacement".to_owned()))?;
    assert_eq!(base_a.load_case, "ULS");
    assert!(base_a.translation_m.iter().all(|v| v.abs() < 1.0e-12));
    assert!(base_a.rotation_rad.iter().all(|v| v.abs() < 1.0e-12));

    let eave_a = rep
        .nodal_displacements
        .iter()
        .find(|n| n.pig_id == NodeId(12))
        .ok_or_else(|| PigError::InvalidParameter("missing eave A1 displacement".to_owned()))?;
    assert!((eave_a.coords_m[2] - 4.0).abs() < 1.0e-9);
    assert!(
        eave_a.translation_m[0] > 0.0,
        "expected positive lateral X sway, got {:?}",
        eave_a.translation_m
    );
    assert!(
        eave_a.translation_m[2] < 0.0,
        "expected downward Z settlement, got {:?}",
        eave_a.translation_m
    );

    let tier2 = verify_snapshot_tier2_cpu(
        &snap,
        &Tier2Config {
            structural_pdelta: false,
            ..Tier2Config::default()
        },
    )?;
    assert_eq!(tier2.member_forces, rep.member_forces);
    assert_eq!(tier2.nodal_displacements, rep.nodal_displacements);
    Ok(())
}
