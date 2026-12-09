# Verification Dossier

Automated engineering verification benchmarks for `aecr` and its underlying solvers (`femr`, `electr`, `mepr`).

## Benchmark Suites

| Suite | Integration Test | Scope | Acceptance Gate |
| --- | --- | --- | --- |
| Structural Benchmarks | `tests/structural_verification_dossier.rs` | 2D/3D frames, MITC4 plates, P-Delta sway, modal eigenvalues, EC2, EC3, ACI 318, BS 8666:2020 | `< 0.5%` relative error vs closed-form / NAFEMS reference |
| Structural Sign Conventions | `tests/structural_sign_conventions.rs` | Sagging `+M`, hogging `-M`, shear `V(0)/V(L)`, `dM/dx = V(x)`, axial `+N/-N` | Exact sign and `< 1e-6` differential equilibrium |
| Report & Template Hygiene | `tests/report_hygiene.rs` | Compliance reports, schedules, BOQ, PDF/A-2b dossiers, BBS, electrical panel schedules | Zero leaked `{placeholder}` tokens |

## Running Verification

Run all verification suites locally:

```bash
cargo nextest run --test structural_verification_dossier --test structural_sign_conventions --test report_hygiene
```

## Documents

- [Structural Verification Benchmarks](structural-benchmarks.md) — analytical formulations, reference equations, mesh discretizations, and acceptance tolerances for every structural benchmark.
