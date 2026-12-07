//! Gravity stormwater and sanitary pipe network hydraulics, backwater HGL/EGL, and rule checks.

use std::collections::{HashMap, VecDeque};
use std::f64::consts::PI;

use serde::{Deserialize, Serialize};

use crate::error::CivilError;

const GRAVITY_MS2: f64 = 9.806_65;
const MAX_NORMAL_DEPTH_RATIO: f64 = 0.938;

/// Junction structure (manhole, catch basin, or outfall) in a [`PipeNetwork`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manhole {
    /// Unique structure identifier (e.g. `"MH-1"`).
    pub id: String,
    /// World Easting coordinate in meters (`m`).
    pub x: f64,
    /// World Northing coordinate in meters (`m`).
    pub y: f64,
    /// Finished ground / cover rim elevation in meters (`m`).
    pub rim_elevation_m: f64,
    /// Structure sump / invert elevation in meters (`m`).
    pub invert_elevation_m: f64,
    /// Internal chamber diameter in meters (`m`, strictly positive).
    pub diameter_m: f64,
}

/// Gravity circular conduit connecting two [`Manhole`] structures.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GravityPipe {
    /// Unique pipe identifier (e.g. `"P-1"`).
    pub id: String,
    /// Upstream [`Manhole::id`].
    pub from_manhole: String,
    /// Downstream [`Manhole::id`].
    pub to_manhole: String,
    /// Internal pipe diameter in meters (`m`, strictly positive).
    pub diameter_m: f64,
    /// Manning roughness coefficient `n` (dimensionless, strictly positive, e.g. `0.013` for concrete).
    pub manning_n: f64,
    /// Pipe invert elevation at the upstream manhole in meters (`m`).
    pub upstream_invert_m: f64,
    /// Pipe invert elevation at the downstream manhole in meters (`m`).
    pub downstream_invert_m: f64,
    /// Peak design discharge carried by this pipe in cubic meters per second (`m3/s`, non-negative).
    pub design_flow_m3s: f64,
}

/// Design compliance rules checked against every pipe in a [`PipeNetwork`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PipeCheckRule {
    /// Minimum required soil cover above pipe crown in meters (`m`).
    pub min_cover_m: f64,
    /// Maximum allowable soil cover above pipe crown in meters (`m`).
    pub max_cover_m: f64,
    /// Minimum allowable longitudinal pipe slope `m/m` (e.g. `0.005` for 0.5%).
    pub min_slope: f64,
    /// Maximum allowable longitudinal pipe slope `m/m` (e.g. `0.15` for 15%).
    pub max_slope: f64,
    /// Minimum self-cleansing flow velocity in meters per second (`m/s`).
    pub min_velocity_ms: f64,
    /// Maximum non-scouring flow velocity in meters per second (`m/s`).
    pub max_velocity_ms: f64,
}

impl Default for PipeCheckRule {
    fn default() -> Self {
        Self {
            min_cover_m: 0.9,
            max_cover_m: 6.0,
            min_slope: 0.005,
            max_slope: 0.15,
            min_velocity_ms: 0.6,
            max_velocity_ms: 3.0,
        }
    }
}

