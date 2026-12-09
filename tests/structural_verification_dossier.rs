//! Public Structural Verification Dossier — automated `< 0.5%` parity benchmarks against
//! closed-form analytical and NAFEMS reference solutions.
//!
//! Coverage:
//! 1. 2D/3D frames: Euler-Bernoulli simply-supported UDL, cantilever tip load, and 3D portal frame
//!    global translational equilibrium.
//! 2. Plates/shells: Kirchhoff Navier simply-supported square plate under uniform pressure on a
//!    16x16 MITC4 `Shell4` mesh.
//! 3. Geometric nonlinearity (P-Delta): cantilever sway amplification against the exact stability
//!    factor `3 (tan(kL) - kL) / (kL)^3`.
//! 4. Modal eigenvalues: cantilever first two natural frequencies `f_1, f_2` against closed-form
//!    Euler-Bernoulli `lambda_n^2 / (2 pi L^2) * sqrt(EI / (rho A))`.
//! 5. Eurocode 2 (`eurocode-generic`): RC rectangular beam flexural design and RC column `P-M`
//!    capacity.
//! 6. Eurocode 3 (`eurocode-generic`): IPE300 column buckling reduction factor `chi` (curve `b`).
//! 7. ACI 318 (`aci-generic`): `1.2D + 1.6L` ULS combination and `phi` strength reduction factors.
//! 8. BS 8666:2020: Shape 00, 21, and 51 cutting lengths, mandrel radii, and nominal unit mass
//!    `0.006165 * d^2`.

#![forbid(unsafe_code)]

use std::f64::consts::PI;

use aecr_cost::{Bs8666ShapeCode, cutting_length_mm, min_mandrel_radius_mm, nominal_mass_kg_per_m};
use femr::core::{
    BeamDistributedLoad, BeamSection, DofMask, Element, ElementId, ElementKind, FemrError,
    LoadCase, LoadCaseId, Material, MaterialId, NodalLoad, Node, NodeId, Section, SectionId,
    StructuralModel,
};
use femr::design::{
    DesignCodePack, RcBeamInput, RcColumnInput, SteelMemberInput, check_rc_column_pm,
    check_steel_member, design_rc_beam,
};
use femr::elements::mitc4_uniform_pressure_load_global;
use femr::solver::{
    DType, MassFormulation, ModalConfig, PDeltaConfig, SolverConfig, solve_modal_cpu,
    solve_pdelta_cpu, solve_static_cpu,
};

const PARITY_TOL: f64 = 0.005;

fn assert_rel_parity(label: &str, computed: f64, reference: f64) {
    let denom = reference.abs().max(1.0e-12);
    let rel_err = (computed - reference).abs() / denom;
    assert!(
        rel_err < PARITY_TOL,
        "{label}: computed={computed:.6e}, reference={reference:.6e}, rel_err={rel_err:.4e} >= {PARITY_TOL}"
    );
}

