//! Structural engineering sign-convention regression gate.
//!
//! Verifies that 3D Euler-Bernoulli beam solutions and rendered shear/moment diagrams satisfy
//! canonical structural sign conventions:
//! - Sagging bending moment (bottom fiber tension) is positive (`+M > 0`).
//! - Hogging bending moment (top fiber tension) is negative (`-M < 0`).
//! - Support shear under downward UDL satisfies `V(0) = +wL/2`, `V(L) = -wL/2`, and `dM/dx = V(x)`.
//! - Axial tension is positive (`+N > 0`) and axial compression is negative (`-N < 0`).

#![forbid(unsafe_code)]

use aecr_draw::dossier::BeamDiagramSeries;
use femr::core::{
    BeamDistributedLoad, BeamSection, DofMask, Element, ElementId, ElementKind, FemrError,
    LoadCase, LoadCaseId, Material, MaterialId, NodalLoad, Node, NodeId, Section, SectionId,
    StructuralModel,
};
use femr::solver::{SolverConfig, solve_static_cpu};

/// Internal section forces `(N, V_z, M_y)` at local coordinate `x` along a horizontal `+X` beam
/// element from net local end forces `f = [Fx1, Fy1, Fz1, Mx1, My1, Mz1, ...]` and uniform
/// transverse load `qz` (`N/m`, positive `+Z` upward).
fn beam_internal_forces_xz(f_end: [f64; 12], qz_n_per_m: f64, x_m: f64) -> (f64, f64, f64) {
    let axial_n = -f_end[0];
    let shear_v = f_end[2] + qz_n_per_m * x_m;
    let moment_m = f_end[4] + f_end[2] * x_m + 0.5 * qz_n_per_m * x_m * x_m;
    (axial_n, shear_v, moment_m)
}