/// Specific design or hydraulic rule violation detected on a [`GravityPipe`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PipeViolationKind {
    /// Pipe crown cover depth falls below [`PipeCheckRule::min_cover_m`].
    MinCover {
        /// Minimum computed cover depth along the pipe (`m`).
        actual_m: f64,
        /// Required minimum cover depth (`m`).
        min_m: f64,
    },
    /// Pipe crown cover depth exceeds [`PipeCheckRule::max_cover_m`].
    MaxCover {
        /// Maximum computed cover depth along the pipe (`m`).
        actual_m: f64,
        /// Allowable maximum cover depth (`m`).
        max_m: f64,
    },
    /// Pipe slope falls below [`PipeCheckRule::min_slope`].
    MinSlope {
        /// Actual pipe longitudinal slope (`m/m`).
        actual: f64,
        /// Required minimum slope (`m/m`).
        min: f64,
    },
    /// Pipe slope exceeds [`PipeCheckRule::max_slope`].
    MaxSlope {
        /// Actual pipe longitudinal slope (`m/m`).
        actual: f64,
        /// Allowable maximum slope (`m/m`).
        max: f64,
    },
    /// Flow velocity falls below [`PipeCheckRule::min_velocity_ms`].
    MinVelocity {
        /// Computed flow velocity (`m/s`).
        actual_ms: f64,
        /// Required minimum self-cleansing velocity (`m/s`).
        min_ms: f64,
    },
    /// Flow velocity exceeds [`PipeCheckRule::max_velocity_ms`].
    MaxVelocity {
        /// Computed flow velocity (`m/s`).
        actual_ms: f64,
        /// Allowable maximum velocity (`m/s`).
        max_ms: f64,
    },
    /// Design flow exceeds full-pipe Manning gravity capacity.
    CapacityExceeded {
        /// Design discharge (`m3/s`).
        design_flow_m3s: f64,
        /// Full-pipe Manning capacity (`m3/s`).
        full_capacity_m3s: f64,
    },
    /// Hydraulic Grade Line rises above manhole rim elevation (surface flooding).
    Surcharged {
        /// Computed HGL elevation (`m`).
        hgl_m: f64,
        /// Manhole rim elevation (`m`).
        rim_elevation_m: f64,
    },
}

/// Violation record binding a [`PipeViolationKind`] to a specific [`GravityPipe::id`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PipeViolation {
    /// Identifier of the violating pipe.
    pub pipe_id: String,
    /// Structured violation details.
    pub kind: PipeViolationKind,
}

/// Per-pipe hydraulic and geometric evaluation output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PipeHydraulicResult {
    /// Identifier of the evaluated pipe.
    pub pipe_id: String,
    /// Horizontal center-to-center pipe length in meters (`m`).
    pub length_m: f64,
    /// Longitudinal pipe slope `(upstream_invert - downstream_invert) / length_m`.
    pub slope: f64,
    /// Full-pipe Manning gravity flow capacity (`m3/s`).
    pub full_capacity_m3s: f64,
    /// Full-pipe Manning flow velocity (`m/s`).
    pub full_velocity_ms: f64,
    /// Normal flow depth at `design_flow_m3s` (`m`, capped at `diameter_m` when full/surcharged).
    pub flow_depth_m: f64,
    /// Flow velocity at `design_flow_m3s` (`m/s`).
    pub velocity_ms: f64,
    /// Soil cover above pipe crown at the upstream manhole (`m`).
    pub upstream_cover_m: f64,
    /// Soil cover above pipe crown at the downstream manhole (`m`).
    pub downstream_cover_m: f64,
    /// Minimum soil cover depth along the pipe (`m`).
    pub min_cover_m: f64,
    /// Maximum soil cover depth along the pipe (`m`).
    pub max_cover_m: f64,
    /// Hydraulic Grade Line elevation at the upstream end (`m`).
    pub upstream_hgl_m: f64,
    /// Hydraulic Grade Line elevation at the downstream end (`m`).
    pub downstream_hgl_m: f64,
    /// Energy Grade Line elevation at the upstream end (`m`).
    pub upstream_egl_m: f64,
    /// Energy Grade Line elevation at the downstream end (`m`).
    pub downstream_egl_m: f64,
}

/// Aggregate hydraulic analysis and compliance report for a [`PipeNetwork`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PipeNetworkReport {
    /// Hydraulic results for every pipe in input order.
    pub pipe_results: Vec<PipeHydraulicResult>,
    /// All design and hydraulic rule violations across the network.
    pub violations: Vec<PipeViolation>,
    /// Total network pipe length in meters (`m`).
    pub total_length_m: f64,
    /// `true` when `violations` is empty.
    pub passes_all_checks: bool,
}

/// Directed acyclic gravity pipe network composed of [`Manhole`] nodes and [`GravityPipe`] edges.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PipeNetwork {
    /// Network manholes and outfall structures.
    pub manholes: Vec<Manhole>,
    /// Directed gravity pipes flowing from upstream to downstream manholes.
    pub pipes: Vec<GravityPipe>,
}