#[test]
fn benchmark_frame_simply_supported_udl_and_cantilever_tip() -> Result<(), FemrError> {
    let e_pa = 210.0e9_f64;
    let sec = BeamSection::rectangular(0.25, 0.45)?;
    let span_m = 6.0_f64;
    let w_n_per_m = 15_000.0_f64;

    // 1a. Simply-supported Euler-Bernoulli beam under uniform downward load.
    let mut ss = StructuralModel::new();
    ss.add_material(Material::steel_s355(MaterialId(1)))?;
    ss.add_section(Section::beam(SectionId(1), "Rect250x450", sec)?)?;
    ss.add_node(Node::with_restraint(
        NodeId(1),
        [0.0, 0.0, 0.0],
        DofMask {
            ux: true,
            uy: true,
            uz: true,
            rx: true,
            ry: false,
            rz: false,
        },
    ))?;
    ss.add_node(Node::new(NodeId(2), [0.5 * span_m, 0.0, 0.0]))?;
    ss.add_node(Node::with_restraint(
        NodeId(3),
        [span_m, 0.0, 0.0],
        DofMask {
            ux: false,
            uy: true,
            uz: true,
            rx: false,
            ry: false,
            rz: false,
        },
    ))?;
    for (eid, a, b) in [(1_u32, 1_u32, 2_u32), (2_u32, 2_u32, 3_u32)] {
        ss.add_element(Element::new(
            ElementId(eid),
            ElementKind::Beam2 {
                nodes: [NodeId(a), NodeId(b)],
                section: SectionId(1),
                material: MaterialId(1),
                ref_vector: None,
                timoshenko: false,
            },
        ))?;
    }
    let mut lc_ss = LoadCase::new(LoadCaseId(1), "UDL");
    for eid in [1_u32, 2_u32] {
        lc_ss.beam_loads.push(BeamDistributedLoad {
            element: ElementId(eid),
            local_force_n_per_m: [0.0, 0.0, -w_n_per_m],
        });
    }
    let sol_ss = solve_static_cpu(&ss, &lc_ss, &SolverConfig::default())?;
    let w_mid_exact = 5.0 * w_n_per_m * span_m.powi(4) / (384.0 * e_pa * sec.iy_m4);
    let theta_end_exact = w_n_per_m * span_m.powi(3) / (24.0 * e_pa * sec.iy_m4);
    assert_rel_parity(
        "SS UDL midspan deflection",
        -sol_ss.displacement(NodeId(2))?[2],
        w_mid_exact,
    );
    assert_rel_parity(
        "SS UDL end rotation",
        sol_ss.displacement(NodeId(1))?[4],
        theta_end_exact,
    );
    assert!(sol_ss.equilibrium_residual < 1.0e-7);

    // 1b. Cantilever Euler-Bernoulli beam under downward tip load.
    let cant_l = 4.0_f64;
    let tip_p = 20_000.0_f64;
    let mut cant = StructuralModel::new();
    cant.add_material(Material::steel_s355(MaterialId(1)))?;
    cant.add_section(Section::beam(SectionId(1), "Rect250x450", sec)?)?;
    cant.add_node(Node::with_restraint(
        NodeId(1),
        [0.0, 0.0, 0.0],
        DofMask::fixed(),
    ))?;
    cant.add_node(Node::new(NodeId(2), [cant_l, 0.0, 0.0]))?;
    cant.add_element(Element::new(
        ElementId(1),
        ElementKind::Beam2 {
            nodes: [NodeId(1), NodeId(2)],
            section: SectionId(1),
            material: MaterialId(1),
            ref_vector: None,
            timoshenko: false,
        },
    ))?;
    let mut lc_cant = LoadCase::new(LoadCaseId(1), "TipPoint");
    lc_cant.nodal_loads.push(NodalLoad {
        node: NodeId(2),
        forces_nm: [0.0, 0.0, -tip_p, 0.0, 0.0, 0.0],
    });
    let sol_cant = solve_static_cpu(&cant, &lc_cant, &SolverConfig::default())?;
    let w_tip_exact = tip_p * cant_l.powi(3) / (3.0 * e_pa * sec.iy_m4);
    let theta_tip_exact = tip_p * cant_l.powi(2) / (2.0 * e_pa * sec.iy_m4);
    assert_rel_parity(
        "Cantilever tip deflection",
        -sol_cant.displacement(NodeId(2))?[2],
        w_tip_exact,
    );
    assert_rel_parity(
        "Cantilever tip rotation",
        sol_cant.displacement(NodeId(2))?[4],
        theta_tip_exact,
    );
    assert!(sol_cant.equilibrium_residual < 1.0e-7);

    Ok(())
}