#[test]
fn simply_supported_udl_sagging_moment_shear_and_derivative_gate() -> Result<(), FemrError> {
    let span_m = 6.0_f64;
    let half_span = 0.5 * span_m;
    let w_n_per_m = 12_000.0_f64;
    let qz = -w_n_per_m;

    let mut model = StructuralModel::new();
    model.add_material(Material::steel_s355(MaterialId(1)))?;
    model.add_section(Section::beam(
        SectionId(1),
        "Rect300x500",
        BeamSection::rectangular(0.30, 0.50)?,
    )?)?;

    // Pin at x = 0 (restrain ux, uy, uz, rx to prevent rigid-body roll), free midspan, roller at x = L.
    model.add_node(Node::with_restraint(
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
    model.add_node(Node::new(NodeId(2), [half_span, 0.0, 0.0]))?;
    model.add_node(Node::with_restraint(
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

    for (eid, n0, n1) in [(1_u32, 1_u32, 2_u32), (2_u32, 2_u32, 3_u32)] {
        model.add_element(Element::new(
            ElementId(eid),
            ElementKind::Beam2 {
                nodes: [NodeId(n0), NodeId(n1)],
                section: SectionId(1),
                material: MaterialId(1),
                ref_vector: None,
                timoshenko: false,
            },
        ))?;
    }

    let mut lc = LoadCase::new(LoadCaseId(1), "DownwardUDL");
    for eid in [1_u32, 2_u32] {
        lc.beam_loads.push(BeamDistributedLoad {
            element: ElementId(eid),
            local_force_n_per_m: [0.0, 0.0, qz],
        });
    }

    let sol = solve_static_cpu(&model, &lc, &SolverConfig::default())?;
    assert!(sol.equilibrium_residual < 1.0e-7);

    let f_left = sol.beam_end_force(ElementId(1))?;
    let f_right = sol.beam_end_force(ElementId(2))?;

    let (_, v_0, m_0) = beam_internal_forces_xz(f_left, qz, 0.0);
    let (_, v_mid_left, m_mid_left) = beam_internal_forces_xz(f_left, qz, half_span);
    let (_, v_mid_right, m_mid_right) = beam_internal_forces_xz(f_right, qz, 0.0);
    let (_, v_l, m_l) = beam_internal_forces_xz(f_right, qz, half_span);

    let v_expected = 0.5 * w_n_per_m * span_m;
    let m_expected = w_n_per_m * span_m * span_m / 8.0;

    // Support shears: V(0) = +wL/2, V(L) = -wL/2.
    assert!(v_0 > 0.0, "left support shear V(0) must be positive");
    assert!(v_l < 0.0, "right support shear V(L) must be negative");
    assert!((v_0 - v_expected).abs() / v_expected < 1.0e-9);
    assert!((v_l + v_expected).abs() / v_expected < 1.0e-9);
    assert!(v_mid_left.abs() < 1.0e-6);
    assert!(v_mid_right.abs() < 1.0e-6);

    // Midspan sagging bending moment: +M > 0, zero at pin/roller supports.
    assert!(m_mid_left > 0.0, "midspan sagging moment must be positive");
    assert!((m_mid_left - m_expected).abs() / m_expected < 1.0e-9);
    assert!((m_mid_right - m_expected).abs() / m_expected < 1.0e-9);
    assert!(m_0.abs() < 1.0e-6);
    assert!(m_l.abs() < 1.0e-6);

    // Differential equilibrium dM/dx == V(x) verified by central finite differences along both spans.
    let h = 1.0e-4_f64;
    for frac in [0.25_f64, 0.50, 0.75] {
        let x = frac * half_span;
        let (_, v_x, _) = beam_internal_forces_xz(f_left, qz, x);
        let (_, _, m_minus) = beam_internal_forces_xz(f_left, qz, x - h);
        let (_, _, m_plus) = beam_internal_forces_xz(f_left, qz, x + h);
        let dm_dx = (m_plus - m_minus) / (2.0 * h);
        assert!(
            (dm_dx - v_x).abs() < 1.0e-3,
            "left half dM/dx ({dm_dx}) must match V(x) ({v_x})"
        );

        let (_, v_r, _) = beam_internal_forces_xz(f_right, qz, x);
        let (_, _, mr_minus) = beam_internal_forces_xz(f_right, qz, x - h);
        let (_, _, mr_plus) = beam_internal_forces_xz(f_right, qz, x + h);
        let dmr_dx = (mr_plus - mr_minus) / (2.0 * h);
        assert!(
            (dmr_dx - v_r).abs() < 1.0e-3,
            "right half dM/dx ({dmr_dx}) must match V(x) ({v_r})"
        );
    }

    // Also verify analytical BeamDiagramSeries obeys the identical sign convention.
    let diagram = BeamDiagramSeries::simply_supported_udl("B1", span_m, 12.0, 0.65, 61);
    let mid_idx = diagram.stations_m.len() / 2;
    assert!(diagram.shear_kn[0] > 0.0);
    assert!(diagram.shear_kn[diagram.shear_kn.len() - 1] < 0.0);
    assert!(diagram.moment_knm[mid_idx] > 0.0);
    for i in 1..(diagram.stations_m.len() - 1) {
        let dx = diagram.stations_m[i + 1] - diagram.stations_m[i - 1];
        let dm_dx = (diagram.moment_knm[i + 1] - diagram.moment_knm[i - 1]) / dx;
        assert!((dm_dx - diagram.shear_kn[i]).abs() < 1.0e-6);
    }

    Ok(())
}

#[test]
fn cantilever_downward_tip_load_hogging_moment_gate() -> Result<(), FemrError> {
    let length_m = 4.0_f64;
    let tip_load_n = 15_000.0_f64;

    let mut model = StructuralModel::new();
    model.add_material(Material::steel_s355(MaterialId(1)))?;
    model.add_section(Section::beam(
        SectionId(1),
        "Rect250x400",
        BeamSection::rectangular(0.25, 0.40)?,
    )?)?;
    model.add_node(Node::with_restraint(
        NodeId(1),
        [0.0, 0.0, 0.0],
        DofMask::fixed(),
    ))?;
    model.add_node(Node::new(NodeId(2), [length_m, 0.0, 0.0]))?;
    model.add_element(Element::new(
        ElementId(1),
        ElementKind::Beam2 {
            nodes: [NodeId(1), NodeId(2)],
            section: SectionId(1),
            material: MaterialId(1),
            ref_vector: None,
            timoshenko: false,
        },
    ))?;

    let mut lc = LoadCase::new(LoadCaseId(1), "TipLoad");
    lc.nodal_loads.push(NodalLoad {
        node: NodeId(2),
        forces_nm: [0.0, 0.0, -tip_load_n, 0.0, 0.0, 0.0],
    });

    let sol = solve_static_cpu(&model, &lc, &SolverConfig::default())?;
    assert!(sol.equilibrium_residual < 1.0e-7);

    let f_end = sol.beam_end_force(ElementId(1))?;
    let (_, v_0, m_0) = beam_internal_forces_xz(f_end, 0.0, 0.0);
    let (_, v_mid, m_mid) = beam_internal_forces_xz(f_end, 0.0, 0.5 * length_m);
    let (_, v_tip, m_tip) = beam_internal_forces_xz(f_end, 0.0, length_m);

    let m_root_expected = -tip_load_n * length_m;
    assert!(
        m_0 < 0.0,
        "cantilever fixed-end hogging moment must be negative"
    );
    assert!((m_0 - m_root_expected).abs() / m_root_expected.abs() < 1.0e-9);
    assert!(m_mid < 0.0);
    assert!((m_mid - 0.5 * m_root_expected).abs() / m_root_expected.abs() < 1.0e-9);
    assert!(m_tip.abs() < 1.0e-6);

    assert!((v_0 - tip_load_n).abs() / tip_load_n < 1.0e-9);
    assert!((v_mid - tip_load_n).abs() / tip_load_n < 1.0e-9);
    assert!((v_tip - tip_load_n).abs() / tip_load_n < 1.0e-9);

    let h = 1.0e-4_f64;
    let (_, _, m_a) = beam_internal_forces_xz(f_end, 0.0, 2.0 - h);
    let (_, _, m_b) = beam_internal_forces_xz(f_end, 0.0, 2.0 + h);
    let dm_dx = (m_b - m_a) / (2.0 * h);
    assert!((dm_dx - v_mid).abs() < 1.0e-3);

    Ok(())
}

#[test]
fn axial_tension_positive_and_compression_negative_gate() -> Result<(), FemrError> {
    let length_m = 3.0_f64;
    let force_n = 250_000.0_f64;
    let sec = BeamSection::rectangular(0.20, 0.20)?;
    let mat = Material::steel_s355(MaterialId(1));

    let mut model = StructuralModel::new();
    model.add_material(mat)?;
    model.add_section(Section::beam(SectionId(1), "TieStrut", sec)?)?;
    model.add_node(Node::with_restraint(
        NodeId(1),
        [0.0, 0.0, 0.0],
        DofMask::fixed(),
    ))?;
    model.add_node(Node::new(NodeId(2), [length_m, 0.0, 0.0]))?;
    model.add_element(Element::new(
        ElementId(1),
        ElementKind::Beam2 {
            nodes: [NodeId(1), NodeId(2)],
            section: SectionId(1),
            material: MaterialId(1),
            ref_vector: None,
            timoshenko: false,
        },
    ))?;

    // Tension (+X pull at free end -> elongation > 0, internal N > 0).
    let mut lc_tension = LoadCase::new(LoadCaseId(1), "AxialTension");
    lc_tension.nodal_loads.push(NodalLoad {
        node: NodeId(2),
        forces_nm: [force_n, 0.0, 0.0, 0.0, 0.0, 0.0],
    });
    let sol_t = solve_static_cpu(&model, &lc_tension, &SolverConfig::default())?;
    let u_t = sol_t.displacement(NodeId(2))?[0];
    let f_t = sol_t.beam_end_force(ElementId(1))?;
    let (n_tension, _, _) = beam_internal_forces_xz(f_t, 0.0, 0.0);
    let expected_du = force_n * length_m / (210.0e9 * sec.area_m2);

    assert!(u_t > 0.0, "axial tension must elongate the bar");
    assert!((u_t - expected_du).abs() / expected_du < 1.0e-9);
    assert!(n_tension > 0.0, "axial tension must be positive (+N > 0)");
    assert!((n_tension - force_n).abs() / force_n < 1.0e-9);
    assert!((f_t[6] - force_n).abs() / force_n < 1.0e-9);

    // Compression (-X push at free end -> shortening < 0, internal N < 0).
    let mut lc_comp = LoadCase::new(LoadCaseId(2), "AxialCompression");
    lc_comp.nodal_loads.push(NodalLoad {
        node: NodeId(2),
        forces_nm: [-force_n, 0.0, 0.0, 0.0, 0.0, 0.0],
    });
    let sol_c = solve_static_cpu(&model, &lc_comp, &SolverConfig::default())?;
    let u_c = sol_c.displacement(NodeId(2))?[0];
    let f_c = sol_c.beam_end_force(ElementId(1))?;
    let (n_compression, _, _) = beam_internal_forces_xz(f_c, 0.0, 0.0);

    assert!(u_c < 0.0, "axial compression must shorten the bar");
    assert!((u_c + expected_du).abs() / expected_du < 1.0e-9);
    assert!(
        n_compression < 0.0,
        "axial compression must be negative (-N < 0)"
    );
    assert!((n_compression + force_n).abs() / force_n < 1.0e-9);
    assert!((f_c[6] + force_n).abs() / force_n < 1.0e-9);

    Ok(())
}