impl PipeNetwork {
    /// Constructs and validates a [`PipeNetwork`], verifying unique IDs, valid references,
    /// positive geometric/hydraulic parameters, and acyclic flow topology.
    pub fn new(manholes: Vec<Manhole>, pipes: Vec<GravityPipe>) -> Result<Self, CivilError> {
        if manholes.is_empty() {
            return Err(CivilError::InvalidPipeNetwork(
                "pipe network requires at least one manhole".to_owned(),
            ));
        }

        let mut mh_map: HashMap<&str, &Manhole> = HashMap::with_capacity(manholes.len());
        for mh in &manholes {
            if mh.id.is_empty() {
                return Err(CivilError::InvalidPipeNetwork(
                    "manhole id must not be empty".to_owned(),
                ));
            }
            if !mh.x.is_finite()
                || !mh.y.is_finite()
                || !mh.rim_elevation_m.is_finite()
                || !mh.invert_elevation_m.is_finite()
                || !mh.diameter_m.is_finite()
                || mh.diameter_m <= 0.0
            {
                return Err(CivilError::InvalidPipeNetwork(format!(
                    "manhole '{}' has invalid non-finite or non-positive parameters",
                    mh.id
                )));
            }
            if mh_map.insert(mh.id.as_str(), mh).is_some() {
                return Err(CivilError::InvalidPipeNetwork(format!(
                    "duplicate manhole id '{}'",
                    mh.id
                )));
            }
        }

        let mut pipe_ids: HashMap<&str, usize> = HashMap::with_capacity(pipes.len());
        for (idx, p) in pipes.iter().enumerate() {
            if p.id.is_empty() {
                return Err(CivilError::InvalidPipeNetwork(
                    "pipe id must not be empty".to_owned(),
                ));
            }
            if pipe_ids.insert(p.id.as_str(), idx).is_some() {
                return Err(CivilError::InvalidPipeNetwork(format!(
                    "duplicate pipe id '{}'",
                    p.id
                )));
            }
            if p.from_manhole == p.to_manhole {
                return Err(CivilError::InvalidPipeNetwork(format!(
                    "pipe '{}' cannot connect manhole '{}' to itself",
                    p.id, p.from_manhole
                )));
            }
            let from_mh = mh_map.get(p.from_manhole.as_str()).ok_or_else(|| {
                CivilError::InvalidPipeNetwork(format!(
                    "pipe '{}' references unknown upstream manhole '{}'",
                    p.id, p.from_manhole
                ))
            })?;
            let to_mh = mh_map.get(p.to_manhole.as_str()).ok_or_else(|| {
                CivilError::InvalidPipeNetwork(format!(
                    "pipe '{}' references unknown downstream manhole '{}'",
                    p.id, p.to_manhole
                ))
            })?;
            let length_m = ((to_mh.x - from_mh.x).powi(2) + (to_mh.y - from_mh.y).powi(2)).sqrt();
            if length_m <= 1e-6 {
                return Err(CivilError::InvalidPipeNetwork(format!(
                    "pipe '{}' has zero horizontal length between '{}' and '{}'",
                    p.id, p.from_manhole, p.to_manhole
                )));
            }
            if !p.diameter_m.is_finite()
                || p.diameter_m <= 0.0
                || !p.manning_n.is_finite()
                || p.manning_n <= 0.0
                || !p.upstream_invert_m.is_finite()
                || !p.downstream_invert_m.is_finite()
                || !p.design_flow_m3s.is_finite()
                || p.design_flow_m3s < 0.0
            {
                return Err(CivilError::InvalidPipeNetwork(format!(
                    "pipe '{}' has invalid diameter, manning_n, invert, or design_flow_m3s",
                    p.id
                )));
            }
        }

        // Validate DAG (acyclic gravity network).
        let _ = topological_pipe_order(&manholes, &pipes)?;

        Ok(Self { manholes, pipes })
    }