#[test]
fn benchmark_3d_portal_frame_global_equilibrium() -> Result<(), FemrError> {
    let bay_x = 6.0_f64;
    let bay_y = 5.0_f64;
    let height_z = 4.0_f64;

    let mut model = StructuralModel::new();
    model.add_material(Material::steel_s355(MaterialId(1)))?;
    model.add_section(Section::beam(
        SectionId(1),
        "Col300x300",
        BeamSection::rectangular(0.30, 0.30)?,
    )?)?;
    model.add_section(Section::beam(
        SectionId(2),
        "Beam250x450",
        BeamSection::rectangular(0.25, 0.45)?,
    )?)?;

    // Base fixed nodes (1..=4) and roof nodes (5..=8).
    let base_coords = [
        [0.0, 0.0, 0.0],
        [bay_x, 0.0, 0.0],
        [bay_x, bay_y, 0.0],
        [0.0, bay_y, 0.0],
    ];
    for (idx, coords) in base_coords.into_iter().enumerate() {
        model.add_node(Node::with_restraint(
            NodeId((idx + 1) as u32),
            coords,
            DofMask::fixed(),
        ))?;
        model.add_node(Node::new(
            NodeId((idx + 5) as u32),
            [coords[0], coords[1], height_z],
        ))?;
    }

    // 4 columns.
    for i in 0..4_u32 {
        model.add_element(Element::new(
            ElementId(i + 1),
            ElementKind::Beam2 {
                nodes: [NodeId(i + 1), NodeId(i + 5)],
                section: SectionId(1),
                material: MaterialId(1),
                ref_vector: None,
                timoshenko: false,
            },
        ))?;
    }
    // 4 perimeter roof beams.
    let roof_pairs = [(5_u32, 6_u32), (6, 7), (7, 8), (8, 5)];
    for (idx, (a, b)) in roof_pairs.into_iter().enumerate() {
        model.add_element(Element::new(
            ElementId((idx + 5) as u32),
            ElementKind::Beam2 {
                nodes: [NodeId(a), NodeId(b)],
                section: SectionId(2),
                material: MaterialId(1),
                ref_vector: None,
                timoshenko: false,
            },
        ))?;
    }

    let mut lc = LoadCase::new(LoadCaseId(1), "GravityAndWind");
    let wind_fx = 12_500.0_f64;
    let wind_fy = 7_500.0_f64;
    let roof_fz = -40_000.0_f64;
    for nid in 5..=8_u32 {
        lc.nodal_loads.push(NodalLoad {
            node: NodeId(nid),
            forces_nm: [wind_fx, wind_fy, roof_fz, 0.0, 0.0, 0.0],
        });
    }

    let sol = solve_static_cpu(&model, &lc, &SolverConfig::default())?;
    let total_r = sol.reactions.values().fold([0.0_f64; 3], |acc, r| {
        [acc[0] + r[0], acc[1] + r[1], acc[2] + r[2]]
    });
    let expected_rx = -4.0 * wind_fx;
    let expected_ry = -4.0 * wind_fy;
    let expected_rz = -4.0 * roof_fz;

    assert_rel_parity("3D portal sum Rx", total_r[0], expected_rx);
    assert_rel_parity("3D portal sum Ry", total_r[1], expected_ry);
    assert_rel_parity("3D portal sum Rz", total_r[2], expected_rz);
    assert!(sol.equilibrium_residual < 1.0e-6);
    let reaction_balance_norm = ((total_r[0] - expected_rx).powi(2)
        + (total_r[1] - expected_ry).powi(2)
        + (total_r[2] - expected_rz).powi(2))
    .sqrt();
    assert!(reaction_balance_norm < 1.0e-6);

    Ok(())
}

