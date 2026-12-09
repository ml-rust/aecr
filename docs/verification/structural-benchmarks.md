# Structural Verification Benchmarks

Every structural solver and design code check in `aecr` is gated by automated benchmarks in `tests/structural_verification_dossier.rs` against closed-form analytical and NAFEMS reference solutions at `< 0.5%` relative error.

## Summary Matrix

| ID | Category | Reference Solution | Element / Pack | Parity Gate |
| --- | --- | --- | --- | --- |
| `STR-01` | 2D Frame (SS UDL) | Euler-Bernoulli $\delta_{\max} = \frac{5 w L^4}{384 E I}$, $\theta_0 = \frac{w L^3}{24 E I}$ | `Beam2` (2 elements) | `< 0.5%` |
| `STR-02` | 2D Frame (Cantilever) | Euler-Bernoulli $\delta_{\text{tip}} = \frac{P L^3}{3 E I}$, $\theta_{\text{tip}} = \frac{P L^2}{2 E I}$ | `Beam2` (1 element) | `< 0.5%` |
| `STR-03` | 3D Portal Frame | Global translational equilibrium $\sum F + \sum R = 0$ | `Beam2` (4 cols, 4 beams) | `< 0.5%`, residual `< 1e-6` |
| `STR-04` | Thin Plate | Kirchhoff Navier $w_{\max} = 0.00406235 \frac{q L^4}{D}$ ($t/L = 1/100$) | `Shell4` MITC4 (`16x16`) | `< 0.5%` |
| `STR-05` | P-Delta Sway | Exact stability magnification $\frac{3(\tan(kL) - kL)}{(kL)^3}$, $P = 0.40 P_{\text{cr}}$ | `Beam2` (8 elements) | `< 0.5%` |
| `STR-06` | Modal Eigenvalues | Cantilever $f_n = \frac{\lambda_n^2}{2\pi L^2}\sqrt{\frac{EI}{\rho A}}$ ($\lambda_1 = 1.8751$, $\lambda_2 = 4.6941$) | `Beam2` (10 elements, consistent mass) | `< 0.5%` |
| `STR-07` | Eurocode 2 (RC) | EN 1992-1-1 rectangular stress-block $A_{s,\text{req}}$ and column $N_{Rd,\max}$ | `eurocode-generic` | `< 0.5%` |
| `STR-08` | Eurocode 3 (Steel) | EN 1993-1-1 Cl. 6.3.1.2 IPE300 Euler $N_{\text{cr}}$ and curve `b` buckling $\chi$ | `eurocode-generic` | `< 0.5%` |
| `STR-09` | ACI 318 (RC) | $1.2D + 1.6L$ ULS combination, $\phi = (0.90, 0.75, 0.65)$, Whitney stress block | `aci-generic` | `< 0.5%` |
| `STR-10` | BS 8666:2020 | Shape 00, 21, 51 cutting lengths, mandrel radii ($2d$ / $3.5d$), unit mass $0.006165 d^2$ | `aecr-cost::rebar` | `< 0.5%` |

## Sign Conventions

Enforced by `tests/structural_sign_conventions.rs`:

- **Bending moment $M(x)$**: sagging (bottom fiber tension) is positive (`+M > 0`); hogging (top fiber tension) is negative (`-M < 0`).
- **Shear force $V(x)$**: downward uniform load on a simply-supported span yields $V(0) = +wL/2$, $V(L) = -wL/2$, and $\frac{dM}{dx} = V(x)$ throughout.
- **Axial force $N(x)$**: tension is positive (`+N > 0`); compression is negative (`-N < 0`).

## Benchmark Details

### 1. 2D/3D Frames (`STR-01` – `STR-03`)

- `STR-01`: 6.0 m simply-supported rectangular steel beam (`250 x 450 mm`, $E = 210\text{ GPa}$) under $w = 15\text{ kN/m}$ downward UDL. Checks midspan vertical deflection, support rotation, and equilibrium residual.
- `STR-02`: 4.0 m fixed cantilever under $P = 20\text{ kN}$ downward tip load. Checks tip deflection, tip rotation, and equilibrium residual.
- `STR-03`: 6.0 m x 5.0 m x 4.0 m 3D portal frame with 4 fixed-base columns and 4 roof beams under combined vertical and biaxial lateral loads. Checks total reaction balance $\sum R_x, \sum R_y, \sum R_z$ and global equilibrium residual.

### 2. Thin Plate Bending (`STR-04`)

- Simply-supported `2.0 m x 2.0 m` square plate ($t = 20\text{ mm}$, $t/L = 1/100$, $E = 210\text{ GPa}$, $\nu = 0.3$) under uniform pressure $q = 1000\text{ Pa}$ discretized on a `16 x 16` MITC4 `Shell4` mesh.
- Compares center deflection against the Kirchhoff Navier series limit $w_{\max} = 0.00406235\,q L^4 / D$ with $D = E t^3 / [12(1 - \nu^2)]$.

### 3. P-Delta Geometric Nonlinearity (`STR-05`)

- 4.0 m fixed-base vertical cantilever (`250 x 250 mm`, 8 `Beam2` elements) subjected to axial compression $P = 0.40 P_{\text{cr}}$ where $P_{\text{cr}} = \pi^2 E I / (4 L^2)$ and lateral tip force $V = 10\text{ kN}$.
- Compares nonlinear-to-linear sway ratio $\delta_{\text{P-}\Delta} / \delta_{\text{lin}}$ against the exact beam-column stability factor $3(\tan(kL) - kL)/(kL)^3$ with $kL = (\pi/2)\sqrt{P / P_{\text{cr}}}$.

### 4. Modal Eigenvalues (`STR-06`)

- 5.0 m fixed cantilever (`150 x 250 mm`, 10 `Beam2` elements, consistent mass matrix, $\rho = 7850\text{ kg/m}^3$, $E = 210\text{ GPa}$).
- Compares extracted fundamental weak-axis, fundamental strong-axis, and second weak-axis natural frequencies against closed-form Euler-Bernoulli eigenvalues.

### 5. Structural Design Code Packs (`STR-07` – `STR-10`)

- **EC2 (`STR-07`)**: `eurocode-generic` ($\gamma_c = 1.5$, $\gamma_s = 1.15$, $\alpha_{cc} = 0.85$, $\lambda = 0.80$) verified for singly reinforced beam $A_{s,\text{req}}$ and column pure axial capacity $N_{Rd,\max}$.
- **EC3 (`STR-08`)**: `eurocode-generic` ($\gamma_{M0} = 1.0$) verified on an IPE300 S355 column ($L = 4.5\text{ m}$) for Euler critical loads $N_{\text{cr},y}, N_{\text{cr},z}$ and Perry-Robertson curve `b` ($\alpha = 0.34$) buckling utilization.
- **ACI 318 (`STR-09`)**: `aci-generic` verified for `1.2D + 1.6L` load factoring, strength reduction factors $\phi = (0.90, 0.75, 0.65)$, and Whitney rectangular stress-block flexural $A_{s,\text{req}}$.
- **BS 8666:2020 (`STR-10`)**: verified for mandrel radii ($2d$ for $d \le 16\text{ mm}$, $3.5d$ for $d > 16\text{ mm}$), cutting lengths for Shapes `00`, `21`, and `51` rounded up to `25 mm`, and nominal unit mass $0.006165\,d^2\text{ kg/m}$.