    /// Runs full Manning capacity, partially-full normal depth, backwater HGL/EGL profile,
    /// and [`PipeCheckRule`] compliance checks across the entire network.
    ///
    /// `outfall_tailwater_m` optionally specifies a fixed tailwater elevation at outfall manholes.
    pub fn analyze(
        &self,
        rules: &PipeCheckRule,
        outfall_tailwater_m: Option<f64>,
    ) -> Result<PipeNetworkReport, CivilError> {
        validate_rules(rules)?;
        if let Some(tw) = outfall_tailwater_m
            && !tw.is_finite()
        {
            return Err(CivilError::InvalidPipeNetwork(
                "outfall_tailwater_m must be finite".to_owned(),
            ));
        }

        let mh_map: HashMap<&str, &Manhole> = self
            .manholes
            .iter()
            .map(|mh| (mh.id.as_str(), mh))
            .collect();
        let topo_pipes = topological_pipe_order(&self.manholes, &self.pipes)?;

        // Backwater step proceeds downstream -> upstream (reverse topological order).
        let mut manhole_hgl: HashMap<&str, f64> = HashMap::with_capacity(self.manholes.len());
        if let Some(tw) = outfall_tailwater_m {
            let mut has_outgoing: HashMap<&str, bool> = HashMap::with_capacity(self.manholes.len());
            for p in &self.pipes {
                has_outgoing.insert(p.from_manhole.as_str(), true);
            }
            for mh in &self.manholes {
                if !has_outgoing.contains_key(mh.id.as_str()) {
                    manhole_hgl.insert(mh.id.as_str(), tw);
                }
            }
        }

        let mut results_opt: Vec<Option<PipeHydraulicResult>> = vec![None; self.pipes.len()];
        let mut violations: Vec<PipeViolation> = Vec::new();
        let mut total_length_m = 0.0;

        for &pipe_idx in topo_pipes.iter().rev() {
            let pipe = &self.pipes[pipe_idx];
            let from_mh = mh_map.get(pipe.from_manhole.as_str()).ok_or_else(|| {
                CivilError::InvalidPipeNetwork(format!(
                    "unknown upstream manhole '{}'",
                    pipe.from_manhole
                ))
            })?;
            let to_mh = mh_map.get(pipe.to_manhole.as_str()).ok_or_else(|| {
                CivilError::InvalidPipeNetwork(format!(
                    "unknown downstream manhole '{}'",
                    pipe.to_manhole
                ))
            })?;

            let length_m = ((to_mh.x - from_mh.x).powi(2) + (to_mh.y - from_mh.y).powi(2)).sqrt();
            total_length_m += length_m;

            let slope = (pipe.upstream_invert_m - pipe.downstream_invert_m) / length_m;
            let a_full = 0.25 * PI * pipe.diameter_m * pipe.diameter_m;
            let r_full = 0.25 * pipe.diameter_m;
            let k_full = (1.0 / pipe.manning_n) * a_full * r_full.powf(2.0 / 3.0);
            let full_capacity_m3s = if slope > 0.0 {
                k_full * slope.sqrt()
            } else {
                0.0
            };
            let full_velocity_ms = full_capacity_m3s / a_full;

            let (flow_depth_m, velocity_ms, k_flow) = solve_circular_normal_flow(
                pipe.diameter_m,
                pipe.manning_n,
                slope,
                pipe.design_flow_m3s,
                full_capacity_m3s,
                a_full,
                k_full,
            );

            // Backwater step from downstream manhole HGL to upstream end.
            let dn_boundary_hgl = manhole_hgl
                .get(pipe.to_manhole.as_str())
                .copied()
                .unwrap_or(f64::NEG_INFINITY);
            let downstream_hgl_m = dn_boundary_hgl.max(pipe.downstream_invert_m + flow_depth_m);

            let is_surcharged_dn =
                downstream_hgl_m >= pipe.downstream_invert_m + pipe.diameter_m - 1e-9;
            let sf = if pipe.design_flow_m3s <= 0.0 {
                0.0
            } else if is_surcharged_dn || pipe.design_flow_m3s >= full_capacity_m3s {
                (pipe.design_flow_m3s / k_full).powi(2)
            } else if k_flow > 1e-15 {
                (pipe.design_flow_m3s / k_flow).powi(2)
            } else {
                slope.max(0.0)
            };

            let upstream_hgl_m =
                (downstream_hgl_m + sf * length_m).max(pipe.upstream_invert_m + flow_depth_m);
            let velocity_head_m = velocity_ms * velocity_ms / (2.0 * GRAVITY_MS2);
            let downstream_egl_m = downstream_hgl_m + velocity_head_m;
            let upstream_egl_m = upstream_hgl_m + velocity_head_m;

            let entry = manhole_hgl
                .entry(pipe.from_manhole.as_str())
                .or_insert(f64::NEG_INFINITY);
            if upstream_hgl_m > *entry {
                *entry = upstream_hgl_m;
            }

            let upstream_cover_m =
                from_mh.rim_elevation_m - (pipe.upstream_invert_m + pipe.diameter_m);
            let downstream_cover_m =
                to_mh.rim_elevation_m - (pipe.downstream_invert_m + pipe.diameter_m);
            let min_cover_m = upstream_cover_m.min(downstream_cover_m);
            let max_cover_m = upstream_cover_m.max(downstream_cover_m);

            // Check compliance rules.
            if min_cover_m < rules.min_cover_m - 1e-9 {
                violations.push(PipeViolation {
                    pipe_id: pipe.id.clone(),
                    kind: PipeViolationKind::MinCover {
                        actual_m: min_cover_m,
                        min_m: rules.min_cover_m,
                    },
                });
            }
            if max_cover_m > rules.max_cover_m + 1e-9 {
                violations.push(PipeViolation {
                    pipe_id: pipe.id.clone(),
                    kind: PipeViolationKind::MaxCover {
                        actual_m: max_cover_m,
                        max_m: rules.max_cover_m,
                    },
                });
            }
            if slope < rules.min_slope - 1e-9 {
                violations.push(PipeViolation {
                    pipe_id: pipe.id.clone(),
                    kind: PipeViolationKind::MinSlope {
                        actual: slope,
                        min: rules.min_slope,
                    },
                });
            }
            if slope > rules.max_slope + 1e-9 {
                violations.push(PipeViolation {
                    pipe_id: pipe.id.clone(),
                    kind: PipeViolationKind::MaxSlope {
                        actual: slope,
                        max: rules.max_slope,
                    },
                });
            }
            if pipe.design_flow_m3s > 0.0 && velocity_ms < rules.min_velocity_ms - 1e-9 {
                violations.push(PipeViolation {
                    pipe_id: pipe.id.clone(),
                    kind: PipeViolationKind::MinVelocity {
                        actual_ms: velocity_ms,
                        min_ms: rules.min_velocity_ms,
                    },
                });
            }
            if velocity_ms > rules.max_velocity_ms + 1e-9 {
                violations.push(PipeViolation {
                    pipe_id: pipe.id.clone(),
                    kind: PipeViolationKind::MaxVelocity {
                        actual_ms: velocity_ms,
                        max_ms: rules.max_velocity_ms,
                    },
                });
            }
            if pipe.design_flow_m3s > full_capacity_m3s + 1e-12 {
                violations.push(PipeViolation {
                    pipe_id: pipe.id.clone(),
                    kind: PipeViolationKind::CapacityExceeded {
                        design_flow_m3s: pipe.design_flow_m3s,
                        full_capacity_m3s,
                    },
                });
            }
            if upstream_hgl_m > from_mh.rim_elevation_m + 1e-9 {
                violations.push(PipeViolation {
                    pipe_id: pipe.id.clone(),
                    kind: PipeViolationKind::Surcharged {
                        hgl_m: upstream_hgl_m,
                        rim_elevation_m: from_mh.rim_elevation_m,
                    },
                });
            }
            if downstream_hgl_m > to_mh.rim_elevation_m + 1e-9 {
                violations.push(PipeViolation {
                    pipe_id: pipe.id.clone(),
                    kind: PipeViolationKind::Surcharged {
                        hgl_m: downstream_hgl_m,
                        rim_elevation_m: to_mh.rim_elevation_m,
                    },
                });
            }

            results_opt[pipe_idx] = Some(PipeHydraulicResult {
                pipe_id: pipe.id.clone(),
                length_m,
                slope,
                full_capacity_m3s,
                full_velocity_ms,
                flow_depth_m,
                velocity_ms,
                upstream_cover_m,
                downstream_cover_m,
                min_cover_m,
                max_cover_m,
                upstream_hgl_m,
                downstream_hgl_m,
                upstream_egl_m,
                downstream_egl_m,
            });
        }

        let pipe_results: Vec<PipeHydraulicResult> = results_opt
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| {
                CivilError::InvalidPipeNetwork(
                    "internal error: missing hydraulic result for one or more pipes".to_owned(),
                )
            })?;
        let passes_all_checks = violations.is_empty();