#[test]
fn benchmark_plate_kirchhoff_navier_mitc4_shell4() -> Result<(), FemrError> {
    let side = 2.0_f64;
    let thickness = side / 100.0;
    let n_div = 16_usize;
    let step = side / (n_div as f64);
    let e_pa = 210.0e9_f64;
    let nu = 0.3_f64;
    let q_pa = 1_000.0_f64;

    let mut plate = StructuralModel::new();
    plate.add_material(Material::steel_s355(MaterialId(1)))?;
    plate.add_section(Section::shell(SectionId(1), "ThinPlate", thickness)?)?;

    let node_id = |ix: usize, iy: usize| -> NodeId { NodeId((iy * (n_div + 1) + ix + 1) as u32) };
    for iy in 0..=n_div {
        for ix in 0..=n_div {
            let on_edge = ix == 0 || ix == n_div || iy == 0 || iy == n_div;
            let mask = if ix == 0 && iy == 0 {
                DofMask::pinned()
            } else if ix == n_div && iy == 0 {
                DofMask {
                    ux: false,
                    uy: true,
                    uz: true,
                    rx: false,
                    ry: false,
                    rz: false,
                }
            } else if on_edge {
                DofMask::roller_z()
            } else {
                DofMask::free()
            };
            plate.add_node(Node::with_restraint(
                node_id(ix, iy),
                [step * (ix as f64), step * (iy as f64), 0.0],
                mask,
            ))?;
        }
    }

    let mut lc = LoadCase::new(LoadCaseId(1), "UniformPressure");
    let mut eid = 1_u32;
    for iy in 0..n_div {
        for ix in 0..n_div {
            let n0 = node_id(ix, iy);
            let n1 = node_id(ix + 1, iy);
            let n2 = node_id(ix + 1, iy + 1);
            let n3 = node_id(ix, iy + 1);
            let coords = [
                [step * (ix as f64), step * (iy as f64), 0.0],
                [step * ((ix + 1) as f64), step * (iy as f64), 0.0],
                [step * ((ix + 1) as f64), step * ((iy + 1) as f64), 0.0],
                [step * (ix as f64), step * ((iy + 1) as f64), 0.0],
            ];
            plate.add_element(Element::new(
                ElementId(eid),
                ElementKind::Shell4 {
                    nodes: [n0, n1, n2, n3],
                    section: SectionId(1),
                    material: MaterialId(1),
                },
            ))?;
            let fe = mitc4_uniform_pressure_load_global(coords, -q_pa)?;
            for (a, nid) in [n0, n1, n2, n3].into_iter().enumerate() {
                let off = 6 * a;
                lc.nodal_loads.push(NodalLoad {
                    node: nid,
                    forces_nm: [
                        fe[off],
                        fe[off + 1],
                        fe[off + 2],
                        fe[off + 3],
                        fe[off + 4],
                        fe[off + 5],
                    ],
                });
            }
            eid += 1;
        }
    }

    let sol = solve_static_cpu(&plate, &lc, &SolverConfig::default())?;
    let d_rigidity = e_pa * thickness.powi(3) / (12.0 * (1.0 - nu * nu));
    let w_navier = 0.004_062_35 * q_pa * side.powi(4) / d_rigidity;
    let center = node_id(n_div / 2, n_div / 2);
    let w_fem = -sol.displacement(center)?[2];
    assert_rel_parity(
        "MITC4 16x16 Kirchhoff Navier center deflection",
        w_fem,
        w_navier,
    );
    assert!(sol.equilibrium_residual < 1.0e-6);

    Ok(())
}

#[test]
fn benchmark_pdelta_cantilever_sway_amplification() -> Result<(), FemrError> {
    let height_m = 4.0_f64;
    let n_seg = 8_usize;
    let dz = height_m / (n_seg as f64);
    let sec = BeamSection::rectangular(0.25, 0.25)?;
    let e_pa = 210.0e9_f64;
    let p_cr = PI * PI * e_pa * sec.iy_m4 / (4.0 * height_m * height_m);
    let p_applied = 0.40 * p_cr;
    let v_lat = 10_000.0_f64;

    let mut model = StructuralModel::new();
    model.add_material(Material::steel_s355(MaterialId(1)))?;
    model.add_section(Section::beam(SectionId(1), "Col250", sec)?)?;
    for i in 0..=n_seg {
        let mask = if i == 0 {
            DofMask::fixed()
        } else {
            DofMask::free()
        };
        model.add_node(Node::with_restraint(
            NodeId((i + 1) as u32),
            [0.0, 0.0, dz * (i as f64)],
            mask,
        ))?;
    }
    for el in 0..n_seg {
        model.add_element(Element::new(
            ElementId((el + 1) as u32),
            ElementKind::Beam2 {
                nodes: [NodeId((el + 1) as u32), NodeId((el + 2) as u32)],
                section: SectionId(1),
                material: MaterialId(1),
                ref_vector: None,
                timoshenko: false,
            },
        ))?;
    }

    let mut lc = LoadCase::new(LoadCaseId(1), "SwayBuckling");
    lc.nodal_loads.push(NodalLoad {
        node: NodeId((n_seg + 1) as u32),
        forces_nm: [v_lat, 0.0, -p_applied, 0.0, 0.0, 0.0],
    });

    let lin = solve_static_cpu(&model, &lc, &SolverConfig::default())?;
    let pd = solve_pdelta_cpu(&model, &lc, &PDeltaConfig::default())?;

    let top = NodeId((n_seg + 1) as u32);
    let amp_num = pd.static_solution.displacement(top)?[0] / lin.displacement(top)?[0];
    let kl = 0.5 * PI * (p_applied / p_cr).sqrt();
    let amp_exact = 3.0 * (kl.tan() - kl) / kl.powi(3);
    assert_rel_parity("P-Delta cantilever sway amplification", amp_num, amp_exact);

    Ok(())
}