        Ok(PipeNetworkReport {
            pipe_results,
            violations,
            total_length_m,
            passes_all_checks,
        })
    }
}

fn validate_rules(rules: &PipeCheckRule) -> Result<(), CivilError> {
    if !rules.min_cover_m.is_finite()
        || !rules.max_cover_m.is_finite()
        || rules.min_cover_m < 0.0
        || rules.max_cover_m < rules.min_cover_m
        || !rules.min_slope.is_finite()
        || !rules.max_slope.is_finite()
        || rules.min_slope < 0.0
        || rules.max_slope < rules.min_slope
        || !rules.min_velocity_ms.is_finite()
        || !rules.max_velocity_ms.is_finite()
        || rules.min_velocity_ms < 0.0
        || rules.max_velocity_ms < rules.min_velocity_ms
    {
        return Err(CivilError::InvalidPipeNetwork(
            "invalid PipeCheckRule bounds".to_owned(),
        ));
    }
    Ok(())
}

/// Returns pipe indices in upstream-to-downstream topological order (Kahn's algorithm).
pub(crate) fn topological_pipe_order(
    manholes: &[Manhole],
    pipes: &[GravityPipe],
) -> Result<Vec<usize>, CivilError> {
    let mut indegree: HashMap<&str, usize> =
        manholes.iter().map(|m| (m.id.as_str(), 0usize)).collect();
    let mut outgoing: HashMap<&str, Vec<usize>> = HashMap::with_capacity(manholes.len());

    for (idx, p) in pipes.iter().enumerate() {
        outgoing
            .entry(p.from_manhole.as_str())
            .or_default()
            .push(idx);
        if let Some(deg) = indegree.get_mut(p.to_manhole.as_str()) {
            *deg += 1;
        }
    }

    let mut queue: VecDeque<&str> = indegree
        .iter()
        .filter_map(|(&id, &deg)| if deg == 0 { Some(id) } else { None })
        .collect();

    let mut ordered_pipes = Vec::with_capacity(pipes.len());
    let mut visited_nodes = 0usize;

    while let Some(node) = queue.pop_front() {
        visited_nodes += 1;
        if let Some(edges) = outgoing.get(node) {
            for &pipe_idx in edges {
                ordered_pipes.push(pipe_idx);
                let next_id = pipes[pipe_idx].to_manhole.as_str();
                if let Some(deg) = indegree.get_mut(next_id) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        queue.push_back(next_id);
                    }
                }
            }
        }
    }

    if visited_nodes != manholes.len() || ordered_pipes.len() != pipes.len() {
        return Err(CivilError::InvalidPipeNetwork(
            "gravity pipe network contains a cycle".to_owned(),
        ));
    }

    Ok(ordered_pipes)
}