#[test]
fn benchmark_modal_cantilever_first_two_frequencies() -> Result<(), FemrError> {
    let length_m = 5.0_f64;
    let n_el = 10_usize;
    let dx = length_m / (n_el as f64);
    let sec = BeamSection::rectangular(0.15, 0.25)?;
    let mat = Material::steel_s355(MaterialId(1));
    let e_pa = 210.0e9_f64;
    let rho = 7_850.0_f64;

    let mut model = StructuralModel::new();
    model.add_material(mat)?;
    model.add_section(Section::beam(SectionId(1), "Rect150x250", sec)?)?;
    for i in 0..=n_el {
        let mask = if i == 0 {
            DofMask::fixed()
        } else {
            DofMask::free()
        };
        model.add_node(Node::with_restraint(
            NodeId((i + 1) as u32),
            [dx * (i as f64), 0.0, 0.0],
            mask,
        ))?;
    }
    for el in 0..n_el {
        model.add_element(Element::new(
            ElementId((el + 1) as u32),
            ElementKind::Beam2 {
                nodes: [NodeId((el + 1) as u32), NodeId((el + 2) as u32)],
                section: SectionId(1),
                material: MaterialId(1),
                ref_vector: None,
                timoshenko: false,
            },
        ))?;
    }

    let lambda_1 = 1.875_104_07_f64;
    let lambda_2 = 4.694_091_13_f64;
    let f1_weak_exact = (lambda_1.powi(2) / (2.0 * PI * length_m.powi(2)))
        * (e_pa * sec.iz_m4 / (rho * sec.area_m2)).sqrt();
    let f1_strong_exact = (lambda_1.powi(2) / (2.0 * PI * length_m.powi(2)))
        * (e_pa * sec.iy_m4 / (rho * sec.area_m2)).sqrt();
    let f2_weak_exact = (lambda_2.powi(2) / (2.0 * PI * length_m.powi(2)))
        * (e_pa * sec.iz_m4 / (rho * sec.area_m2)).sqrt();

    let modal = solve_modal_cpu(
        &model,
        &ModalConfig {
            dtype: DType::F64,
            num_modes: 6,
            mass_formulation: MassFormulation::Consistent,
        },
    )?;
    assert_eq!(modal.modes.len(), 6);
    assert_rel_parity(
        "Modal cantilever f1 weak",
        modal.modes[0].frequency_hz,
        f1_weak_exact,
    );
    assert_rel_parity(
        "Modal cantilever f1 strong",
        modal.modes[1].frequency_hz,
        f1_strong_exact,
    );
    assert_rel_parity(
        "Modal cantilever f2 weak",
        modal.modes[2].frequency_hz,
        f2_weak_exact,
    );

    Ok(())
}

#[test]
fn benchmark_ec2_rc_beam_and_column_code_checks() -> Result<(), Box<dyn std::error::Error>> {
    let ec2 = DesignCodePack::builtin("eurocode-generic")?;
    let b = 0.30_f64;
    let h = 0.55_f64;
    let cover = 0.030_f64;
    let link_mm = 10.0_f64;
    let main_mm = 20.0_f64;
    let fck = 30.0e6_f64;
    let fyk = 500.0e6_f64;
    let m_ed = 180.0e3_f64;
    let v_ed = 110.0e3_f64;

    let beam_res = design_rc_beam(
        &RcBeamInput {
            width_m: b,
            depth_m: h,
            cover_m: cover,
            fck_pa: fck,
            fyk_pa: fyk,
            m_ed_nm: m_ed,
            v_ed_n: v_ed,
            link_dia_mm: link_mm,
            main_bar_dia_mm: main_mm,
        },
        &ec2,
    )?;
    assert!(beam_res.passed);
    assert!(!beam_res.compression_steel_needed);

    // Closed-form EN 1992-1-1 singly reinforced rectangular stress-block solution.
    let d = h - (cover + link_mm * 1.0e-3 + 0.5 * main_mm * 1.0e-3);
    let f_cd = 0.85 * fck / 1.5;
    let f_yd = fyk / 1.15;
    let k0 = m_ed / (f_cd * b * d * d);
    let s = d * (1.0 - (1.0 - 2.0 * k0).sqrt());
    let z = d - 0.5 * s;
    let as_req_exact = m_ed / (f_yd * z);
    assert_rel_parity("EC2 RC beam As_req", beam_res.as_req_m2, as_req_exact);

    // EC2 RC column pure axial capacity N_Rd,max.
    let col_b = 0.40_f64;
    let col_h = 0.40_f64;
    let as_total = 8.0 * (PI * 0.020 * 0.020 * 0.25);
    let col_res = check_rc_column_pm(
        &RcColumnInput {
            width_m: col_b,
            depth_m: col_h,
            cover_m: 0.045,
            fck_pa: fck,
            fyk_pa: fyk,
            as_total_m2: as_total,
            n_ed_n: 1_800.0e3,
            m_ed_nm: 65.0e3,
        },
        &ec2,
    )?;
    assert!(col_res.passed);
    let n_rd_max_exact = f_cd * (col_b * col_h - as_total) + f_yd * as_total;
    assert_rel_parity("EC2 RC column N_Rd,max", col_res.n_rd_max_n, n_rd_max_exact);

    Ok(())
}

#[test]
fn benchmark_ec3_ipe300_column_buckling_chi() -> Result<(), Box<dyn std::error::Error>> {
    let ec3 = DesignCodePack::builtin("eurocode-generic")?;
    let ipe300 = BeamSection::i_section(0.300, 0.150, 0.0107, 0.0071)?;
    let fy = 355.0e6_f64;
    let e_pa = 210.0e9_f64;
    let length_m = 4.5_f64;
    let n_ed = 500.0e3_f64;

    let res = check_steel_member(
        &SteelMemberInput {
            section: ipe300,
            fy_pa: fy,
            elastic_modulus_pa: e_pa,
            length_m,
            effective_length_factor_y: 1.0,
            effective_length_factor_z: 1.0,
            n_ed_n: n_ed,
            my_ed_nm: 0.0,
            mz_ed_nm: 0.0,
            vy_ed_n: 0.0,
            vz_ed_n: 0.0,
        },
        &ec3,
    )?;

    let n_cr_y_exact = PI * PI * e_pa * ipe300.iy_m4 / (length_m * length_m);
    let n_cr_z_exact = PI * PI * e_pa * ipe300.iz_m4 / (length_m * length_m);
    assert_rel_parity("EC3 IPE300 N_cr,y", res.n_cr_y_n, n_cr_y_exact);
    assert_rel_parity("EC3 IPE300 N_cr,z", res.n_cr_z_n, n_cr_z_exact);

    // Closed-form EN 1993-1-1 Cl. 6.3.1.2 buckling curve b (alpha = 0.34), minor axis governs.
    let n_pl = ipe300.area_m2 * fy;
    let lambda_bar = (n_pl / n_cr_z_exact).sqrt();
    let alpha = 0.34_f64;
    let phi = 0.5 * (1.0 + alpha * (lambda_bar - 0.2) + lambda_bar * lambda_bar);
    let chi_exact = (1.0 / (phi + (phi * phi - lambda_bar * lambda_bar).sqrt())).min(1.0);
    let n_b_rd_exact = chi_exact * n_pl / ec3.gamma_m0;
    let ratio_exact = n_ed / n_b_rd_exact;

    assert_rel_parity(
        "EC3 IPE300 buckling utilization",
        res.axial_buckling_ratio,
        ratio_exact,
    );

    Ok(())
}