/// Returns `(flow_area_m2, hydraulic_radius_m)` for a circular pipe of `diameter_m` at `depth_m`.
pub(crate) fn circular_flow_geometry(diameter_m: f64, depth_m: f64) -> (f64, f64) {
    let r = 0.5 * diameter_m;
    if depth_m <= 0.0 || diameter_m <= 0.0 {
        return (0.0, 0.0);
    }
    if depth_m >= diameter_m {
        let a = PI * r * r;
        return (a, 0.5 * r);
    }
    let cos_half = ((r - depth_m) / r).clamp(-1.0, 1.0);
    let theta = 2.0 * cos_half.acos();
    let area = 0.5 * r * r * (theta - theta.sin());
    let wetted_p = r * theta;
    if wetted_p <= 1e-15 {
        return (0.0, 0.0);
    }
    (area, area / wetted_p)
}

fn circular_conveyance(diameter_m: f64, manning_n: f64, depth_m: f64) -> (f64, f64) {
    let (area, rh) = circular_flow_geometry(diameter_m, depth_m);
    if area <= 0.0 || rh <= 0.0 {
        return (0.0, 0.0);
    }
    let k = (1.0 / manning_n) * area * rh.powf(2.0 / 3.0);
    (area, k)
}

fn solve_circular_normal_flow(
    diameter_m: f64,
    manning_n: f64,
    slope: f64,
    design_flow_m3s: f64,
    full_capacity_m3s: f64,
    a_full: f64,
    k_full: f64,
) -> (f64, f64, f64) {
    if design_flow_m3s <= 0.0 {
        return (0.0, 0.0, 0.0);
    }
    if slope <= 0.0 || design_flow_m3s >= full_capacity_m3s {
        return (diameter_m, design_flow_m3s / a_full, k_full);
    }

    let sqrt_s = slope.sqrt();
    let mut lo = 0.0;
    let mut hi = MAX_NORMAL_DEPTH_RATIO * diameter_m;
    for _ in 0..50 {
        let mid = 0.5 * (lo + hi);
        let (_a, k) = circular_conveyance(diameter_m, manning_n, mid);
        let q = k * sqrt_s;
        if q < design_flow_m3s {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let y_n = 0.5 * (lo + hi);
    let (area, k) = circular_conveyance(diameter_m, manning_n, y_n);
    let vel = if area > 1e-15 {
        design_flow_m3s / area
    } else {
        0.0
    };
    (y_n, vel, k)
}

#[cfg(test)]
mod tests {
    use std::f64::consts::PI;

    use super::{GravityPipe, Manhole, PipeCheckRule, PipeNetwork, PipeViolationKind};
    use crate::error::CivilError;

    #[test]
    fn gravity_pipe_network_computes_manning_capacity_hgl_egl_and_passes_rules()
    -> Result<(), CivilError> {
        // Two-pipe trunk sewer: MH-1 -> MH-2 -> OUTFALL (50 m each, 1.0% slope, D = 0.60 m, n = 0.013).
        let manholes = vec![
            Manhole {
                id: "MH-1".to_owned(),
                x: 0.0,
                y: 0.0,
                rim_elevation_m: 15.0,
                invert_elevation_m: 12.0,
                diameter_m: 1.2,
            },
            Manhole {
                id: "MH-2".to_owned(),
                x: 50.0,
                y: 0.0,
                rim_elevation_m: 14.5,
                invert_elevation_m: 11.5,
                diameter_m: 1.2,
            },
            Manhole {
                id: "OUT".to_owned(),
                x: 100.0,
                y: 0.0,
                rim_elevation_m: 14.0,
                invert_elevation_m: 11.0,
                diameter_m: 1.5,
            },
        ];
        let pipes = vec![
            GravityPipe {
                id: "P-1".to_owned(),
                from_manhole: "MH-1".to_owned(),
                to_manhole: "MH-2".to_owned(),
                diameter_m: 0.60,
                manning_n: 0.013,
                upstream_invert_m: 12.0,
                downstream_invert_m: 11.5,
                design_flow_m3s: 0.18,
            },
            GravityPipe {
                id: "P-2".to_owned(),
                from_manhole: "MH-2".to_owned(),
                to_manhole: "OUT".to_owned(),
                diameter_m: 0.60,
                manning_n: 0.013,
                upstream_invert_m: 11.5,
                downstream_invert_m: 11.0,
                design_flow_m3s: 0.30,
            },
        ];

        let net = PipeNetwork::new(manholes, pipes)?;
        let report = net.analyze(&PipeCheckRule::default(), Some(11.35))?;

        assert!(
            report.passes_all_checks,
            "unexpected violations: {:?}",
            report.violations
        );
        assert!((report.total_length_m - 100.0).abs() < 1e-9);
        assert_eq!(report.pipe_results.len(), 2);

        // Analytical full-pipe Manning capacity for D=0.6m, n=0.013, S=0.01:
        let a_full = 0.25 * PI * 0.60 * 0.60;
        let r_full = 0.15_f64;
        let q_expected = (1.0 / 0.013) * a_full * r_full.powf(2.0 / 3.0) * 0.01_f64.sqrt();
        let p1 = &report.pipe_results[0];
        let p2 = &report.pipe_results[1];

        assert!((p1.slope - 0.01).abs() < 1e-12);
        assert!((p1.full_capacity_m3s - q_expected).abs() < 1e-9);
        assert!(p1.upstream_egl_m > p1.upstream_hgl_m);
        assert!(p1.upstream_hgl_m > p1.downstream_hgl_m);
        assert!(p1.downstream_hgl_m >= p2.upstream_hgl_m - 1e-9);
        assert!((p1.upstream_cover_m - 2.4).abs() < 1e-9);
        Ok(())
    }

    #[test]
    fn pipe_network_detects_cover_slope_velocity_capacity_and_surcharge_violations()
    -> Result<(), CivilError> {
        let manholes = vec![
            Manhole {
                id: "MH-A".to_owned(),
                x: 0.0,
                y: 0.0,
                rim_elevation_m: 10.7, // shallow cover: 10.7 - (10.0 + 0.3) = 0.4 m < 0.9 m
                invert_elevation_m: 10.0,
                diameter_m: 1.0,
            },
            Manhole {
                id: "MH-B".to_owned(),
                x: 100.0,
                y: 0.0,
                rim_elevation_m: 10.6,
                invert_elevation_m: 9.9, // slope = 0.001 < 0.005
                diameter_m: 1.0,
            },
        ];
        let pipes = vec![GravityPipe {
            id: "P-BAD".to_owned(),
            from_manhole: "MH-A".to_owned(),
            to_manhole: "MH-B".to_owned(),
            diameter_m: 0.30,
            manning_n: 0.013,
            upstream_invert_m: 10.0,
            downstream_invert_m: 9.9,
            design_flow_m3s: 0.15, // exceeds D=0.3m capacity at 0.1% slope
        }];

        let net = PipeNetwork::new(manholes, pipes)?;
        let report = net.analyze(&PipeCheckRule::default(), Some(10.5))?;
        assert!(!report.passes_all_checks);
        assert!(
            report
                .violations
                .iter()
                .any(|v| matches!(v.kind, PipeViolationKind::MinCover { .. }))
        );
        assert!(
            report
                .violations
                .iter()
                .any(|v| matches!(v.kind, PipeViolationKind::MinSlope { .. }))
        );
        assert!(
            report
                .violations
                .iter()
                .any(|v| matches!(v.kind, PipeViolationKind::CapacityExceeded { .. }))
        );
        assert!(
            report
                .violations
                .iter()
                .any(|v| matches!(v.kind, PipeViolationKind::Surcharged { .. }))
        );
        Ok(())
    }

    #[test]
    fn pipe_network_rejects_cycles() {
        let manholes = vec![
            Manhole {
                id: "A".to_owned(),
                x: 0.0,
                y: 0.0,
                rim_elevation_m: 10.0,
                invert_elevation_m: 8.0,
                diameter_m: 1.2,
            },
            Manhole {
                id: "B".to_owned(),
                x: 10.0,
                y: 0.0,
                rim_elevation_m: 10.0,
                invert_elevation_m: 7.9,
                diameter_m: 1.2,
            },
        ];
        let pipes = vec![
            GravityPipe {
                id: "P1".to_owned(),
                from_manhole: "A".to_owned(),
                to_manhole: "B".to_owned(),
                diameter_m: 0.3,
                manning_n: 0.013,
                upstream_invert_m: 8.0,
                downstream_invert_m: 7.9,
                design_flow_m3s: 0.02,
            },
            GravityPipe {
                id: "P2".to_owned(),
                from_manhole: "B".to_owned(),
                to_manhole: "A".to_owned(),
                diameter_m: 0.3,
                manning_n: 0.013,
                upstream_invert_m: 7.9,
                downstream_invert_m: 7.8,
                design_flow_m3s: 0.02,
            },
        ];
        assert!(PipeNetwork::new(manholes, pipes).is_err());
    }
}