#[test]
fn benchmark_aci318_load_factors_and_phi_reduction() -> Result<(), Box<dyn std::error::Error>> {
    let aci = DesignCodePack::builtin("aci-generic")?;
    assert_rel_parity("ACI 318 ULS dead factor", aci.uls_dead_factor, 1.2);
    assert_rel_parity("ACI 318 ULS live factor", aci.uls_live_factor, 1.6);
    assert_rel_parity("ACI 318 phi_flexure", aci.phi_flexure, 0.90);
    assert_rel_parity("ACI 318 phi_shear", aci.phi_shear, 0.75);
    assert_rel_parity("ACI 318 phi_axial", aci.phi_axial, 0.65);

    let m_dead = 70.0e3_f64;
    let m_live = 55.0e3_f64;
    let m_u = aci.uls_dead_factor * m_dead + aci.uls_live_factor * m_live;
    let v_u = aci.uls_dead_factor * 45.0e3 + aci.uls_live_factor * 35.0e3;

    let b = 0.30_f64;
    let h = 0.55_f64;
    let cover = 0.040_f64;
    let link_mm = 10.0_f64;
    let main_mm = 20.0_f64;
    let fc_prime = 28.0e6_f64;
    let fy = 420.0e6_f64;

    let res = design_rc_beam(
        &RcBeamInput {
            width_m: b,
            depth_m: h,
            cover_m: cover,
            fck_pa: fc_prime,
            fyk_pa: fy,
            m_ed_nm: m_u,
            v_ed_n: v_u,
            link_dia_mm: link_mm,
            main_bar_dia_mm: main_mm,
        },
        &aci,
    )?;
    assert!(res.passed);

    // Closed-form ACI 318 Whitney rectangular stress block with phi = 0.90.
    let d = h - (cover + link_mm * 1.0e-3 + 0.5 * main_mm * 1.0e-3);
    let sigma_c = 0.85 * fc_prime;
    let k0 = m_u / (0.90 * sigma_c * b * d * d);
    let a = d * (1.0 - (1.0 - 2.0 * k0).sqrt());
    let as_req_exact = m_u / (0.90 * fy * (d - 0.5 * a));
    assert_rel_parity("ACI 318 RC beam As_req", res.as_req_m2, as_req_exact);

    Ok(())
}

#[test]
fn benchmark_bs8666_2020_shapes_mandrels_and_unit_mass() -> Result<(), Box<dyn std::error::Error>> {
    // Mandrel radii: r = 2d for d <= 16 mm, r = 3.5d for d > 16 mm.
    for d in [10_u16, 12, 16] {
        assert_rel_parity(
            "BS 8666 mandrel <= 16mm",
            min_mandrel_radius_mm(d)?,
            2.0 * f64::from(d),
        );
    }
    for d in [20_u16, 25, 32] {
        assert_rel_parity(
            "BS 8666 mandrel > 16mm",
            min_mandrel_radius_mm(d)?,
            3.5 * f64::from(d),
        );
    }

    // Shape 00: straight bar L = A (exact 25 mm multiple).
    let l00 = cutting_length_mm(&Bs8666ShapeCode::Shape00 { a_mm: 5_800.0 }, 20)?;
    assert_eq!(l00, 5_800);

    // Shape 21: U-bar L = A + B + C - r - 2d, rounded up to 25 mm.
    // d = 16 mm -> r = 32 mm -> 400 + 600 + 400 - 32 - 32 = 1336 mm -> rounds up to 1350 mm.
    let l21 = cutting_length_mm(
        &Bs8666ShapeCode::Shape21 {
            a_mm: 400.0,
            b_mm: 600.0,
            c_mm: 400.0,
        },
        16,
    )?;
    assert_eq!(l21, 1_350);

    // Shape 51: closed link L = 2(A + B) + 20d, rounded up to 25 mm.
    // d = 10 mm -> 2(250 + 450) + 200 = 1600 mm -> exact 1600 mm.
    let l51 = cutting_length_mm(
        &Bs8666ShapeCode::Shape51 {
            a_mm: 250.0,
            b_mm: 450.0,
        },
        10,
    )?;
    assert_eq!(l51, 1_600);

    // Nominal unit mass: 0.006165 * d^2 kg/m (< 0.5% parity across standard diameters).
    for d in [8_u16, 10, 12, 16, 20, 25, 32, 40] {
        let m_computed = nominal_mass_kg_per_m(d)?;
        let m_ref = 0.006_165 * f64::from(d) * f64::from(d);
        assert_rel_parity("BS 4449/8666 unit mass", m_computed, m_ref);
    }

    Ok(())
}
