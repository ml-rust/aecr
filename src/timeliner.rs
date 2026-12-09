//! 4D/5D construction simulation engine (CPM scheduling, Earned Value Management, Monte Carlo
//! schedule risk analysis, MS Project XML / Primavera XER / CSV import, BIM auto-attach rules,
//! 4D timeline state evaluation, and 5D cash-flow S-curves).

use std::collections::{BTreeMap, BTreeSet};

use aecr_pig::{ElementGuid, NodeKind};
#[cfg(feature = "rayon")]
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::coordination::{DisciplineTag, LinkedElement, LinkedModel};
use crate::xml::{XmlElem, parse_xml_document};

const DEFAULT_HOURS_PER_DAY: f64 = 8.0;
const DEFAULT_MINUTES_PER_DAY: f64 = 480.0;
const CRITICAL_FLOAT_TOL_DAYS: f64 = 1e-6;

/// Errors returned by 4D/5D schedule parsing, CPM topological solving, and validation.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TimeLinerError {
    /// Task dependency graph contains a cycle involving one or more task identifiers.
    #[error("cyclic dependency detected in schedule involving tasks: {cycle_tasks:?}")]
    CyclicDependency {
        /// Task identifiers remaining in or blocked by dependency cycles.
        cycle_tasks: Vec<String>,
    },

    /// Task references a predecessor identifier not present in the schedule.
    #[error("unknown predecessor '{predecessor_id}' referenced by task '{task_id}'")]
    UnknownPredecessor {
        /// Successor task identifier holding the invalid dependency.
        task_id: String,
        /// Missing predecessor identifier.
        predecessor_id: String,
    },

    /// Duplicate task identifier encountered in schedule input.
    #[error("duplicate task id '{0}'")]
    DuplicateTaskId(String),

    /// Malformed CSV, MS Project XML, Primavera P6 XER, or non-finite task parameters.
    #[error("invalid schedule input: {0}")]
    InvalidInput(String),
}

/// Construction activity lifecycle classification.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub enum TaskKind {
    /// Permanent building or civil work erected during the task window.
    #[default]
    Construct,
    /// Demolition or stripping of existing/earlier elements during the task window.
    Demolish,
    /// Temporary works (formwork, shoring, hoardings) erected during the task and removed after.
    Temporary,
}

/// Precedence relationship between a predecessor task and its successor.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub enum DependencyKind {
    /// Finish-to-Start: successor starts after predecessor finishes plus lag.
    #[default]
    FS,
    /// Start-to-Start: successor starts after predecessor starts plus lag.
    SS,
    /// Finish-to-Finish: successor finishes after predecessor finishes plus lag.
    FF,
    /// Start-to-Finish: successor finishes after predecessor starts plus lag.
    SF,
}

/// Directed precedence link from a predecessor task to the owning task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskDependency {
    /// Identifier of the predecessor [`ScheduleTask`].
    pub predecessor_id: String,
    /// Logical relationship type (`FS`, `SS`, `FF`, `SF`).
    #[serde(default)]
    pub kind: DependencyKind,
    /// Lead (negative) or lag (positive) duration offset in working days.
    #[serde(default)]
    pub lag_days: f64,
}

/// Single construction activity in a [`TimeLinerSchedule`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduleTask {
    /// Unique activity identifier (for example, `"A1000"` or `"1"`).
    pub id: String,
    /// Work Breakdown Structure code (for example, `"1.2.1"`).
    #[serde(default)]
    pub wbs: String,
    /// Human-readable activity description.
    pub name: String,
    /// Planned activity duration in days (`>= 0.0`).
    pub duration_days: f64,
    /// Planned start day relative to project start day `0.0`.
    #[serde(default)]
    pub planned_start_day: f64,
    /// Planned finish day relative to project start day `0.0`.
    #[serde(default)]
    pub planned_end_day: f64,
    /// Predecessor logic links constraining this task.
    #[serde(default)]
    pub dependencies: Vec<TaskDependency>,
    /// Construction activity classification (`Construct`, `Demolish`, `Temporary`).
    #[serde(default)]
    pub task_kind: TaskKind,
    /// Total planned cost budgeted for this task.
    #[serde(default)]
    pub planned_cost: f64,
    /// IFC GlobalIds of BIM elements linked to this task.
    #[serde(default)]
    pub attached_guids: Vec<ElementGuid>,
    /// Optional auto-attach pattern (populated from CSV `rule_match` or set directly).
    #[serde(default)]
    pub rule_match: Option<String>,
}

impl Default for ScheduleTask {
    fn default() -> Self {
        Self {
            id: String::new(),
            wbs: String::new(),
            name: String::new(),
            duration_days: 0.0,
            planned_start_day: 0.0,
            planned_end_day: 0.0,
            dependencies: Vec::new(),
            task_kind: TaskKind::Construct,
            planned_cost: 0.0,
            attached_guids: Vec::new(),
            rule_match: None,
        }
    }
}

/// Computed Critical Path Method schedule metrics for a single task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CpmTaskResult {
    /// Task identifier.
    pub id: String,
    /// Earliest possible start day from the forward pass.
    pub early_start: f64,
    /// Earliest possible finish day from the forward pass.
    pub early_finish: f64,
    /// Latest allowable start day without delaying project completion.
    pub late_start: f64,
    /// Latest allowable finish day without delaying project completion.
    pub late_finish: f64,
    /// Total schedule float (`late_start - early_start`) in days.
    pub total_float: f64,
    /// `true` when `|total_float| <= 1e-6` days.
    pub is_critical: bool,
}

/// Complete Critical Path Method output produced by [`TimeLinerSchedule::solve_cpm`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CpmScheduleResult {
    /// Total project duration in days (`max(early_finish)`).
    pub project_duration_days: f64,
    /// Deterministic Kahn topological ordering of task identifiers.
    pub topological_order: Vec<String>,
    /// Ordered identifiers of critical-path activities (`is_critical == true`).
    pub critical_path: Vec<String>,
    /// Per-task CPM timing and float metrics keyed by task identifier.
    pub tasks: BTreeMap<String, CpmTaskResult>,
}

/// Rule linking BIM elements from [`LinkedModel`]s to tasks in a [`TimeLinerSchedule`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AutoAttachRule {
    /// Optional exact target task identifier (`None` applies to tasks matched by `task_name_contains`).
    #[serde(default)]
    pub task_id: Option<String>,
    /// Optional case-insensitive substring matched against task name or `rule_match`.
    #[serde(default)]
    pub task_name_contains: Option<String>,
    /// Optional discipline filter matched against [`LinkedModel::discipline`].
    #[serde(default)]
    pub discipline: Option<DisciplineTag>,
    /// Optional case-insensitive storey/level filter matched against [`LinkedElement::level`].
    #[serde(default)]
    pub level: Option<String>,
    /// Optional case-insensitive category filter matched against element category or `NodeKind`.
    #[serde(default)]
    pub category: Option<String>,
    /// Optional case-insensitive substring filter matched against [`LinkedElement::name`].
    #[serde(default)]
    pub name_contains: Option<String>,
}

/// Simulated visual and construction state of a BIM element at a given simulation day.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ElementTimelineState {
    /// Element has not yet started construction (or temporary work has not been erected).
    Hidden,
    /// Element is actively under construction (or temporary work is erected on site).
    Constructing {
        /// Normalized progress within `[0.0, 1.0]`.
        progress: f64,
    },
    /// Element construction is complete and the element stands in place.
    Built,
    /// Element is actively undergoing demolition.
    Demolishing {
        /// Normalized demolition progress within `[0.0, 1.0]`.
        progress: f64,
    },
    /// Element has been demolished (or temporary work has been dismantled).
    Demolished,
}

/// Evaluated 4D/5D simulation snapshot at a single day.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimeLinerFrame {
    /// Simulation day at which the frame was evaluated.
    pub day: f64,
    /// Per-element timeline state keyed by [`ElementGuid`].
    pub element_states: BTreeMap<ElementGuid, ElementTimelineState>,
    /// Ordered identifiers of tasks actively executing at `day`.
    pub active_task_ids: Vec<String>,
    /// Cumulative planned cost accrued from project start up to `day`.
    pub cumulative_cost: f64,
}

/// Single sampled period point on a 5D cash-flow S-curve.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SCurvePoint {
    /// Day index at the end of this sampling step.
    pub day: f64,
    /// Incremental cost accrued during this step (`cumulative_cost - prev_cumulative_cost`).
    pub period_cost: f64,
    /// Cumulative planned cost accrued up to `day`.
    pub cumulative_cost: f64,
    /// Cumulative completion percentage of total planned cost (`0.0..=100.0`).
    pub percent_complete: f64,
}

/// Reported execution progress and actual cost incurred for a single schedule task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskProgressRecord {
    /// Identifier of the [`ScheduleTask`] this progress record applies to.
    pub task_id: String,
    /// Reported physical completion percentage within `0.0..=100.0`.
    pub percent_complete: f64,
    /// Actual cost incurred to date (`>= 0.0`).
    pub actual_cost: f64,
}

/// Earned Value Management (EVM) performance snapshot evaluated at a given status day.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EvmSnapshot {
    /// Status date in project days at which Planned Value (PV) was evaluated.
    pub status_day: f64,
    /// Budget at Completion: total planned cost summed across all schedule tasks.
    pub bac: f64,
    /// Planned Value (BCWS): cumulative planned cost accrued up to `status_day`.
    pub pv: f64,
    /// Earned Value (BCWP): sum of `planned_cost * (percent_complete / 100.0)`.
    pub ev: f64,
    /// Actual Cost (ACWP): total actual cost incurred across reported tasks.
    pub ac: f64,
    /// Schedule Variance (`EV - PV`).
    pub sv: f64,
    /// Cost Variance (`EV - AC`).
    pub cv: f64,
    /// Schedule Performance Index (`EV / PV`, or `1.0` when `PV == 0.0`).
    pub spi: f64,
    /// Cost Performance Index (`EV / AC`, or `1.0` when `AC == 0.0`).
    pub cpi: f64,
    /// Estimate at Completion (`BAC / CPI` when `CPI > 0.0`, else `AC + (BAC - EV)`).
    pub eac: f64,
    /// Estimate to Complete (`EAC - AC`).
    pub etc: f64,
    /// Variance at Completion (`BAC - EAC`).
    pub vac: f64,
}

/// Probability distribution modeling task duration uncertainty in Monte Carlo simulation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum DurationDistribution {
    /// Deterministic fixed duration equal to the task's planned `duration_days`.
    Fixed,
    /// Three-point triangular distribution over `[min_days, max_days]` with peak at `mode_days`.
    Triangular {
        /// Optimistic minimum duration in days (`>= 0.0`).
        min_days: f64,
        /// Most-likely modal duration in days (`min_days <= mode_days <= max_days`).
        mode_days: f64,
        /// Pessimistic maximum duration in days (`>= mode_days`).
        max_days: f64,
    },
    /// Modified PERT (Beta-PERT) distribution over `[min_days, max_days]` with mode `mode_days`
    /// and peakedness weight `lambda` (standard PERT uses `lambda = 4.0`).
    Pert {
        /// Optimistic minimum duration in days (`>= 0.0`).
        min_days: f64,
        /// Most-likely modal duration in days (`min_days <= mode_days <= max_days`).
        mode_days: f64,
        /// Pessimistic maximum duration in days (`>= mode_days`).
        max_days: f64,
        /// PERT peakedness parameter (`> 0.0`, typically `4.0`).
        lambda: f64,
    },
}

/// Configuration for [`TimeLinerSchedule::simulate_monte_carlo`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonteCarloConfig {
    /// Deterministic 64-bit PRNG seed.
    pub seed: u64,
    /// Number of independent simulation trials (`>= 1`).
    pub trials: usize,
    /// Optional per-task duration distributions keyed by task identifier.
    #[serde(default)]
    pub task_distributions: BTreeMap<String, DurationDistribution>,
    /// Fallback relative triangular spread `(min = d*(1-s), mode = d, max = d*(1+s))` for tasks
    /// absent from `task_distributions` (`0.0` means fixed duration; must lie in `0.0..=1.0`).
    #[serde(default)]
    pub default_relative_spread: f64,
}

impl Default for MonteCarloConfig {
    fn default() -> Self {
        Self {
            seed: 42,
            trials: 1_000,
            task_distributions: BTreeMap::new(),
            default_relative_spread: 0.0,
        }
    }
}

/// Tornado sensitivity metrics quantifying a task's correlation with total project duration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskSensitivity {
    /// Task identifier.
    pub task_id: String,
    /// Human-readable task name.
    pub task_name: String,
    /// Spearman rank correlation coefficient between sampled task duration and project duration.
    pub spearman_rank_corr: f64,
    /// Pearson linear correlation coefficient between sampled task duration and project duration.
    pub pearson_corr: f64,
    /// Absolute Spearman rank correlation (`|spearman_rank_corr|`) used for tornado ranking.
    pub abs_rank_corr: f64,
}

/// Statistical summary and sensitivity ranking from [`TimeLinerSchedule::simulate_monte_carlo`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonteCarloResult {
    /// Number of simulated trials executed.
    pub trials: usize,
    /// Deterministic PRNG seed used for this simulation.
    pub seed: u64,
    /// Deterministic baseline CPM project duration in days.
    pub deterministic_duration_days: f64,
    /// Sample mean of simulated project durations in days.
    pub mean_duration_days: f64,
    /// Sample standard deviation of simulated project durations in days.
    pub std_dev_days: f64,
    /// Minimum simulated project duration in days.
    pub min_duration_days: f64,
    /// Maximum simulated project duration in days.
    pub max_duration_days: f64,
    /// 50th percentile (median) simulated project duration in days.
    pub p50_days: f64,
    /// 80th percentile simulated project duration in days.
    pub p80_days: f64,
    /// 95th percentile simulated project duration in days.
    pub p95_days: f64,
    /// Criticality index (`0.0..=1.0`) per task ID: fraction of trials where the task was critical.
    pub critical_frequency: BTreeMap<String, f64>,
    /// Tasks sorted descending by `abs_rank_corr` (tie-broken ascending by `task_id`).
    pub tornado_sensitivity: Vec<TaskSensitivity>,
}

/// 4D/5D construction schedule holding tasks, precedence links, element attachments, and cost.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TimeLinerSchedule {
    /// Human-readable schedule title.
    pub name: String,
    /// Ordered tasks in the construction schedule.
    pub tasks: Vec<ScheduleTask>,
}

impl TimeLinerSchedule {
    /// Creates an empty [`TimeLinerSchedule`] with title `name`.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            tasks: Vec::new(),
        }
    }

    /// Appends a validated [`ScheduleTask`], rejecting empty or duplicate task IDs and
    /// non-finite/negative durations.
    pub fn add_task(&mut self, task: ScheduleTask) -> Result<(), TimeLinerError> {
        if task.id.trim().is_empty() {
            return Err(TimeLinerError::InvalidInput(
                "task id must not be empty".to_owned(),
            ));
        }
        if !task.duration_days.is_finite() || task.duration_days < 0.0 {
            return Err(TimeLinerError::InvalidInput(format!(
                "task '{}' duration_days must be finite and >= 0, got {}",
                task.id, task.duration_days
            )));
        }
        if !task.planned_cost.is_finite() {
            return Err(TimeLinerError::InvalidInput(format!(
                "task '{}' planned_cost must be finite",
                task.id
            )));
        }
        if self.tasks.iter().any(|t| t.id == task.id) {
            return Err(TimeLinerError::DuplicateTaskId(task.id));
        }
        self.tasks.push(task);
        Ok(())
    }

    /// Looks up a task by exact `id`.
    #[must_use]
    pub fn task(&self, id: &str) -> Option<&ScheduleTask> {
        self.tasks.iter().find(|t| t.id == id)
    }

    /// Looks up a mutable task by exact `id`.
    pub fn task_mut(&mut self, id: &str) -> Option<&mut ScheduleTask> {
        self.tasks.iter_mut().find(|t| t.id == id)
    }

    /// Returns the total planned cost summed across all tasks.
    #[must_use]
    pub fn total_planned_cost(&self) -> f64 {
        self.tasks.iter().map(|t| t.planned_cost).sum()
    }

    /// Solves the Critical Path Method (CPM) schedule using Kahn topological ordering, forward
    /// pass, and backward pass across `FS`, `SS`, `FF`, and `SF` precedence links.
    ///
    /// Rejects dependency cycles cleanly with [`TimeLinerError::CyclicDependency`].
    pub fn solve_cpm(&self) -> Result<CpmScheduleResult, TimeLinerError> {
        let n = self.tasks.len();
        let mut id_to_idx: BTreeMap<&str, usize> = BTreeMap::new();
        for (idx, task) in self.tasks.iter().enumerate() {
            if task.id.trim().is_empty() {
                return Err(TimeLinerError::InvalidInput(
                    "task id must not be empty".to_owned(),
                ));
            }
            if !task.duration_days.is_finite() || task.duration_days < 0.0 {
                return Err(TimeLinerError::InvalidInput(format!(
                    "task '{}' has invalid duration {}",
                    task.id, task.duration_days
                )));
            }
            if id_to_idx.insert(task.id.as_str(), idx).is_some() {
                return Err(TimeLinerError::DuplicateTaskId(task.id.clone()));
            }
        }

        let mut in_degree = vec![0_usize; n];
        let mut succs: Vec<Vec<(usize, DependencyKind, f64)>> = vec![Vec::new(); n];
        let mut preds: Vec<Vec<(usize, DependencyKind, f64)>> = vec![Vec::new(); n];

        for (succ_idx, task) in self.tasks.iter().enumerate() {
            for dep in &task.dependencies {
                if !dep.lag_days.is_finite() {
                    return Err(TimeLinerError::InvalidInput(format!(
                        "task '{}' dependency on '{}' has non-finite lag",
                        task.id, dep.predecessor_id
                    )));
                }
                let Some(&pred_idx) = id_to_idx.get(dep.predecessor_id.as_str()) else {
                    return Err(TimeLinerError::UnknownPredecessor {
                        task_id: task.id.clone(),
                        predecessor_id: dep.predecessor_id.clone(),
                    });
                };
                in_degree[succ_idx] += 1;
                succs[pred_idx].push((succ_idx, dep.kind, dep.lag_days));
                preds[succ_idx].push((pred_idx, dep.kind, dep.lag_days));
            }
        }

        // Kahn topological sort with deterministic BTreeSet tie-breaking.
        let mut ready: BTreeSet<usize> = BTreeSet::new();
        for (idx, &deg) in in_degree.iter().enumerate() {
            if deg == 0 {
                ready.insert(idx);
            }
        }

        let mut topo_indices = Vec::with_capacity(n);
        while let Some(u) = ready.pop_first() {
            topo_indices.push(u);
            for &(v, _, _) in &succs[u] {
                in_degree[v] -= 1;
                if in_degree[v] == 0 {
                    ready.insert(v);
                }
            }
        }

        if topo_indices.len() != n {
            // Peel non-cycle trailing nodes (out_degree == 0) so cycle_tasks highlights the cycle.
            let mut active: Vec<bool> = in_degree.iter().map(|&d| d > 0).collect();
            let mut out_degree: Vec<usize> = succs
                .iter()
                .map(|list| list.iter().filter(|&&(v, _, _)| active[v]).count())
                .collect();
            let mut peel_q: BTreeSet<usize> = (0..n)
                .filter(|&i| active[i] && out_degree[i] == 0)
                .collect();
            while let Some(u) = peel_q.pop_first() {
                active[u] = false;
                for &(p, _, _) in &preds[u] {
                    if active[p] {
                        out_degree[p] = out_degree[p].saturating_sub(1);
                        if out_degree[p] == 0 {
                            peel_q.insert(p);
                        }
                    }
                }
            }
            let mut cycle_tasks: Vec<String> = (0..n)
                .filter(|&i| active[i])
                .map(|i| self.tasks[i].id.clone())
                .collect();
            if cycle_tasks.is_empty() {
                cycle_tasks = (0..n)
                    .filter(|&i| in_degree[i] > 0)
                    .map(|i| self.tasks[i].id.clone())
                    .collect();
            }
            cycle_tasks.sort();
            return Err(TimeLinerError::CyclicDependency { cycle_tasks });
        }

        // Forward pass.
        let mut early_start = vec![0.0_f64; n];
        let mut early_finish = vec![0.0_f64; n];
        for &u in &topo_indices {
            let dur = self.tasks[u].duration_days;
            let mut es = 0.0_f64;
            for &(p, kind, lag) in &preds[u] {
                let candidate = match kind {
                    DependencyKind::FS => early_finish[p] + lag,
                    DependencyKind::SS => early_start[p] + lag,
                    DependencyKind::FF => early_finish[p] + lag - dur,
                    DependencyKind::SF => early_start[p] + lag - dur,
                };
                es = es.max(candidate);
            }
            early_start[u] = es;
            early_finish[u] = es + dur;
        }

        let project_duration_days = early_finish.iter().copied().fold(0.0_f64, f64::max);

        // Backward pass.
        let mut late_finish = vec![project_duration_days; n];
        let mut late_start = vec![0.0_f64; n];
        for &u in topo_indices.iter().rev() {
            let dur = self.tasks[u].duration_days;
            let mut lf = project_duration_days;
            for &(s, kind, lag) in &succs[u] {
                let bound = match kind {
                    DependencyKind::FS => late_start[s] - lag,
                    DependencyKind::SS => late_start[s] - lag + dur,
                    DependencyKind::FF => late_finish[s] - lag,
                    DependencyKind::SF => late_finish[s] - lag + dur,
                };
                lf = lf.min(bound);
            }
            late_finish[u] = lf;
            late_start[u] = lf - dur;
        }

        let topological_order: Vec<String> = topo_indices
            .iter()
            .map(|&i| self.tasks[i].id.clone())
            .collect();
        let mut critical_path = Vec::new();
        let mut tasks_out = BTreeMap::new();

        for &u in &topo_indices {
            let id = self.tasks[u].id.clone();
            let raw_float = late_start[u] - early_start[u];
            let total_float = if raw_float.abs() < 1e-11 {
                0.0
            } else {
                raw_float
            };
            let is_critical = total_float.abs() <= CRITICAL_FLOAT_TOL_DAYS;
            if is_critical {
                critical_path.push(id.clone());
            }
            tasks_out.insert(
                id.clone(),
                CpmTaskResult {
                    id,
                    early_start: early_start[u],
                    early_finish: early_finish[u],
                    late_start: late_start[u],
                    late_finish: late_finish[u],
                    total_float,
                    is_critical,
                },
            );
        }

        Ok(CpmScheduleResult {
            project_duration_days,
            topological_order,
            critical_path,
            tasks: tasks_out,
        })
    }

    /// Runs [`Self::solve_cpm`] and writes `early_start` / `early_finish` into every task's
    /// `planned_start_day` and `planned_end_day`.
    pub fn apply_cpm(&mut self) -> Result<CpmScheduleResult, TimeLinerError> {
        let cpm = self.solve_cpm()?;
        for task in &mut self.tasks {
            if let Some(res) = cpm.tasks.get(&task.id) {
                task.planned_start_day = res.early_start;
                task.planned_end_day = res.early_finish;
            }
        }
        Ok(cpm)
    }

    /// Parses a construction schedule from CSV (`id,name,duration_days,predecessors,kind,cost,rule_match`).
    ///
    /// Runs CPM scheduling automatically when the dependency graph is acyclic; cyclic inputs
    /// preserve parsed tasks so calling [`Self::solve_cpm`] returns [`TimeLinerError::CyclicDependency`].
    pub fn from_csv(csv: &str) -> Result<Self, TimeLinerError> {
        let mut schedule = Self::new("CSV Schedule");
        let mut saw_first = false;

        for (line_idx, raw_line) in csv.lines().enumerate() {
            let line = raw_line.trim_end_matches('\r');
            if line.trim().is_empty() {
                continue;
            }
            let fields = parse_csv_line(line).map_err(|msg| {
                TimeLinerError::InvalidInput(format!("CSV line {}: {msg}", line_idx + 1))
            })?;
            if fields.len() < 6 {
                return Err(TimeLinerError::InvalidInput(format!(
                    "CSV line {}: expected at least 6 columns (id,name,duration_days,predecessors,kind,cost[,rule_match]), got {}",
                    line_idx + 1,
                    fields.len()
                )));
            }
            if !saw_first {
                saw_first = true;
                if fields[0].trim().eq_ignore_ascii_case("id")
                    && fields[1].trim().eq_ignore_ascii_case("name")
                {
                    continue;
                }
            }

            let id = fields[0].trim().to_owned();
            let name = fields[1].trim().to_owned();
            let duration_days: f64 = fields[2].trim().parse().map_err(|err| {
                TimeLinerError::InvalidInput(format!(
                    "CSV line {}: invalid duration_days '{}': {err}",
                    line_idx + 1,
                    fields[2].trim()
                ))
            })?;
            let dependencies = parse_csv_predecessors(fields[3].trim(), line_idx + 1)?;
            let task_kind = parse_task_kind(fields[4].trim(), line_idx + 1)?;
            let cost_str = fields[5].trim();
            let planned_cost = if cost_str.is_empty() {
                0.0
            } else {
                cost_str.parse::<f64>().map_err(|err| {
                    TimeLinerError::InvalidInput(format!(
                        "CSV line {}: invalid cost '{}': {err}",
                        line_idx + 1,
                        cost_str
                    ))
                })?
            };
            let rule_match = fields
                .get(6)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let wbs = fields
                .get(7)
                .map(|s| s.trim().to_owned())
                .unwrap_or_default();

            schedule.add_task(ScheduleTask {
                id,
                wbs,
                name,
                duration_days,
                planned_start_day: 0.0,
                planned_end_day: duration_days,
                dependencies,
                task_kind,
                planned_cost,
                attached_guids: Vec::new(),
                rule_match,
            })?;
        }

        if schedule.tasks.is_empty() {
            return Err(TimeLinerError::InvalidInput(
                "CSV contains no schedule tasks".to_owned(),
            ));
        }

        let _ = schedule.apply_cpm();
        Ok(schedule)
    }

    /// Parses a Microsoft Project MSPDI XML schedule (`<Project><Tasks><Task>...</Task></Tasks></Project>`).
    pub fn from_ms_project_xml(xml: &str) -> Result<Self, TimeLinerError> {
        let root = parse_xml_document(xml).map_err(TimeLinerError::InvalidInput)?;
        if local_xml_name(&root.name) != "Project" {
            return Err(TimeLinerError::InvalidInput(format!(
                "expected <Project> root in MS Project XML, got <{}>",
                root.name
            )));
        }
        let proj_name = xml_child_text(&root, "Title")
            .or_else(|| xml_child_text(&root, "Name"))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "MS Project Schedule".to_owned());

        let minutes_per_day = xml_child_text(&root, "MinutesPerDay")
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(DEFAULT_MINUTES_PER_DAY);
        let hours_per_day = minutes_per_day / 60.0;

        let project_start_abs = xml_child_text(&root, "StartDate")
            .filter(|s| !s.trim().is_empty())
            .map(|s| parse_iso_datetime_days(&s))
            .transpose()?;

        let tasks_el = xml_child(&root, "Tasks").ok_or_else(|| {
            TimeLinerError::InvalidInput("MS Project XML missing <Tasks>".to_owned())
        })?;

        struct RawMsTask {
            uid: String,
            wbs: String,
            name: String,
            summary: bool,
            duration_days: Option<f64>,
            start_abs: Option<f64>,
            finish_abs: Option<f64>,
            cost: f64,
            task_kind: TaskKind,
            deps: Vec<TaskDependency>,
        }

        let mut raw_tasks = Vec::new();
        let mut referenced_uids = BTreeSet::new();
        let mut has_non_summary = false;

        for task_el in tasks_el
            .children
            .iter()
            .filter(|c| local_xml_name(&c.name) == "Task")
        {
            let uid = xml_child_text(task_el, "UID")
                .or_else(|| xml_child_text(task_el, "ID"))
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    TimeLinerError::InvalidInput("MS Project <Task> missing <UID>".to_owned())
                })?;
            let name = xml_child_text(task_el, "Name")
                .map(|s| s.trim().to_owned())
                .unwrap_or_else(|| format!("Task {uid}"));
            let wbs = xml_child_text(task_el, "WBS")
                .or_else(|| xml_child_text(task_el, "OutlineNumber"))
                .map(|s| s.trim().to_owned())
                .unwrap_or_default();
            let summary = xml_child_text(task_el, "Summary")
                .is_some_and(|s| matches!(s.trim(), "1" | "true" | "TRUE"));
            if !summary {
                has_non_summary = true;
            }

            let start_abs = xml_child_text(task_el, "Start")
                .filter(|s| !s.trim().is_empty())
                .map(|s| parse_iso_datetime_days(&s))
                .transpose()?;
            let finish_abs = xml_child_text(task_el, "Finish")
                .filter(|s| !s.trim().is_empty())
                .map(|s| parse_iso_datetime_days(&s))
                .transpose()?;
            let duration_days = xml_child_text(task_el, "Duration")
                .filter(|s| !s.trim().is_empty())
                .map(|s| parse_ms_duration_days(&s, hours_per_day))
                .transpose()?;
            let cost = xml_child_text(task_el, "Cost")
                .or_else(|| xml_child_text(task_el, "FixedCost"))
                .filter(|s| !s.trim().is_empty())
                .map(|s| {
                    s.trim().parse::<f64>().map_err(|err| {
                        TimeLinerError::InvalidInput(format!(
                            "MS Project task '{uid}' invalid Cost '{s}': {err}"
                        ))
                    })
                })
                .transpose()?
                .unwrap_or(0.0);
            let task_kind = xml_child_text(task_el, "TaskKind")
                .map(|s| parse_task_kind(s.trim(), 0))
                .transpose()?
                .unwrap_or(TaskKind::Construct);

            let mut deps = Vec::new();
            for link_el in task_el
                .children
                .iter()
                .filter(|c| local_xml_name(&c.name) == "PredecessorLink")
            {
                let pred_uid = xml_child_text(link_el, "PredecessorUID")
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        TimeLinerError::InvalidInput(format!(
                            "MS Project task '{uid}' <PredecessorLink> missing <PredecessorUID>"
                        ))
                    })?;
                referenced_uids.insert(pred_uid.clone());
                let kind = match xml_child_text(link_el, "Type")
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("1")
                {
                    "0" | "FF" => DependencyKind::FF,
                    "1" | "FS" => DependencyKind::FS,
                    "2" | "SF" => DependencyKind::SF,
                    "3" | "SS" => DependencyKind::SS,
                    other => {
                        return Err(TimeLinerError::InvalidInput(format!(
                            "MS Project task '{uid}' unsupported PredecessorLink Type '{other}'"
                        )));
                    }
                };
                let lag_days =
                    match xml_child_text(link_el, "LinkLag").filter(|s| !s.trim().is_empty()) {
                        Some(raw_lag) => {
                            let raw_val: f64 = raw_lag.trim().parse().map_err(|err| {
                                TimeLinerError::InvalidInput(format!(
                                    "MS Project task '{uid}' invalid LinkLag '{raw_lag}': {err}"
                                ))
                            })?;
                            // MS Project XML stores LinkLag in tenths of a minute (4800 = 1 day).
                            raw_val / (minutes_per_day * 10.0)
                        }
                        None => 0.0,
                    };
                deps.push(TaskDependency {
                    predecessor_id: pred_uid,
                    kind,
                    lag_days,
                });
            }

            raw_tasks.push(RawMsTask {
                uid,
                wbs,
                name,
                summary,
                duration_days,
                start_abs,
                finish_abs,
                cost,
                task_kind,
                deps,
            });
        }

        let filtered: Vec<RawMsTask> = raw_tasks
            .into_iter()
            .filter(|t| {
                if !t.summary || !has_non_summary {
                    return true;
                }
                t.uid != "0" && referenced_uids.contains(&t.uid)
            })
            .collect();

        if filtered.is_empty() {
            return Err(TimeLinerError::InvalidInput(
                "MS Project XML contains no tasks".to_owned(),
            ));
        }

        let origin_abs = project_start_abs
            .or_else(|| filtered.iter().filter_map(|t| t.start_abs).reduce(f64::min))
            .unwrap_or(0.0);

        let mut schedule = Self::new(proj_name);
        let mut needs_cpm_dates = false;
        for t in filtered {
            let dur = t
                .duration_days
                .or_else(|| match (t.start_abs, t.finish_abs) {
                    (Some(s), Some(e)) => Some((e - s).max(0.0)),
                    _ => None,
                })
                .unwrap_or(0.0);
            let (start_day, end_day) = match (t.start_abs, t.finish_abs) {
                (Some(s), Some(e)) => (s - origin_abs, e - origin_abs),
                (Some(s), None) => (s - origin_abs, (s - origin_abs) + dur),
                _ => {
                    needs_cpm_dates = true;
                    (0.0, dur)
                }
            };
            schedule.add_task(ScheduleTask {
                id: t.uid,
                wbs: t.wbs,
                name: t.name,
                duration_days: dur,
                planned_start_day: start_day,
                planned_end_day: end_day,
                dependencies: t.deps,
                task_kind: t.task_kind,
                planned_cost: t.cost,
                attached_guids: Vec::new(),
                rule_match: None,
            })?;
        }

        if needs_cpm_dates {
            let _ = schedule.apply_cpm();
        }
        Ok(schedule)
    }

    /// Parses a Primavera P6 `.xer` schedule containing `%T TASK` / `%T TASKPRED` (`%F` / `%R`) tables.
    pub fn from_primavera_xer(xer: &str) -> Result<Self, TimeLinerError> {
        let mut current_table = String::new();
        let mut current_fields: Vec<String> = Vec::new();
        let mut project_name = String::from("Primavera P6 Schedule");
        let mut project_start_abs: Option<f64> = None;
        let mut wbs_names: BTreeMap<String, String> = BTreeMap::new();
        let mut rsrc_costs: BTreeMap<String, f64> = BTreeMap::new();
        let mut task_rows: Vec<BTreeMap<String, String>> = Vec::new();
        let mut pred_rows: Vec<BTreeMap<String, String>> = Vec::new();

        for raw_line in xer.lines() {
            let line = raw_line.trim_end_matches('\r');
            if line.trim().is_empty() {
                continue;
            }
            let cols: Vec<&str> = line.split('\t').collect();
            let rec_kind = cols.first().map(|s| s.trim()).unwrap_or("");
            match rec_kind {
                "%T" => {
                    current_table = cols.get(1).map(|s| s.trim().to_owned()).unwrap_or_default();
                    current_fields.clear();
                }
                "%F" => {
                    current_fields = cols.iter().skip(1).map(|s| s.trim().to_owned()).collect();
                }
                "%R" => {
                    if current_fields.is_empty() {
                        return Err(TimeLinerError::InvalidInput(format!(
                            "XER %R row in table '{current_table}' appeared before %F header"
                        )));
                    }
                    let mut row: BTreeMap<String, String> = BTreeMap::new();
                    for (idx, field_name) in current_fields.iter().enumerate() {
                        let val = cols.get(idx + 1).map(|s| s.trim()).unwrap_or("");
                        row.insert(field_name.clone(), val.to_owned());
                    }
                    match current_table.as_str() {
                        "PROJECT" => {
                            if let Some(short) =
                                row.get("proj_short_name").filter(|s| !s.is_empty())
                            {
                                project_name = short.clone();
                            }
                            if let Some(dt) = row.get("plan_start_date").filter(|s| !s.is_empty())
                                && project_start_abs.is_none()
                            {
                                project_start_abs = Some(parse_iso_datetime_days(dt)?);
                            }
                        }
                        "PROJWBS" => {
                            if let Some(wbs_id) = row.get("wbs_id").filter(|s| !s.is_empty()) {
                                let label = row
                                    .get("wbs_short_name")
                                    .filter(|s| !s.is_empty())
                                    .or_else(|| row.get("wbs_name").filter(|s| !s.is_empty()))
                                    .cloned()
                                    .unwrap_or_else(|| wbs_id.clone());
                                wbs_names.insert(wbs_id.clone(), label);
                            }
                        }
                        "TASK" => task_rows.push(row),
                        "TASKPRED" => pred_rows.push(row),
                        "TASKRSRC" => {
                            if let Some(tid) = row.get("task_id").filter(|s| !s.is_empty()) {
                                let cost = row
                                    .get("target_cost")
                                    .filter(|s| !s.is_empty())
                                    .and_then(|s| s.parse::<f64>().ok())
                                    .unwrap_or(0.0);
                                if cost.is_finite() {
                                    *rsrc_costs.entry(tid.clone()).or_insert(0.0) += cost;
                                }
                            }
                        }
                        _ => {}
                    }
                }
                "%E" => break,
                _ => {}
            }
        }

        if task_rows.is_empty() {
            return Err(TimeLinerError::InvalidInput(
                "Primavera XER contains no %T TASK rows".to_owned(),
            ));
        }

        let mut deps_by_task: BTreeMap<String, Vec<TaskDependency>> = BTreeMap::new();
        for pred in pred_rows {
            let succ_id = pred
                .get("task_id")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    TimeLinerError::InvalidInput("XER TASKPRED row missing task_id".to_owned())
                })?
                .to_owned();
            let pred_id = pred
                .get("pred_task_id")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    TimeLinerError::InvalidInput("XER TASKPRED row missing pred_task_id".to_owned())
                })?
                .to_owned();
            let pred_type = pred
                .get("pred_type")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or("PR_FS");
            let kind = match pred_type {
                "PR_FS" | "FS" => DependencyKind::FS,
                "PR_SS" | "SS" => DependencyKind::SS,
                "PR_FF" | "FF" => DependencyKind::FF,
                "PR_SF" | "SF" => DependencyKind::SF,
                other => {
                    return Err(TimeLinerError::InvalidInput(format!(
                        "XER TASKPRED unsupported pred_type '{other}'"
                    )));
                }
            };
            let lag_days = if let Some(d_str) = pred.get("lag_days").filter(|s| !s.is_empty()) {
                d_str.parse::<f64>().map_err(|err| {
                    TimeLinerError::InvalidInput(format!("XER invalid lag_days '{d_str}': {err}"))
                })?
            } else if let Some(h_str) = pred.get("lag_hr_cnt").filter(|s| !s.is_empty()) {
                let hrs: f64 = h_str.parse().map_err(|err| {
                    TimeLinerError::InvalidInput(format!("XER invalid lag_hr_cnt '{h_str}': {err}"))
                })?;
                hrs / DEFAULT_HOURS_PER_DAY
            } else {
                0.0
            };
            deps_by_task
                .entry(succ_id)
                .or_default()
                .push(TaskDependency {
                    predecessor_id: pred_id,
                    kind,
                    lag_days,
                });
        }

        struct RawXerTask {
            id: String,
            wbs: String,
            name: String,
            duration_days: Option<f64>,
            start_abs: Option<f64>,
            finish_abs: Option<f64>,
            cost: f64,
            task_kind: TaskKind,
            deps: Vec<TaskDependency>,
        }

        let mut parsed_tasks = Vec::with_capacity(task_rows.len());
        for row in task_rows {
            let id = row
                .get("task_id")
                .filter(|s| !s.is_empty())
                .or_else(|| row.get("task_code").filter(|s| !s.is_empty()))
                .ok_or_else(|| {
                    TimeLinerError::InvalidInput("XER TASK row missing task_id".to_owned())
                })?
                .clone();
            let name = row
                .get("task_name")
                .filter(|s| !s.is_empty())
                .or_else(|| row.get("task_code").filter(|s| !s.is_empty()))
                .cloned()
                .unwrap_or_else(|| id.clone());
            let wbs = row
                .get("wbs_id")
                .and_then(|wid| wbs_names.get(wid).cloned().or_else(|| Some(wid.clone())))
                .unwrap_or_default();

            let start_abs = row
                .get("target_start_date")
                .filter(|s| !s.is_empty())
                .or_else(|| row.get("early_start_date").filter(|s| !s.is_empty()))
                .map(|s| parse_iso_datetime_days(s))
                .transpose()?;
            let finish_abs = row
                .get("target_end_date")
                .filter(|s| !s.is_empty())
                .or_else(|| row.get("early_end_date").filter(|s| !s.is_empty()))
                .map(|s| parse_iso_datetime_days(s))
                .transpose()?;

            let is_milestone = row
                .get("task_type")
                .is_some_and(|t| matches!(t.as_str(), "TT_Mile" | "TT_FinMile"));
            let duration_days = if is_milestone {
                Some(0.0)
            } else if let Some(d) = row.get("duration_days").filter(|s| !s.is_empty()) {
                Some(d.parse::<f64>().map_err(|err| {
                    TimeLinerError::InvalidInput(format!(
                        "XER task '{id}' invalid duration_days '{d}': {err}"
                    ))
                })?)
            } else if let Some(h) = row
                .get("target_drtn_hr_cnt")
                .filter(|s| !s.is_empty())
                .or_else(|| row.get("remain_drtn_hr_cnt").filter(|s| !s.is_empty()))
            {
                let hrs = h.parse::<f64>().map_err(|err| {
                    TimeLinerError::InvalidInput(format!(
                        "XER task '{id}' invalid target_drtn_hr_cnt '{h}': {err}"
                    ))
                })?;
                Some(hrs / DEFAULT_HOURS_PER_DAY)
            } else {
                None
            };

            let task_cost = row
                .get("target_cost")
                .filter(|s| !s.is_empty())
                .map(|s| {
                    s.parse::<f64>().map_err(|err| {
                        TimeLinerError::InvalidInput(format!(
                            "XER task '{id}' invalid target_cost '{s}': {err}"
                        ))
                    })
                })
                .transpose()?
                .unwrap_or(0.0);
            let rsrc_cost = rsrc_costs.get(&id).copied().unwrap_or(0.0);
            let cost = if task_cost > 0.0 {
                task_cost
            } else {
                rsrc_cost
            };

            let task_kind = row
                .get("task_kind")
                .filter(|s| !s.is_empty())
                .map(|s| parse_task_kind(s, 0))
                .transpose()?
                .unwrap_or(TaskKind::Construct);

            let deps = deps_by_task.remove(&id).unwrap_or_default();
            parsed_tasks.push(RawXerTask {
                id,
                wbs,
                name,
                duration_days,
                start_abs,
                finish_abs,
                cost,
                task_kind,
                deps,
            });
        }

        let origin_abs = project_start_abs
            .or_else(|| {
                parsed_tasks
                    .iter()
                    .filter_map(|t| t.start_abs)
                    .reduce(f64::min)
            })
            .unwrap_or(0.0);

        let mut schedule = Self::new(project_name);
        let mut needs_cpm_dates = false;
        for t in parsed_tasks {
            let dur = t
                .duration_days
                .or_else(|| match (t.start_abs, t.finish_abs) {
                    (Some(s), Some(e)) => Some((e - s).max(0.0)),
                    _ => None,
                })
                .unwrap_or(0.0);
            let (start_day, end_day) = match (t.start_abs, t.finish_abs) {
                (Some(s), Some(e)) => (s - origin_abs, e - origin_abs),
                (Some(s), None) => (s - origin_abs, (s - origin_abs) + dur),
                _ => {
                    needs_cpm_dates = true;
                    (0.0, dur)
                }
            };
            schedule.add_task(ScheduleTask {
                id: t.id,
                wbs: t.wbs,
                name: t.name,
                duration_days: dur,
                planned_start_day: start_day,
                planned_end_day: end_day,
                dependencies: t.deps,
                task_kind: t.task_kind,
                planned_cost: t.cost,
                attached_guids: Vec::new(),
                rule_match: None,
            })?;
        }

        if needs_cpm_dates {
            let _ = schedule.apply_cpm();
        }
        Ok(schedule)
    }

    /// Links tasks to BIM elements across `links` using explicit `rules` and any task-level
    /// `rule_match` filters (discipline, level, category, or element name substring).
    ///
    /// Returns the count of newly attached `(task, guid)` pairs.
    pub fn auto_attach_rules(&mut self, links: &[LinkedModel], rules: &[AutoAttachRule]) -> usize {
        let mut attached_new = 0_usize;

        for task in &mut self.tasks {
            let mut existing: BTreeSet<ElementGuid> = task.attached_guids.iter().cloned().collect();
            let mut matched_here: Vec<ElementGuid> = Vec::new();

            for rule in rules {
                if !task_matches_rule(task, rule) {
                    continue;
                }
                for link in links {
                    if let Some(ref disc) = rule.discipline
                        && &link.discipline != disc
                    {
                        continue;
                    }
                    for elem in &link.elements {
                        if element_matches_rule(elem, rule) && existing.insert(elem.guid.clone()) {
                            matched_here.push(elem.guid.clone());
                        }
                    }
                }
            }

            if let Some(ref raw_pat) = task.rule_match {
                let pat = raw_pat.trim();
                if !pat.is_empty() {
                    if pat.contains('=') {
                        let parsed = parse_rule_match_expr(pat);
                        for link in links {
                            if let Some(ref disc) = parsed.discipline
                                && &link.discipline != disc
                            {
                                continue;
                            }
                            for elem in &link.elements {
                                if element_matches_rule(elem, &parsed)
                                    && existing.insert(elem.guid.clone())
                                {
                                    matched_here.push(elem.guid.clone());
                                }
                            }
                        }
                    } else {
                        let needle = pat.to_ascii_lowercase();
                        for link in links {
                            for elem in &link.elements {
                                if element_matches_plain_pattern(link, elem, &needle)
                                    && existing.insert(elem.guid.clone())
                                {
                                    matched_here.push(elem.guid.clone());
                                }
                            }
                        }
                    }
                }
            }

            if !matched_here.is_empty() {
                matched_here.sort();
                attached_new += matched_here.len();
                task.attached_guids.extend(matched_here);
            }
        }

        attached_new
    }

    /// Evaluates the 4D construction/demolition state of all attached BIM elements, active
    /// task IDs, and cumulative planned cost at `day`.
    #[must_use]
    pub fn evaluate_at_day(&self, day: f64) -> TimeLinerFrame {
        let mut active_task_ids = Vec::new();
        let mut cumulative_cost = 0.0_f64;
        let mut tasks_by_guid: BTreeMap<ElementGuid, Vec<&ScheduleTask>> = BTreeMap::new();

        for task in &self.tasks {
            let (start, end, dur) = task_window(task);
            let frac = task_cost_fraction(day, start, end, dur);
            cumulative_cost += task.planned_cost * frac;

            let is_active = if dur <= 1e-12 {
                (day - start).abs() <= 1e-9
            } else {
                day >= start && day < end
            };
            if is_active {
                active_task_ids.push(task.id.clone());
            }

            for guid in &task.attached_guids {
                tasks_by_guid.entry(guid.clone()).or_default().push(task);
            }
        }

        let mut element_states = BTreeMap::new();
        for (guid, attached) in tasks_by_guid {
            element_states.insert(guid, evaluate_guid_state(day, &attached));
        }

        TimeLinerFrame {
            day,
            element_states,
            active_task_ids,
            cumulative_cost,
        }
    }

    /// Samples the 5D planned cash-flow S-curve at `step_days` increments across the schedule.
    ///
    /// Both the sum of `period_cost` and the final `cumulative_cost` reconcile to 100% of
    /// [`Self::total_planned_cost`] (within floating-point tolerance `<= 1e-6`).
    #[must_use]
    pub fn compute_cost_s_curve(&self, step_days: f64) -> Vec<SCurvePoint> {
        if self.tasks.is_empty() || !step_days.is_finite() || step_days <= 0.0 {
            return Vec::new();
        }

        let total_cost = self.total_planned_cost();
        let mut min_day = 0.0_f64;
        let mut max_day = 0.0_f64;
        for task in &self.tasks {
            let (start, end, _) = task_window(task);
            min_day = min_day.min(start);
            max_day = max_day.max(end);
        }

        let mut sample_days = Vec::new();
        if (max_day - min_day).abs() <= 1e-12 {
            sample_days.push(max_day);
        } else {
            let mut k = 0_usize;
            loop {
                let d = min_day + (k as f64) * step_days;
                if d >= max_day - 1e-9 {
                    break;
                }
                sample_days.push(d);
                k += 1;
                if k > 1_000_000 {
                    break;
                }
            }
            sample_days.push(max_day);
        }

        let mut points = Vec::with_capacity(sample_days.len());
        let mut prev_cum = 0.0_f64;
        for (idx, &d) in sample_days.iter().enumerate() {
            let is_last = idx + 1 == sample_days.len();
            let cum = if is_last {
                total_cost
            } else {
                self.cumulative_cost_at(d)
            };
            let period_cost = cum - prev_cum;
            prev_cum = cum;
            let percent_complete = if total_cost.abs() > 1e-12 {
                (cum / total_cost * 100.0).clamp(0.0, 100.0)
            } else if is_last {
                100.0
            } else {
                0.0
            };
            points.push(SCurvePoint {
                day: d,
                period_cost,
                cumulative_cost: cum,
                percent_complete,
            });
        }

        points
    }

    fn cumulative_cost_at(&self, day: f64) -> f64 {
        self.tasks
            .iter()
            .map(|t| {
                let (start, end, dur) = task_window(t);
                t.planned_cost * task_cost_fraction(day, start, end, dur)
            })
            .sum()
    }

    /// Computes an Earned Value Management ([`EvmSnapshot`]) at `status_day` from reported
    /// [`TaskProgressRecord`]s.
    ///
    /// Rejects non-finite `status_day`, unknown or duplicate `task_id` entries, `percent_complete`
    /// outside `0.0..=100.0`, and negative or non-finite `actual_cost`.
    pub fn compute_evm(
        &self,
        status_day: f64,
        progress: &[TaskProgressRecord],
    ) -> Result<EvmSnapshot, TimeLinerError> {
        if !status_day.is_finite() {
            return Err(TimeLinerError::InvalidInput(format!(
                "EVM status_day must be finite, got {status_day}"
            )));
        }

        let mut task_by_id: BTreeMap<&str, &ScheduleTask> = BTreeMap::new();
        for task in &self.tasks {
            if !task.planned_cost.is_finite() {
                return Err(TimeLinerError::InvalidInput(format!(
                    "task '{}' planned_cost must be finite",
                    task.id
                )));
            }
            if task_by_id.insert(task.id.as_str(), task).is_some() {
                return Err(TimeLinerError::DuplicateTaskId(task.id.clone()));
            }
        }

        let mut seen_progress: BTreeSet<&str> = BTreeSet::new();
        let mut ev = 0.0_f64;
        let mut ac = 0.0_f64;

        for rec in progress {
            if !rec.percent_complete.is_finite() || !(0.0..=100.0).contains(&rec.percent_complete) {
                return Err(TimeLinerError::InvalidInput(format!(
                    "progress for task '{}' has invalid percent_complete {} (expected 0.0..=100.0)",
                    rec.task_id, rec.percent_complete
                )));
            }
            if !rec.actual_cost.is_finite() || rec.actual_cost < 0.0 {
                return Err(TimeLinerError::InvalidInput(format!(
                    "progress for task '{}' has invalid actual_cost {} (expected finite >= 0.0)",
                    rec.task_id, rec.actual_cost
                )));
            }
            if !seen_progress.insert(rec.task_id.as_str()) {
                return Err(TimeLinerError::InvalidInput(format!(
                    "duplicate progress record for task '{}'",
                    rec.task_id
                )));
            }
            let Some(task) = task_by_id.get(rec.task_id.as_str()) else {
                return Err(TimeLinerError::InvalidInput(format!(
                    "progress record references unknown task '{}'",
                    rec.task_id
                )));
            };
            ev += task.planned_cost * (rec.percent_complete / 100.0);
            ac += rec.actual_cost;
        }

        let bac = self.total_planned_cost();
        let pv = self.cumulative_cost_at(status_day);
        let sv = ev - pv;
        let cv = ev - ac;
        let spi = if pv.abs() > 1e-12 { ev / pv } else { 1.0 };
        let cpi = if ac.abs() > 1e-12 { ev / ac } else { 1.0 };
        let eac = if cpi > 1e-12 {
            bac / cpi
        } else {
            ac + (bac - ev)
        };
        let etc = eac - ac;
        let vac = bac - eac;

        Ok(EvmSnapshot {
            status_day,
            bac,
            pv,
            ev,
            ac,
            sv,
            cv,
            spi,
            cpi,
            eac,
            etc,
            vac,
        })
    }

    /// Runs a deterministic Monte Carlo schedule risk simulation across `config.trials` trials.
    ///
    /// Precompiles the Kahn topological ordering and dense CSR predecessor/successor adjacency
    /// once, then evaluates each trial with an independent per-trial SplitMix64 PRNG seeded by
    /// `config.seed ^ (trial_idx as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)` so parallel `rayon`
    /// and sequential execution produce bit-identical results.
    pub fn simulate_monte_carlo(
        &self,
        config: &MonteCarloConfig,
    ) -> Result<MonteCarloResult, TimeLinerError> {
        if config.trials == 0 {
            return Err(TimeLinerError::InvalidInput(
                "Monte Carlo trials must be >= 1".to_owned(),
            ));
        }
        if !config.default_relative_spread.is_finite()
            || !(0.0..=1.0).contains(&config.default_relative_spread)
        {
            return Err(TimeLinerError::InvalidInput(format!(
                "default_relative_spread must be finite and within 0.0..=1.0, got {}",
                config.default_relative_spread
            )));
        }

        let compiled = self.compile_monte_carlo_graph(config)?;
        let n = compiled.n;
        let trials = config.trials;

        if n == 0 {
            return Ok(MonteCarloResult {
                trials,
                seed: config.seed,
                deterministic_duration_days: 0.0,
                mean_duration_days: 0.0,
                std_dev_days: 0.0,
                min_duration_days: 0.0,
                max_duration_days: 0.0,
                p50_days: 0.0,
                p80_days: 0.0,
                p95_days: 0.0,
                critical_frequency: BTreeMap::new(),
                tornado_sensitivity: Vec::new(),
            });
        }

        // Deterministic baseline forward pass using planned durations.
        let mut base_es = vec![0.0_f64; n];
        let mut base_ef = vec![0.0_f64; n];
        let deterministic_duration_days = forward_pass_dense(
            &compiled,
            &compiled.planned_durations,
            &mut base_es,
            &mut base_ef,
        );

        const CHUNK_SIZE: usize = 256;
        let num_chunks = trials.div_ceil(CHUNK_SIZE);

        let run_chunk = |chunk_idx: usize| -> MonteCarloChunkOut {
            let t_start = chunk_idx * CHUNK_SIZE;
            let t_end = (t_start + CHUNK_SIZE).min(trials);
            let chunk_len = t_end - t_start;
            let stoch_count = compiled.stochastic_count;

            let mut durs = vec![0.0_f64; n];
            let mut es = vec![0.0_f64; n];
            let mut ef = vec![0.0_f64; n];
            let mut lf = vec![0.0_f64; n];
            let mut ls = vec![0.0_f64; n];
            let mut crit_counts = vec![0_u32; n];
            let mut proj_durs = Vec::with_capacity(chunk_len);
            let mut stoch_durs = vec![0.0_f64; stoch_count * chunk_len];

            for local_t in 0..chunk_len {
                let trial_idx = t_start + local_t;
                let trial_seed =
                    config.seed ^ (trial_idx as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                let mut rng = SplitMix64::new(trial_seed);

                for u in 0..n {
                    let sampled = compiled.dists[u].sample(&mut rng);
                    durs[u] = sampled;
                    if let Some(slot) = compiled.task_to_stoch_slot[u] {
                        stoch_durs[slot * chunk_len + local_t] = sampled;
                    }
                }

                let proj_dur = forward_pass_dense(&compiled, &durs, &mut es, &mut ef);
                proj_durs.push(proj_dur);
                backward_pass_critical(
                    &compiled,
                    &durs,
                    proj_dur,
                    &es,
                    &mut lf,
                    &mut ls,
                    &mut crit_counts,
                );
            }

            MonteCarloChunkOut {
                proj_durs,
                crit_counts,
                stoch_durs,
                chunk_len,
            }
        };

        #[cfg(feature = "rayon")]
        let chunks: Vec<MonteCarloChunkOut> =
            (0..num_chunks).into_par_iter().map(run_chunk).collect();
        #[cfg(not(feature = "rayon"))]
        let chunks: Vec<MonteCarloChunkOut> = (0..num_chunks).map(run_chunk).collect();

        // Deterministically assemble chunk outputs in exact trial order.
        let stoch_count = compiled.stochastic_count;
        let mut project_durations = Vec::with_capacity(trials);
        let mut crit_counts = vec![0_u32; n];
        let mut stoch_samples: Vec<Vec<f64>> = (0..stoch_count)
            .map(|_| Vec::with_capacity(trials))
            .collect();

        for chunk in chunks {
            project_durations.extend_from_slice(&chunk.proj_durs);
            for (acc, c) in crit_counts.iter_mut().zip(chunk.crit_counts.iter()) {
                *acc += *c;
            }
            for (slot, dst) in stoch_samples.iter_mut().enumerate() {
                let offset = slot * chunk.chunk_len;
                dst.extend_from_slice(&chunk.stoch_durs[offset..offset + chunk.chunk_len]);
            }
        }

        // Summary statistics over project_durations.
        let sum_dur: f64 = project_durations.iter().sum();
        let mean_duration_days = sum_dur / (trials as f64);
        let std_dev_days = if trials > 1 {
            let var_sum: f64 = project_durations
                .iter()
                .map(|&d| {
                    let diff = d - mean_duration_days;
                    diff * diff
                })
                .sum();
            (var_sum / ((trials - 1) as f64)).sqrt()
        } else {
            0.0
        };

        let mut sorted_durs = project_durations.clone();
        sorted_durs.sort_unstable_by(f64::total_cmp);
        let min_duration_days = sorted_durs.first().copied().unwrap_or(0.0);
        let max_duration_days = sorted_durs.last().copied().unwrap_or(0.0);
        let p50_days = linear_percentile(&sorted_durs, 0.50);
        let p80_days = linear_percentile(&sorted_durs, 0.80);
        let p95_days = linear_percentile(&sorted_durs, 0.95);

        let mut critical_frequency = BTreeMap::new();
        for (u, task) in self.tasks.iter().enumerate() {
            critical_frequency.insert(task.id.clone(), (crit_counts[u] as f64) / (trials as f64));
        }

        // Tornado sensitivity: Spearman rank and Pearson correlation per task.
        let proj_stats = SeriesStats::from_slice(&project_durations);
        let proj_ranks = average_ranks(&project_durations);
        let proj_rank_stats = SeriesStats::from_slice(&proj_ranks);

        let compute_task_sens = |u: usize| -> TaskSensitivity {
            let task = &self.tasks[u];
            let Some(slot) = compiled.task_to_stoch_slot[u] else {
                return TaskSensitivity {
                    task_id: task.id.clone(),
                    task_name: task.name.clone(),
                    spearman_rank_corr: 0.0,
                    pearson_corr: 0.0,
                    abs_rank_corr: 0.0,
                };
            };
            let samples = &stoch_samples[slot];
            let pearson_corr = pearson_with_stats(samples, &project_durations, &proj_stats);
            let task_ranks = average_ranks(samples);
            let spearman_rank_corr = pearson_with_stats(&task_ranks, &proj_ranks, &proj_rank_stats);
            TaskSensitivity {
                task_id: task.id.clone(),
                task_name: task.name.clone(),
                spearman_rank_corr,
                pearson_corr,
                abs_rank_corr: spearman_rank_corr.abs(),
            }
        };

        #[cfg(feature = "rayon")]
        let mut tornado_sensitivity: Vec<TaskSensitivity> =
            (0..n).into_par_iter().map(compute_task_sens).collect();
        #[cfg(not(feature = "rayon"))]
        let mut tornado_sensitivity: Vec<TaskSensitivity> = (0..n).map(compute_task_sens).collect();

        tornado_sensitivity.sort_by(|a, b| {
            b.abs_rank_corr
                .total_cmp(&a.abs_rank_corr)
                .then_with(|| a.task_id.cmp(&b.task_id))
        });

        Ok(MonteCarloResult {
            trials,
            seed: config.seed,
            deterministic_duration_days,
            mean_duration_days,
            std_dev_days,
            min_duration_days,
            max_duration_days,
            p50_days,
            p80_days,
            p95_days,
            critical_frequency,
            tornado_sensitivity,
        })
    }

    fn compile_monte_carlo_graph(
        &self,
        config: &MonteCarloConfig,
    ) -> Result<CompiledMonteCarloGraph, TimeLinerError> {
        let n = self.tasks.len();
        let mut id_to_idx: BTreeMap<&str, usize> = BTreeMap::new();
        let mut planned_durations = Vec::with_capacity(n);

        for (idx, task) in self.tasks.iter().enumerate() {
            if task.id.trim().is_empty() {
                return Err(TimeLinerError::InvalidInput(
                    "task id must not be empty".to_owned(),
                ));
            }
            if !task.duration_days.is_finite() || task.duration_days < 0.0 {
                return Err(TimeLinerError::InvalidInput(format!(
                    "task '{}' has invalid duration {}",
                    task.id, task.duration_days
                )));
            }
            if id_to_idx.insert(task.id.as_str(), idx).is_some() {
                return Err(TimeLinerError::DuplicateTaskId(task.id.clone()));
            }
            planned_durations.push(task.duration_days);
        }

        for task_id in config.task_distributions.keys() {
            if !id_to_idx.contains_key(task_id.as_str()) {
                return Err(TimeLinerError::InvalidInput(format!(
                    "task_distributions references unknown task '{task_id}'"
                )));
            }
        }

        let mut in_degree = vec![0_usize; n];
        let mut succ_lists: Vec<Vec<(usize, DependencyKind, f64)>> = vec![Vec::new(); n];
        let mut pred_lists: Vec<Vec<(usize, DependencyKind, f64)>> = vec![Vec::new(); n];

        for (succ_idx, task) in self.tasks.iter().enumerate() {
            for dep in &task.dependencies {
                if !dep.lag_days.is_finite() {
                    return Err(TimeLinerError::InvalidInput(format!(
                        "task '{}' dependency on '{}' has non-finite lag",
                        task.id, dep.predecessor_id
                    )));
                }
                let Some(&pred_idx) = id_to_idx.get(dep.predecessor_id.as_str()) else {
                    return Err(TimeLinerError::UnknownPredecessor {
                        task_id: task.id.clone(),
                        predecessor_id: dep.predecessor_id.clone(),
                    });
                };
                in_degree[succ_idx] += 1;
                succ_lists[pred_idx].push((succ_idx, dep.kind, dep.lag_days));
                pred_lists[succ_idx].push((pred_idx, dep.kind, dep.lag_days));
            }
        }

        let mut ready: BTreeSet<usize> = BTreeSet::new();
        for (idx, &deg) in in_degree.iter().enumerate() {
            if deg == 0 {
                ready.insert(idx);
            }
        }
        let mut topo_indices = Vec::with_capacity(n);
        while let Some(u) = ready.pop_first() {
            topo_indices.push(u);
            for &(v, _, _) in &succ_lists[u] {
                in_degree[v] -= 1;
                if in_degree[v] == 0 {
                    ready.insert(v);
                }
            }
        }

        if topo_indices.len() != n {
            let mut cycle_tasks: Vec<String> = (0..n)
                .filter(|&i| in_degree[i] > 0)
                .map(|i| self.tasks[i].id.clone())
                .collect();
            cycle_tasks.sort();
            return Err(TimeLinerError::CyclicDependency { cycle_tasks });
        }

        let mut pred_offsets = Vec::with_capacity(n + 1);
        let mut pred_edges = Vec::new();
        pred_offsets.push(0);
        for list in &pred_lists {
            pred_edges.extend_from_slice(list);
            pred_offsets.push(pred_edges.len());
        }

        let mut succ_offsets = Vec::with_capacity(n + 1);
        let mut succ_edges = Vec::new();
        succ_offsets.push(0);
        for list in &succ_lists {
            succ_edges.extend_from_slice(list);
            succ_offsets.push(succ_edges.len());
        }

        let mut dists = Vec::with_capacity(n);
        let mut stochastic_count = 0_usize;
        let mut task_to_stoch_slot = vec![None; n];

        for (u, task) in self.tasks.iter().enumerate() {
            let raw_dist = if let Some(&d) = config.task_distributions.get(&task.id) {
                d
            } else if config.default_relative_spread > 0.0 && task.duration_days > 0.0 {
                let s = config.default_relative_spread;
                DurationDistribution::Triangular {
                    min_days: (task.duration_days * (1.0 - s)).max(0.0),
                    mode_days: task.duration_days,
                    max_days: task.duration_days * (1.0 + s),
                }
            } else {
                DurationDistribution::Fixed
            };
            let compiled_dist = compile_distribution(&task.id, task.duration_days, raw_dist)?;
            if !matches!(compiled_dist, CompiledDist::Fixed(_)) {
                let slot = stochastic_count;
                stochastic_count += 1;
                task_to_stoch_slot[u] = Some(slot);
            }
            dists.push(compiled_dist);
        }

        Ok(CompiledMonteCarloGraph {
            n,
            topo_indices,
            pred_offsets,
            pred_edges,
            succ_offsets,
            succ_edges,
            planned_durations,
            dists,
            stochastic_count,
            task_to_stoch_slot,
        })
    }
}

struct CompiledMonteCarloGraph {
    n: usize,
    topo_indices: Vec<usize>,
    pred_offsets: Vec<usize>,
    pred_edges: Vec<(usize, DependencyKind, f64)>,
    succ_offsets: Vec<usize>,
    succ_edges: Vec<(usize, DependencyKind, f64)>,
    planned_durations: Vec<f64>,
    dists: Vec<CompiledDist>,
    stochastic_count: usize,
    task_to_stoch_slot: Vec<Option<usize>>,
}

struct MonteCarloChunkOut {
    proj_durs: Vec<f64>,
    crit_counts: Vec<u32>,
    stoch_durs: Vec<f64>,
    chunk_len: usize,
}

#[derive(Debug, Clone, Copy)]
struct GammaParams {
    d: f64,
    c: f64,
}

impl GammaParams {
    fn from_shape_ge_one(shape: f64) -> Self {
        let d = shape - (1.0 / 3.0);
        let c = 1.0 / (9.0 * d).sqrt();
        Self { d, c }
    }
}

#[derive(Debug, Clone, Copy)]
enum CompiledDist {
    Fixed(f64),
    Triangular {
        min: f64,
        max: f64,
        fc: f64,
        left_scale: f64,
        right_scale: f64,
    },
    Pert {
        min: f64,
        range: f64,
        alpha: GammaParams,
        beta: GammaParams,
    },
}

impl CompiledDist {
    fn sample(&self, rng: &mut SplitMix64) -> f64 {
        match *self {
            Self::Fixed(d) => d,
            Self::Triangular {
                min,
                max,
                fc,
                left_scale,
                right_scale,
            } => {
                let u = rng.next_unit_f64();
                if u < fc {
                    min + (u * left_scale).sqrt()
                } else {
                    max - ((1.0 - u) * right_scale).sqrt()
                }
            }
            Self::Pert {
                min,
                range,
                alpha,
                beta,
            } => {
                let gx = sample_gamma_mt(rng, alpha);
                let gy = sample_gamma_mt(rng, beta);
                let denom = gx + gy;
                let frac = if denom > 0.0 { gx / denom } else { 0.5 };
                min + range * frac.clamp(0.0, 1.0)
            }
        }
    }
}

fn compile_distribution(
    task_id: &str,
    planned_duration: f64,
    dist: DurationDistribution,
) -> Result<CompiledDist, TimeLinerError> {
    match dist {
        DurationDistribution::Fixed => Ok(CompiledDist::Fixed(planned_duration)),
        DurationDistribution::Triangular {
            min_days,
            mode_days,
            max_days,
        } => {
            if !min_days.is_finite()
                || !mode_days.is_finite()
                || !max_days.is_finite()
                || min_days < 0.0
                || min_days > mode_days
                || mode_days > max_days
            {
                return Err(TimeLinerError::InvalidInput(format!(
                    "task '{task_id}' invalid Triangular({min_days}, {mode_days}, {max_days})"
                )));
            }
            let range = max_days - min_days;
            if range <= 1e-12 {
                return Ok(CompiledDist::Fixed(mode_days));
            }
            Ok(CompiledDist::Triangular {
                min: min_days,
                max: max_days,
                fc: (mode_days - min_days) / range,
                left_scale: range * (mode_days - min_days),
                right_scale: range * (max_days - mode_days),
            })
        }
        DurationDistribution::Pert {
            min_days,
            mode_days,
            max_days,
            lambda,
        } => {
            if !min_days.is_finite()
                || !mode_days.is_finite()
                || !max_days.is_finite()
                || !lambda.is_finite()
                || min_days < 0.0
                || min_days > mode_days
                || mode_days > max_days
                || lambda <= 0.0
            {
                return Err(TimeLinerError::InvalidInput(format!(
                    "task '{task_id}' invalid Pert({min_days}, {mode_days}, {max_days}, lambda={lambda})"
                )));
            }
            let range = max_days - min_days;
            if range <= 1e-12 {
                return Ok(CompiledDist::Fixed(mode_days));
            }
            let alpha_shape = 1.0 + lambda * (mode_days - min_days) / range;
            let beta_shape = 1.0 + lambda * (max_days - mode_days) / range;
            Ok(CompiledDist::Pert {
                min: min_days,
                range,
                alpha: GammaParams::from_shape_ge_one(alpha_shape),
                beta: GammaParams::from_shape_ge_one(beta_shape),
            })
        }
    }
}

struct SplitMix64 {
    state: u64,
    spare_normal: Option<f64>,
}

impl SplitMix64 {
    const fn new(seed: u64) -> Self {
        Self {
            state: seed,
            spare_normal: None,
        }
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    #[inline]
    fn next_unit_f64(&mut self) -> f64 {
        const SCALE: f64 = 1.0 / ((1_u64 << 53) as f64);
        ((self.next_u64() >> 11) as f64) * SCALE
    }

    #[inline]
    fn next_open_unit_f64(&mut self) -> f64 {
        const SCALE: f64 = 1.0 / (((1_u64 << 53) + 1) as f64);
        (((self.next_u64() >> 11) + 1) as f64) * SCALE
    }

    fn next_standard_normal(&mut self) -> f64 {
        if let Some(spare) = self.spare_normal.take() {
            return spare;
        }
        let u1 = self.next_open_unit_f64();
        let u2 = self.next_unit_f64();
        let r = (-2.0 * u1.ln()).sqrt();
        let theta = std::f64::consts::TAU * u2;
        let z0 = r * theta.cos();
        let z1 = r * theta.sin();
        self.spare_normal = Some(z1);
        z0
    }
}

fn sample_gamma_mt(rng: &mut SplitMix64, params: GammaParams) -> f64 {
    for _ in 0..10_000 {
        let x = rng.next_standard_normal();
        let v_root = 1.0 + params.c * x;
        if v_root <= 0.0 {
            continue;
        }
        let v = v_root * v_root * v_root;
        let u = rng.next_open_unit_f64();
        let x2 = x * x;
        if u < 1.0 - 0.0331 * x2 * x2 {
            return params.d * v;
        }
        if u.ln() < 0.5 * x2 + params.d * (1.0 - v + v.ln()) {
            return params.d * v;
        }
    }
    params.d
}

fn forward_pass_dense(
    graph: &CompiledMonteCarloGraph,
    durs: &[f64],
    es: &mut [f64],
    ef: &mut [f64],
) -> f64 {
    let mut proj_dur = 0.0_f64;
    for &u in &graph.topo_indices {
        let dur = durs[u];
        let mut start = 0.0_f64;
        let p_start = graph.pred_offsets[u];
        let p_end = graph.pred_offsets[u + 1];
        for &(p, kind, lag) in &graph.pred_edges[p_start..p_end] {
            let candidate = match kind {
                DependencyKind::FS => ef[p] + lag,
                DependencyKind::SS => es[p] + lag,
                DependencyKind::FF => ef[p] + lag - dur,
                DependencyKind::SF => es[p] + lag - dur,
            };
            if candidate > start {
                start = candidate;
            }
        }
        let finish = start + dur;
        es[u] = start;
        ef[u] = finish;
        if finish > proj_dur {
            proj_dur = finish;
        }
    }
    proj_dur
}

fn backward_pass_critical(
    graph: &CompiledMonteCarloGraph,
    durs: &[f64],
    proj_dur: f64,
    es: &[f64],
    lf: &mut [f64],
    ls: &mut [f64],
    crit_counts: &mut [u32],
) {
    for &u in graph.topo_indices.iter().rev() {
        let dur = durs[u];
        let mut finish = proj_dur;
        let s_start = graph.succ_offsets[u];
        let s_end = graph.succ_offsets[u + 1];
        for &(s, kind, lag) in &graph.succ_edges[s_start..s_end] {
            let bound = match kind {
                DependencyKind::FS => ls[s] - lag,
                DependencyKind::SS => ls[s] - lag + dur,
                DependencyKind::FF => lf[s] - lag,
                DependencyKind::SF => lf[s] - lag + dur,
            };
            if bound < finish {
                finish = bound;
            }
        }
        let start = finish - dur;
        lf[u] = finish;
        ls[u] = start;
        if (start - es[u]).abs() <= CRITICAL_FLOAT_TOL_DAYS {
            crit_counts[u] += 1;
        }
    }
}

fn linear_percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let pos = p.clamp(0.0, 1.0) * ((sorted.len() - 1) as f64);
    let lo = pos.floor() as usize;
    let hi = (lo + 1).min(sorted.len() - 1);
    let frac = pos - (lo as f64);
    sorted[lo] + frac * (sorted[hi] - sorted[lo])
}

struct SeriesStats {
    mean: f64,
    norm: f64,
}

impl SeriesStats {
    fn from_slice(values: &[f64]) -> Self {
        if values.len() < 2 {
            return Self {
                mean: values.first().copied().unwrap_or(0.0),
                norm: 0.0,
            };
        }
        let mean = values.iter().sum::<f64>() / (values.len() as f64);
        let ss: f64 = values
            .iter()
            .map(|&v| {
                let d = v - mean;
                d * d
            })
            .sum();
        Self {
            mean,
            norm: ss.sqrt(),
        }
    }
}

fn pearson_with_stats(xs: &[f64], ys: &[f64], y_stats: &SeriesStats) -> f64 {
    if xs.len() != ys.len() || xs.len() < 2 || y_stats.norm <= 1e-12 {
        return 0.0;
    }
    let x_mean = xs.iter().sum::<f64>() / (xs.len() as f64);
    let mut cov = 0.0_f64;
    let mut x_ss = 0.0_f64;
    for (&x, &y) in xs.iter().zip(ys.iter()) {
        let dx = x - x_mean;
        let dy = y - y_stats.mean;
        cov += dx * dy;
        x_ss += dx * dx;
    }
    let x_norm = x_ss.sqrt();
    if x_norm <= 1e-12 {
        return 0.0;
    }
    (cov / (x_norm * y_stats.norm)).clamp(-1.0, 1.0)
}

fn average_ranks(values: &[f64]) -> Vec<f64> {
    let n = values.len();
    if n == 0 {
        return Vec::new();
    }
    let mut indexed: Vec<(f64, usize)> = values
        .iter()
        .enumerate()
        .map(|(idx, &v)| (v, idx))
        .collect();
    indexed.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));

    let mut ranks = vec![0.0_f64; n];
    let mut i = 0_usize;
    while i < n {
        let val = indexed[i].0;
        let mut j = i + 1;
        while j < n && indexed[j].0 == val {
            j += 1;
        }
        // 1-based average rank across tied group [i..j).
        let avg_rank = 0.5 * ((i + 1 + j) as f64);
        for item in &indexed[i..j] {
            ranks[item.1] = avg_rank;
        }
        i = j;
    }
    ranks
}

fn task_window(task: &ScheduleTask) -> (f64, f64, f64) {
    let start = task.planned_start_day;
    let end = if task.planned_end_day >= start
        && (task.planned_end_day > start || task.duration_days <= 0.0)
    {
        task.planned_end_day
    } else {
        start + task.duration_days.max(0.0)
    };
    let dur = (end - start).max(0.0);
    (start, end, dur)
}

fn task_cost_fraction(day: f64, start: f64, end: f64, dur: f64) -> f64 {
    if dur <= 1e-12 {
        if day >= start { 1.0 } else { 0.0 }
    } else if day <= start {
        0.0
    } else if day >= end {
        1.0
    } else {
        ((day - start) / dur).clamp(0.0, 1.0)
    }
}

fn evaluate_guid_state(day: f64, tasks: &[&ScheduleTask]) -> ElementTimelineState {
    let demolish_tasks: Vec<&ScheduleTask> = tasks
        .iter()
        .copied()
        .filter(|t| t.task_kind == TaskKind::Demolish)
        .collect();
    let construct_tasks: Vec<&ScheduleTask> = tasks
        .iter()
        .copied()
        .filter(|t| t.task_kind == TaskKind::Construct)
        .collect();
    let temp_tasks: Vec<&ScheduleTask> = tasks
        .iter()
        .copied()
        .filter(|t| t.task_kind == TaskKind::Temporary)
        .collect();

    // Demolition transitions take precedence once demolition starts or completes.
    if !demolish_tasks.is_empty() {
        let mut any_demolishing: Option<f64> = None;
        let mut all_demolished = true;
        let mut any_started = false;
        for t in &demolish_tasks {
            let (s, e, dur) = task_window(t);
            if day < s {
                all_demolished = false;
            } else if dur > 1e-12 && day < e {
                any_started = true;
                all_demolished = false;
                let p = ((day - s) / dur).clamp(0.0, 1.0);
                any_demolishing = Some(any_demolishing.map_or(p, |prev| prev.max(p)));
            } else {
                any_started = true;
            }
        }
        if all_demolished && any_started {
            return ElementTimelineState::Demolished;
        }
        if let Some(progress) = any_demolishing {
            return ElementTimelineState::Demolishing { progress };
        }
    }

    if !construct_tasks.is_empty() {
        let mut min_start = f64::INFINITY;
        let mut all_built = true;
        let mut active_progress = 0.0_f64;
        let mut active_count = 0_usize;

        for t in &construct_tasks {
            let (s, e, dur) = task_window(t);
            min_start = min_start.min(s);
            if day < s {
                all_built = false;
            } else if dur > 1e-12 && day < e {
                all_built = false;
                active_progress += ((day - s) / dur).clamp(0.0, 1.0);
                active_count += 1;
            }
        }
        if day < min_start {
            return ElementTimelineState::Hidden;
        }
        if all_built {
            return ElementTimelineState::Built;
        }
        let progress = if active_count > 0 {
            (active_progress / (active_count as f64)).clamp(0.0, 1.0)
        } else {
            // Multiple construct tasks with a gap between them: partially built.
            let done = construct_tasks
                .iter()
                .filter(|t| {
                    let (_, e, _) = task_window(t);
                    day >= e
                })
                .count();
            (done as f64 / construct_tasks.len() as f64).clamp(0.0, 1.0)
        };
        return ElementTimelineState::Constructing { progress };
    }

    if !temp_tasks.is_empty() {
        let mut min_start = f64::INFINITY;
        let mut all_struck = true;
        for t in &temp_tasks {
            let (s, e, dur) = task_window(t);
            min_start = min_start.min(s);
            if day < s {
                all_struck = false;
            } else if dur > 1e-12 && day < e {
                return ElementTimelineState::Constructing {
                    progress: ((day - s) / dur).clamp(0.0, 1.0),
                };
            }
        }
        if day < min_start {
            return ElementTimelineState::Hidden;
        }
        if all_struck {
            return ElementTimelineState::Demolished;
        }
        return ElementTimelineState::Built;
    }

    // Only demolition task(s) exist and demolition hasn't started yet -> pre-existing standing element.
    ElementTimelineState::Built
}

fn task_matches_rule(task: &ScheduleTask, rule: &AutoAttachRule) -> bool {
    if let Some(ref tid) = rule.task_id
        && &task.id != tid
    {
        return false;
    }
    if let Some(ref pat) = rule.task_name_contains {
        let needle = pat.to_ascii_lowercase();
        let name_hit = task.name.to_ascii_lowercase().contains(&needle);
        let match_hit = task
            .rule_match
            .as_deref()
            .is_some_and(|m| m.to_ascii_lowercase().contains(&needle));
        if !name_hit && !match_hit {
            return false;
        }
    }
    rule.task_id.is_some() || rule.task_name_contains.is_some()
}

fn node_kind_str(kind: NodeKind) -> &'static str {
    match kind {
        NodeKind::Datum => "Datum",
        NodeKind::Parameter => "Parameter",
        NodeKind::SketchConstraint => "SketchConstraint",
        NodeKind::SolidFeature => "SolidFeature",
        NodeKind::Assembly => "Assembly",
        NodeKind::Opening => "Opening",
        NodeKind::Space => "Space",
    }
}

fn element_matches_rule(elem: &LinkedElement, rule: &AutoAttachRule) -> bool {
    if let Some(ref lvl) = rule.level {
        let hit = elem
            .level
            .as_deref()
            .is_some_and(|l| l.eq_ignore_ascii_case(lvl.trim()));
        if !hit {
            return false;
        }
    }
    if let Some(ref cat) = rule.category {
        let c = cat.trim();
        let cat_hit = elem
            .category
            .as_deref()
            .is_some_and(|ec| ec.eq_ignore_ascii_case(c))
            || node_kind_str(elem.kind).eq_ignore_ascii_case(c);
        if !cat_hit {
            return false;
        }
    }
    if let Some(ref sub) = rule.name_contains {
        let needle = sub.trim().to_ascii_lowercase();
        if !elem.name.to_ascii_lowercase().contains(&needle) {
            return false;
        }
    }
    true
}

fn element_matches_plain_pattern(
    link: &LinkedModel,
    elem: &LinkedElement,
    needle_lower: &str,
) -> bool {
    elem.name.to_ascii_lowercase().contains(needle_lower)
        || elem
            .category
            .as_deref()
            .is_some_and(|c| c.to_ascii_lowercase().contains(needle_lower))
        || elem
            .level
            .as_deref()
            .is_some_and(|l| l.to_ascii_lowercase().contains(needle_lower))
        || link
            .discipline
            .to_string()
            .to_ascii_lowercase()
            .contains(needle_lower)
}

fn parse_rule_match_expr(expr: &str) -> AutoAttachRule {
    let mut rule = AutoAttachRule::default();
    for part in expr.split([';', '&']) {
        let Some((raw_k, raw_v)) = part.split_once('=') else {
            continue;
        };
        let key = raw_k.trim().to_ascii_lowercase();
        let val = raw_v.trim();
        if val.is_empty() {
            continue;
        }
        match key.as_str() {
            "discipline" | "disc" => {
                rule.discipline = Some(parse_discipline_tag(val));
            }
            "level" | "storey" => {
                rule.level = Some(val.to_owned());
            }
            "category" | "cat" => {
                rule.category = Some(val.to_owned());
            }
            "name" | "name_contains" => {
                rule.name_contains = Some(val.to_owned());
            }
            _ => {}
        }
    }
    rule
}

fn parse_discipline_tag(raw: &str) -> DisciplineTag {
    match raw.trim().to_ascii_lowercase().as_str() {
        "architecture" | "arch" => DisciplineTag::Architecture,
        "structure" | "struct" => DisciplineTag::Structure,
        "mechanical" | "mech" | "hvac" | "mep" => DisciplineTag::Mechanical,
        "electrical" | "elec" => DisciplineTag::Electrical,
        "plumbing" | "plumb" => DisciplineTag::Plumbing,
        "fire" => DisciplineTag::Fire,
        "civil" => DisciplineTag::Civil,
        _ => DisciplineTag::Other(raw.trim().to_owned()),
    }
}

// ---------------------------------------------------------------------------
// Parsing Helpers (CSV, ISO-8601 Dates/Durations, MS Project XML)
// ---------------------------------------------------------------------------

fn local_xml_name(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

fn xml_child<'a>(parent: &'a XmlElem, local_name: &str) -> Option<&'a XmlElem> {
    parent
        .children
        .iter()
        .find(|c| local_xml_name(&c.name) == local_name)
}

fn xml_child_text(parent: &XmlElem, local_name: &str) -> Option<String> {
    xml_child(parent, local_name).map(|c| c.text.clone())
}

fn parse_task_kind(raw: &str, line_no: usize) -> Result<TaskKind, TimeLinerError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "construct" | "construction" => Ok(TaskKind::Construct),
        "demolish" | "demolition" => Ok(TaskKind::Demolish),
        "temporary" | "temp" => Ok(TaskKind::Temporary),
        other => Err(TimeLinerError::InvalidInput(format!(
            "line {line_no}: unknown task kind '{other}'"
        ))),
    }
}

fn parse_csv_predecessors(
    raw: &str,
    line_no: usize,
) -> Result<Vec<TaskDependency>, TimeLinerError> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let mut deps = Vec::new();
    for token in raw.split([';', ',', '|']) {
        let t = token.trim();
        if t.is_empty() {
            continue;
        }
        deps.push(parse_predecessor_token(t, line_no)?);
    }
    Ok(deps)
}

fn parse_predecessor_token(token: &str, line_no: usize) -> Result<TaskDependency, TimeLinerError> {
    if let Some((pred_id, spec)) = token.split_once(':') {
        let pred = pred_id.trim();
        if pred.is_empty() {
            return Err(TimeLinerError::InvalidInput(format!(
                "CSV line {line_no}: empty predecessor id in '{token}'"
            )));
        }
        let (kind, lag_days) = parse_dep_kind_and_lag(spec.trim(), line_no)?;
        return Ok(TaskDependency {
            predecessor_id: pred.to_owned(),
            kind,
            lag_days,
        });
    }

    // Also support numeric MS-Project shorthand like "1FS+2" or "2SS-1d".
    let bytes = token.as_bytes();
    let digit_end = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if digit_end > 0 && digit_end < bytes.len() {
        let pred = &token[..digit_end];
        let rest = &token[digit_end..];
        if rest.len() >= 2
            && matches!(
                rest[..2].to_ascii_uppercase().as_str(),
                "FS" | "SS" | "FF" | "SF"
            )
        {
            let (kind, lag_days) = parse_dep_kind_and_lag(rest, line_no)?;
            return Ok(TaskDependency {
                predecessor_id: pred.to_owned(),
                kind,
                lag_days,
            });
        }
    }

    Ok(TaskDependency {
        predecessor_id: token.to_owned(),
        kind: DependencyKind::FS,
        lag_days: 0.0,
    })
}

fn parse_dep_kind_and_lag(
    spec: &str,
    line_no: usize,
) -> Result<(DependencyKind, f64), TimeLinerError> {
    if spec.is_empty() {
        return Ok((DependencyKind::FS, 0.0));
    }
    let (kind, lag_part) = if spec.len() >= 2 {
        match spec[..2].to_ascii_uppercase().as_str() {
            "FS" => (DependencyKind::FS, spec[2..].trim()),
            "SS" => (DependencyKind::SS, spec[2..].trim()),
            "FF" => (DependencyKind::FF, spec[2..].trim()),
            "SF" => (DependencyKind::SF, spec[2..].trim()),
            _ => (DependencyKind::FS, spec),
        }
    } else {
        (DependencyKind::FS, spec)
    };

    if lag_part.is_empty() {
        return Ok((kind, 0.0));
    }
    let clean_lag = lag_part
        .strip_suffix('d')
        .or_else(|| lag_part.strip_suffix('D'))
        .unwrap_or(lag_part);
    let lag_days: f64 = clean_lag.parse().map_err(|err| {
        TimeLinerError::InvalidInput(format!(
            "CSV line {line_no}: invalid predecessor lag '{lag_part}': {err}"
        ))
    })?;
    Ok((kind, lag_days))
}

fn parse_csv_line(line: &str) -> Result<Vec<String>, String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut chars = line.chars().peekable();
    let mut in_quotes = false;
    let mut field_started = false;

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    let _ = chars.next();
                    current.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                current.push(ch);
            }
        } else {
            match ch {
                '"' if !field_started => {
                    in_quotes = true;
                    field_started = true;
                }
                '"' => {
                    return Err("unexpected quote inside unquoted field".to_owned());
                }
                ',' => {
                    fields.push(std::mem::take(&mut current));
                    field_started = false;
                }
                other => {
                    current.push(other);
                    field_started = true;
                }
            }
        }
    }
    if in_quotes {
        return Err("unterminated quoted field".to_owned());
    }
    fields.push(current);
    Ok(fields)
}

fn parse_ms_duration_days(raw: &str, hours_per_day: f64) -> Result<f64, TimeLinerError> {
    let s = raw.trim();
    if let Ok(days) = s.parse::<f64>()
        && days.is_finite()
        && days >= 0.0
    {
        return Ok(days);
    }
    let Some(body) = s.strip_prefix('P') else {
        return Err(TimeLinerError::InvalidInput(format!(
            "invalid ISO-8601 duration '{raw}'"
        )));
    };
    let (date_part, time_part) = body.split_once('T').unwrap_or((body, ""));
    let mut days = 0.0_f64;

    if !date_part.is_empty() {
        let mut num_start = 0_usize;
        for (idx, ch) in date_part.char_indices() {
            if ch.is_ascii_alphabetic() {
                let val: f64 = date_part[num_start..idx].parse().map_err(|err| {
                    TimeLinerError::InvalidInput(format!("invalid duration '{raw}': {err}"))
                })?;
                match ch {
                    'Y' => days += val * 365.0,
                    'M' => days += val * 30.0,
                    'W' => days += val * 7.0,
                    'D' => days += val,
                    other => {
                        return Err(TimeLinerError::InvalidInput(format!(
                            "unsupported duration unit '{other}' in '{raw}'"
                        )));
                    }
                }
                num_start = idx + 1;
            }
        }
    }

    if !time_part.is_empty() {
        let mut num_start = 0_usize;
        for (idx, ch) in time_part.char_indices() {
            if ch.is_ascii_alphabetic() {
                let val: f64 = time_part[num_start..idx].parse().map_err(|err| {
                    TimeLinerError::InvalidInput(format!("invalid duration '{raw}': {err}"))
                })?;
                match ch {
                    'H' => days += val / hours_per_day,
                    'M' => days += val / (hours_per_day * 60.0),
                    'S' => days += val / (hours_per_day * 3600.0),
                    other => {
                        return Err(TimeLinerError::InvalidInput(format!(
                            "unsupported time duration unit '{other}' in '{raw}'"
                        )));
                    }
                }
                num_start = idx + 1;
            }
        }
    }

    Ok(days)
}

fn parse_iso_datetime_days(raw: &str) -> Result<f64, TimeLinerError> {
    let trimmed = raw.trim().trim_end_matches('Z');
    let (date_str, time_str) = trimmed
        .split_once('T')
        .or_else(|| trimmed.split_once(' '))
        .unwrap_or((trimmed, "00:00:00"));

    let mut dparts = date_str.split('-');
    let year: i64 = dparts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| TimeLinerError::InvalidInput(format!("invalid date '{raw}'")))?;
    let month: u32 = dparts
        .next()
        .and_then(|s| s.parse().ok())
        .filter(|&m| (1..=12).contains(&m))
        .ok_or_else(|| TimeLinerError::InvalidInput(format!("invalid month in '{raw}'")))?;
    let day: u32 = dparts
        .next()
        .and_then(|s| s.parse().ok())
        .filter(|&d| (1..=31).contains(&d))
        .ok_or_else(|| TimeLinerError::InvalidInput(format!("invalid day in '{raw}'")))?;

    let time_clean = time_str.split_once(['+', '-']).map_or(time_str, |(t, _)| t);
    let mut tparts = time_clean.split(':');
    let hour: f64 = tparts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
    let min: f64 = tparts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
    let sec: f64 = tparts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);

    let civil_days = days_from_civil(year, month, day) as f64;
    let frac = (hour * 3600.0 + min * 60.0 + sec) / 86_400.0;
    Ok(civil_days + frac)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y_adj = y - i64::from(m <= 2);
    let era = y_adj.div_euclid(400);
    let yoe = y_adj.rem_euclid(400);
    let m_adj = i64::from(m) + if m > 2 { -3 } else { 9 };
    let doy = (153 * m_adj + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use aecr_pig::{ElementGuid, NodeKind, SharedCoordinates};

    use super::{
        AutoAttachRule, DependencyKind, DurationDistribution, ElementTimelineState,
        MonteCarloConfig, ScheduleTask, TaskDependency, TaskKind, TaskProgressRecord,
        TimeLinerError, TimeLinerSchedule,
    };
    use crate::coordination::{
        DisciplineTag, LinkedElement, LinkedModel, NarrowGeometry, OrientedBox,
    };

    fn test_err(msg: impl Into<String>) -> TimeLinerError {
        TimeLinerError::InvalidInput(msg.into())
    }

    #[test]
    fn cpm_critical_path_float_and_all_dependency_kinds() -> Result<(), TimeLinerError> {
        let mut sched = TimeLinerSchedule::new("CPM Verification");
        // Critical chain: A (4d) -> FS -> B (6d) -> FS -> D (5d) = 15d.
        // Parallel branch: A (4d) -> SS+1 -> C (3d) -> FF+0 -> D (early finish C = 4d -> float = 11d!).
        sched.add_task(ScheduleTask {
            id: "A".to_owned(),
            name: "Site Prep".to_owned(),
            duration_days: 4.0,
            planned_cost: 10_000.0,
            ..ScheduleTask::default()
        })?;
        sched.add_task(ScheduleTask {
            id: "B".to_owned(),
            name: "Foundations".to_owned(),
            duration_days: 6.0,
            dependencies: vec![TaskDependency {
                predecessor_id: "A".to_owned(),
                kind: DependencyKind::FS,
                lag_days: 0.0,
            }],
            planned_cost: 30_000.0,
            ..ScheduleTask::default()
        })?;
        sched.add_task(ScheduleTask {
            id: "C".to_owned(),
            name: "Temp Fencing".to_owned(),
            duration_days: 3.0,
            dependencies: vec![TaskDependency {
                predecessor_id: "A".to_owned(),
                kind: DependencyKind::SS,
                lag_days: 1.0,
            }],
            task_kind: TaskKind::Temporary,
            planned_cost: 5_000.0,
            ..ScheduleTask::default()
        })?;
        sched.add_task(ScheduleTask {
            id: "D".to_owned(),
            name: "Superstructure".to_owned(),
            duration_days: 5.0,
            dependencies: vec![
                TaskDependency {
                    predecessor_id: "B".to_owned(),
                    kind: DependencyKind::FS,
                    lag_days: 0.0,
                },
                TaskDependency {
                    predecessor_id: "C".to_owned(),
                    kind: DependencyKind::FF,
                    lag_days: 0.0,
                },
            ],
            planned_cost: 55_000.0,
            ..ScheduleTask::default()
        })?;

        let cpm = sched.apply_cpm()?;
        assert!((cpm.project_duration_days - 15.0).abs() < 1e-9);
        assert_eq!(cpm.critical_path, vec!["A", "B", "D"]);

        let tc = cpm
            .tasks
            .get("C")
            .ok_or_else(|| test_err("missing CPM result for C"))?;
        assert!((tc.early_start - 1.0).abs() < 1e-9);
        assert!((tc.early_finish - 4.0).abs() < 1e-9);
        assert!((tc.late_finish - 15.0).abs() < 1e-9);
        assert!((tc.total_float - 11.0).abs() < 1e-9);
        assert!(!tc.is_critical);

        let tb = cpm
            .tasks
            .get("B")
            .ok_or_else(|| test_err("missing CPM result for B"))?;
        assert!(tb.is_critical);
        assert!(tb.total_float.abs() < 1e-9);
        Ok(())
    }

    #[test]
    fn cpm_rejects_cycles_cleanly() -> Result<(), TimeLinerError> {
        let mut sched = TimeLinerSchedule::new("Cyclic");
        sched.add_task(ScheduleTask {
            id: "T1".to_owned(),
            name: "One".to_owned(),
            duration_days: 3.0,
            dependencies: vec![TaskDependency {
                predecessor_id: "T2".to_owned(),
                kind: DependencyKind::FS,
                lag_days: 0.0,
            }],
            ..ScheduleTask::default()
        })?;
        sched.add_task(ScheduleTask {
            id: "T2".to_owned(),
            name: "Two".to_owned(),
            duration_days: 5.0,
            dependencies: vec![TaskDependency {
                predecessor_id: "T1".to_owned(),
                kind: DependencyKind::SS,
                lag_days: 0.0,
            }],
            ..ScheduleTask::default()
        })?;
        sched.add_task(ScheduleTask {
            id: "T3".to_owned(),
            name: "Trailing".to_owned(),
            duration_days: 2.0,
            dependencies: vec![TaskDependency {
                predecessor_id: "T2".to_owned(),
                kind: DependencyKind::FS,
                lag_days: 0.0,
            }],
            ..ScheduleTask::default()
        })?;

        let err = sched.solve_cpm();
        match err {
            Err(TimeLinerError::CyclicDependency { cycle_tasks }) => {
                assert_eq!(cycle_tasks, vec!["T1", "T2"]);
            }
            other => {
                return Err(test_err(format!(
                    "expected CyclicDependency, got {other:?}"
                )));
            }
        }
        Ok(())
    }

    #[test]
    fn csv_ms_project_xml_and_primavera_xer_importers() -> Result<(), TimeLinerError> {
        // 1. CSV importer
        let csv = "\
id,name,duration_days,predecessors,kind,cost,rule_match
T1,\"Excavation, Phase 1\",5,,Construct,20000,category=Wall
T2,Shoring,4,T1:SS+1,Temporary,8000,SHORE
T3,Concrete Frame,10,T1;T2:FS+2,Construct,72000,discipline=Structure;category=Beam
T4,Old Shed Removal,2,T1,Demolish,5000,SHED
";
        let csv_sched = TimeLinerSchedule::from_csv(csv)?;
        assert_eq!(csv_sched.tasks.len(), 4);
        assert!((csv_sched.total_planned_cost() - 105_000.0).abs() < 1e-9);
        let csv_cpm = csv_sched.solve_cpm()?;
        // T1: [0..5], T2: [1..5], T3: max(5, 5+2)=7..17, T4: [5..7].
        assert!((csv_cpm.project_duration_days - 17.0).abs() < 1e-9);

        // 2. MS Project XML importer
        let ms_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<Project xmlns="http://schemas.microsoft.com/project">
  <Title>Tower A Schedule</Title>
  <MinutesPerDay>480</MinutesPerDay>
  <StartDate>2026-01-01T08:00:00</StartDate>
  <Tasks>
    <Task>
      <UID>0</UID>
      <Name>Project Summary</Name>
      <Summary>1</Summary>
      <Duration>PT120H0M0S</Duration>
    </Task>
    <Task>
      <UID>1</UID>
      <WBS>1.1</WBS>
      <Name>Substructure</Name>
      <Summary>0</Summary>
      <Start>2026-01-01T08:00:00</Start>
      <Finish>2026-01-06T08:00:00</Finish>
      <Duration>PT40H0M0S</Duration>
      <Cost>40000</Cost>
    </Task>
    <Task>
      <UID>2</UID>
      <WBS>1.2</WBS>
      <Name>Steel Frame</Name>
      <Summary>0</Summary>
      <Start>2026-01-07T08:00:00</Start>
      <Finish>2026-01-17T08:00:00</Finish>
      <Duration>PT80H0M0S</Duration>
      <Cost>60000</Cost>
      <PredecessorLink>
        <PredecessorUID>1</PredecessorUID>
        <Type>1</Type>
        <LinkLag>4800</LinkLag>
      </PredecessorLink>
    </Task>
  </Tasks>
</Project>"#;
        let xml_sched = TimeLinerSchedule::from_ms_project_xml(ms_xml)?;
        assert_eq!(xml_sched.name, "Tower A Schedule");
        assert_eq!(xml_sched.tasks.len(), 2);
        assert!((xml_sched.total_planned_cost() - 100_000.0).abs() < 1e-9);
        let t2_xml = xml_sched
            .task("2")
            .ok_or_else(|| test_err("missing XML task 2"))?;
        assert!((t2_xml.duration_days - 10.0).abs() < 1e-9);
        assert_eq!(t2_xml.dependencies.len(), 1);
        assert!((t2_xml.dependencies[0].lag_days - 1.0).abs() < 1e-9);
        let xml_cpm = xml_sched.solve_cpm()?;
        // 5d + 1d lag + 10d = 16d.
        assert!((xml_cpm.project_duration_days - 16.0).abs() < 1e-9);

        // 3. Primavera P6 XER importer
        let xer = "\
ERMHDR\t22.12\t2026-01-01\tProject\tadmin
%T\tPROJECT
%F\tproj_id\tproj_short_name\tplan_start_date
%R\t10\tTOWER-P6\t2026-02-01 08:00
%T\tPROJWBS
%F\twbs_id\twbs_short_name\twbs_name
%R\t100\t1.1\tPiling
%R\t101\t1.2\tCore Wall
%T\tTASK
%F\ttask_id\twbs_id\ttask_code\ttask_name\ttask_type\ttarget_drtn_hr_cnt\ttarget_start_date\ttarget_end_date
%R\t1001\t100\tA1000\tBored Piles\tTT_Task\t40.0\t2026-02-01 08:00\t2026-02-06 08:00
%R\t1002\t101\tA1010\tCore Slipform\tTT_Task\t80.0\t2026-02-06 08:00\t2026-02-16 08:00
%T\tTASKPRED
%F\ttask_pred_id\ttask_id\tpred_task_id\tpred_type\tlag_hr_cnt
%R\t5001\t1002\t1001\tPR_FS\t0.0
%T\tTASKRSRC
%F\ttaskrsrc_id\ttask_id\ttarget_cost
%R\t9001\t1001\t25000.0
%R\t9002\t1002\t75000.0
%E
";
        let xer_sched = TimeLinerSchedule::from_primavera_xer(xer)?;
        assert_eq!(xer_sched.name, "TOWER-P6");
        assert_eq!(xer_sched.tasks.len(), 2);
        assert!((xer_sched.total_planned_cost() - 100_000.0).abs() < 1e-9);
        let t1002 = xer_sched
            .task("1002")
            .ok_or_else(|| test_err("missing XER task 1002"))?;
        assert_eq!(t1002.wbs, "1.2");
        assert!((t1002.duration_days - 10.0).abs() < 1e-9);
        assert_eq!(t1002.dependencies[0].kind, DependencyKind::FS);
        let xer_cpm = xer_sched.solve_cpm()?;
        assert!((xer_cpm.project_duration_days - 15.0).abs() < 1e-9);
        Ok(())
    }

    #[test]
    fn auto_attach_4d_frame_transitions_and_5d_scurve_reconciliation() -> Result<(), TimeLinerError>
    {
        let beam_guid = ElementGuid::from_seed(b"tl-beam-l01");
        let pipe_guid = ElementGuid::from_seed(b"tl-pipe-l01");
        let old_wall_guid = ElementGuid::from_seed(b"tl-old-wall");
        let scaffold_guid = ElementGuid::from_seed(b"tl-temp-scaffold");

        let make_elem = |guid: ElementGuid, name: &str, cat: &str, lvl: &str| {
            LinkedElement::from_narrow_geometry(
                guid,
                name,
                NodeKind::SolidFeature,
                Some(cat.to_owned()),
                Some(lvl.to_owned()),
                1.0,
                NarrowGeometry::OrientedBox(OrientedBox::from_aabb(
                    [0.0, 0.0, 0.0],
                    [1.0, 1.0, 1.0],
                )),
            )
        };

        let links = vec![
            LinkedModel {
                id: "LINK-STRUCT".to_owned(),
                name: "Structure".to_owned(),
                discipline: DisciplineTag::Structure,
                revision: 1,
                shared_coords: SharedCoordinates::default(),
                elements: vec![
                    make_elem(beam_guid.clone(), "BEAM-B101", "Beam", "Level 01"),
                    make_elem(
                        scaffold_guid.clone(),
                        "SCAFFOLD-01",
                        "Falsework",
                        "Level 01",
                    ),
                ],
            },
            LinkedModel {
                id: "LINK-ARCH".to_owned(),
                name: "Architecture".to_owned(),
                discipline: DisciplineTag::Architecture,
                revision: 1,
                shared_coords: SharedCoordinates::default(),
                elements: vec![make_elem(
                    old_wall_guid.clone(),
                    "EXIST-WALL-01",
                    "Wall",
                    "Level 01",
                )],
            },
            LinkedModel {
                id: "LINK-MEP".to_owned(),
                name: "MEP".to_owned(),
                discipline: DisciplineTag::Mechanical,
                revision: 1,
                shared_coords: SharedCoordinates::default(),
                elements: vec![make_elem(
                    pipe_guid.clone(),
                    "PIPE-CHW-01",
                    "Pipe",
                    "Level 01",
                )],
            },
        ];

        let mut sched = TimeLinerSchedule::new("4D/5D Sim");
        sched.add_task(ScheduleTask {
            id: "DEMO".to_owned(),
            name: "Demolish Existing Wall".to_owned(),
            duration_days: 4.0,
            task_kind: TaskKind::Demolish,
            planned_cost: 12_000.0,
            ..ScheduleTask::default()
        })?;
        sched.add_task(ScheduleTask {
            id: "TEMP".to_owned(),
            name: "Erect Shoring".to_owned(),
            duration_days: 6.0,
            dependencies: vec![TaskDependency {
                predecessor_id: "DEMO".to_owned(),
                kind: DependencyKind::FS,
                lag_days: 0.0,
            }],
            task_kind: TaskKind::Temporary,
            planned_cost: 8_000.0,
            ..ScheduleTask::default()
        })?;
        sched.add_task(ScheduleTask {
            id: "BEAMS".to_owned(),
            name: "Install Level 01 Beams".to_owned(),
            duration_days: 10.0,
            dependencies: vec![TaskDependency {
                predecessor_id: "DEMO".to_owned(),
                kind: DependencyKind::FS,
                lag_days: 0.0,
            }],
            task_kind: TaskKind::Construct,
            planned_cost: 50_000.0,
            ..ScheduleTask::default()
        })?;
        sched.add_task(ScheduleTask {
            id: "PIPES".to_owned(),
            name: "Install Chilled Water Pipe".to_owned(),
            duration_days: 8.0,
            dependencies: vec![TaskDependency {
                predecessor_id: "BEAMS".to_owned(),
                kind: DependencyKind::FS,
                lag_days: 0.0,
            }],
            task_kind: TaskKind::Construct,
            planned_cost: 30_000.0,
            ..ScheduleTask::default()
        })?;

        let cpm = sched.apply_cpm()?;
        assert!((cpm.project_duration_days - 22.0).abs() < 1e-9);

        let attached = sched.auto_attach_rules(
            &links,
            &[
                AutoAttachRule {
                    task_id: Some("DEMO".to_owned()),
                    discipline: Some(DisciplineTag::Architecture),
                    category: Some("Wall".to_owned()),
                    ..AutoAttachRule::default()
                },
                AutoAttachRule {
                    task_id: Some("TEMP".to_owned()),
                    name_contains: Some("SCAFFOLD".to_owned()),
                    ..AutoAttachRule::default()
                },
                AutoAttachRule {
                    task_id: Some("BEAMS".to_owned()),
                    discipline: Some(DisciplineTag::Structure),
                    level: Some("Level 01".to_owned()),
                    category: Some("Beam".to_owned()),
                    ..AutoAttachRule::default()
                },
                AutoAttachRule {
                    task_id: Some("PIPES".to_owned()),
                    discipline: Some(DisciplineTag::Mechanical),
                    name_contains: Some("chw".to_owned()),
                    ..AutoAttachRule::default()
                },
            ],
        );
        assert_eq!(attached, 4);

        // Day 2: DEMO (0..4) at 50% -> old_wall Demolishing{0.5}; beams/pipes/temp Hidden; cost = 6000.
        let f2 = sched.evaluate_at_day(2.0);
        assert_eq!(f2.active_task_ids, vec!["DEMO"]);
        assert_eq!(
            f2.element_states.get(&old_wall_guid),
            Some(&ElementTimelineState::Demolishing { progress: 0.5 })
        );
        assert_eq!(
            f2.element_states.get(&beam_guid),
            Some(&ElementTimelineState::Hidden)
        );
        assert!((f2.cumulative_cost - 6_000.0).abs() < 1e-6);

        // Day 9: DEMO finished (Demolished); TEMP (4..10) at 5/6; BEAMS (4..14) at 0.5; PIPES Hidden.
        let f9 = sched.evaluate_at_day(9.0);
        assert_eq!(
            f9.element_states.get(&old_wall_guid),
            Some(&ElementTimelineState::Demolished)
        );
        assert_eq!(
            f9.element_states.get(&beam_guid),
            Some(&ElementTimelineState::Constructing { progress: 0.5 })
        );
        assert_eq!(
            f9.element_states.get(&pipe_guid),
            Some(&ElementTimelineState::Hidden)
        );
        assert_eq!(f9.active_task_ids, vec!["TEMP", "BEAMS"]);

        // Day 18: TEMP removed (Demolished); BEAMS Built; PIPES (14..22) at 0.5.
        let f18 = sched.evaluate_at_day(18.0);
        assert_eq!(
            f18.element_states.get(&scaffold_guid),
            Some(&ElementTimelineState::Demolished)
        );
        assert_eq!(
            f18.element_states.get(&beam_guid),
            Some(&ElementTimelineState::Built)
        );
        assert_eq!(
            f18.element_states.get(&pipe_guid),
            Some(&ElementTimelineState::Constructing { progress: 0.5 })
        );

        // Day 22: project complete -> PIPES Built, cumulative cost = 100,000.
        let f22 = sched.evaluate_at_day(22.0);
        assert_eq!(
            f22.element_states.get(&pipe_guid),
            Some(&ElementTimelineState::Built)
        );
        assert!((f22.cumulative_cost - 100_000.0).abs() < 1e-6);

        // 5D S-Curve with non-divisible step (5.0 days into 22.0d duration) must reconcile 100%.
        let scurve = sched.compute_cost_s_curve(5.0);
        assert_eq!(scurve.len(), 6); // days 0, 5, 10, 15, 20, 22
        let sum_periods: f64 = scurve.iter().map(|p| p.period_cost).sum();
        let total_cost = sched.total_planned_cost();
        assert!((sum_periods - total_cost).abs() <= 1e-6);
        let last = scurve
            .last()
            .ok_or_else(|| test_err("expected non-empty S-curve"))?;
        assert!((last.day - 22.0).abs() < 1e-9);
        assert!((last.cumulative_cost - total_cost).abs() <= 1e-6);
        assert!((last.percent_complete - 100.0).abs() <= 1e-6);

        Ok(())
    }

    #[test]
    fn csv_rule_match_sf_lag_full_lifecycle_and_error_cases() -> Result<(), TimeLinerError> {
        let csv = "\
id,name,duration_days,predecessors,kind,cost,rule_match
PREP,Site Mobilization,6,,Construct,12000,discipline=Structure;level=Level 01;category=Beam
STRIP,Strip Formwork,4,PREP:SF+10,Temporary,4000,SHORE
DEMO,Remove Temp Slab,2,PREP:FS+4,Demolish,4000,discipline=Structure;level=Level 01;category=Beam
";
        let mut sched = TimeLinerSchedule::from_csv(csv)?;
        let cpm = sched.solve_cpm()?;
        // PREP: [0..6], STRIP: SF+10 on PREP(ES=0) -> EF=10 -> ES=6..10, DEMO: [10..12].
        let strip = cpm
            .tasks
            .get("STRIP")
            .ok_or_else(|| test_err("missing STRIP"))?;
        assert!((strip.early_start - 6.0).abs() < 1e-9);
        assert!((strip.early_finish - 10.0).abs() < 1e-9);
        assert!((cpm.project_duration_days - 12.0).abs() < 1e-9);

        let beam_guid = ElementGuid::from_seed(b"csv-rule-beam");
        let links = vec![LinkedModel {
            id: "L-S".to_owned(),
            name: "Struct".to_owned(),
            discipline: DisciplineTag::Structure,
            revision: 1,
            shared_coords: SharedCoordinates::default(),
            elements: vec![LinkedElement::from_narrow_geometry(
                beam_guid.clone(),
                "BM-L01",
                NodeKind::SolidFeature,
                Some("Beam".to_owned()),
                Some("Level 01".to_owned()),
                1.0,
                NarrowGeometry::OrientedBox(OrientedBox::from_aabb(
                    [0.0, 0.0, 0.0],
                    [1.0, 1.0, 1.0],
                )),
            )],
        }];
        let attached = sched.auto_attach_rules(&links, &[]);
        // Attached to both PREP (Construct) and DEMO (Demolish).
        assert_eq!(attached, 2);
        assert_eq!(
            sched.evaluate_at_day(3.0).element_states.get(&beam_guid),
            Some(&ElementTimelineState::Constructing { progress: 0.5 })
        );
        assert_eq!(
            sched.evaluate_at_day(8.0).element_states.get(&beam_guid),
            Some(&ElementTimelineState::Built)
        );
        assert_eq!(
            sched.evaluate_at_day(11.0).element_states.get(&beam_guid),
            Some(&ElementTimelineState::Demolishing { progress: 0.5 })
        );
        assert_eq!(
            sched.evaluate_at_day(12.0).element_states.get(&beam_guid),
            Some(&ElementTimelineState::Demolished)
        );

        // Unknown predecessor & duplicate task ID rejection.
        let mut bad = TimeLinerSchedule::new("Bad");
        bad.add_task(ScheduleTask {
            id: "X".to_owned(),
            name: "X".to_owned(),
            duration_days: 1.0,
            dependencies: vec![TaskDependency {
                predecessor_id: "MISSING".to_owned(),
                kind: DependencyKind::FS,
                lag_days: 0.0,
            }],
            ..ScheduleTask::default()
        })?;
        assert!(matches!(
            bad.solve_cpm(),
            Err(TimeLinerError::UnknownPredecessor { .. })
        ));
        let dup_res = bad.add_task(ScheduleTask {
            id: "X".to_owned(),
            name: "Dup".to_owned(),
            duration_days: 1.0,
            ..ScheduleTask::default()
        });
        assert!(matches!(dup_res, Err(TimeLinerError::DuplicateTaskId(_))));

        // CSV with cycle parses cleanly and solve_cpm rejects with CyclicDependency.
        let cyclic_csv = "\
id,name,duration_days,predecessors,kind,cost,rule_match
A,One,2,B,Construct,100,
B,Two,2,A,Construct,100,
";
        let cyc_sched = TimeLinerSchedule::from_csv(cyclic_csv)?;
        assert!(matches!(
            cyc_sched.solve_cpm(),
            Err(TimeLinerError::CyclicDependency { .. })
        ));

        // Zero-duration milestone S-curve reconciles 100%.
        let mut ms = TimeLinerSchedule::new("Milestones");
        ms.add_task(ScheduleTask {
            id: "M0".to_owned(),
            name: "Deposit".to_owned(),
            duration_days: 0.0,
            planned_cost: 5_000.0,
            ..ScheduleTask::default()
        })?;
        let ms_curve = ms.compute_cost_s_curve(1.0);
        assert_eq!(ms_curve.len(), 1);
        assert!((ms_curve[0].cumulative_cost - 5_000.0).abs() <= 1e-6);
        assert!((ms_curve[0].period_cost - 5_000.0).abs() <= 1e-6);

        Ok(())
    }

    #[test]
    fn evm_algebraic_identities_and_input_validation() -> Result<(), TimeLinerError> {
        let mut sched = TimeLinerSchedule::new("EVM Test");
        sched.add_task(ScheduleTask {
            id: "T1".to_owned(),
            name: "Foundations".to_owned(),
            duration_days: 10.0,
            planned_cost: 100_000.0,
            ..ScheduleTask::default()
        })?;
        sched.add_task(ScheduleTask {
            id: "T2".to_owned(),
            name: "Structure".to_owned(),
            duration_days: 10.0,
            dependencies: vec![TaskDependency {
                predecessor_id: "T1".to_owned(),
                kind: DependencyKind::FS,
                lag_days: 0.0,
            }],
            planned_cost: 200_000.0,
            ..ScheduleTask::default()
        })?;
        let _ = sched.apply_cpm()?;

        // At status_day = 15.0: T1 is 100% planned (100k), T2 is 50% planned (100k) -> PV = 200k.
        // Actual progress: T1 100% (100k EV, 110k AC), T2 25% (50k EV, 90k AC) -> EV = 150k, AC = 200k.
        let snap = sched.compute_evm(
            15.0,
            &[
                TaskProgressRecord {
                    task_id: "T1".to_owned(),
                    percent_complete: 100.0,
                    actual_cost: 110_000.0,
                },
                TaskProgressRecord {
                    task_id: "T2".to_owned(),
                    percent_complete: 25.0,
                    actual_cost: 90_000.0,
                },
            ],
        )?;

        assert!((snap.status_day - 15.0).abs() < 1e-9);
        assert!((snap.bac - 300_000.0).abs() < 1e-6);
        assert!((snap.pv - 200_000.0).abs() < 1e-6);
        assert!((snap.ev - 150_000.0).abs() < 1e-6);
        assert!((snap.ac - 200_000.0).abs() < 1e-6);

        // Verify all algebraic EVM identities.
        assert!((snap.sv - (snap.ev - snap.pv)).abs() < 1e-9);
        assert!((snap.cv - (snap.ev - snap.ac)).abs() < 1e-9);
        assert!((snap.spi - (snap.ev / snap.pv)).abs() < 1e-9);
        assert!((snap.cpi - (snap.ev / snap.ac)).abs() < 1e-9);
        assert!((snap.eac - (snap.bac / snap.cpi)).abs() < 1e-6);
        assert!((snap.etc - (snap.eac - snap.ac)).abs() < 1e-6);
        assert!((snap.vac - (snap.bac - snap.eac)).abs() < 1e-6);

        // Reject invalid EVM inputs cleanly.
        assert!(sched.compute_evm(f64::NAN, &[]).is_err());
        assert!(
            sched
                .compute_evm(
                    5.0,
                    &[TaskProgressRecord {
                        task_id: "T1".to_owned(),
                        percent_complete: 105.0,
                        actual_cost: 100.0,
                    }]
                )
                .is_err()
        );
        assert!(
            sched
                .compute_evm(
                    5.0,
                    &[TaskProgressRecord {
                        task_id: "T1".to_owned(),
                        percent_complete: 50.0,
                        actual_cost: -1.0,
                    }]
                )
                .is_err()
        );
        assert!(
            sched
                .compute_evm(
                    5.0,
                    &[TaskProgressRecord {
                        task_id: "UNKNOWN".to_owned(),
                        percent_complete: 50.0,
                        actual_cost: 10.0,
                    }]
                )
                .is_err()
        );

        Ok(())
    }

    #[test]
    fn monte_carlo_tornado_sensitivity_and_500_task_10k_trial_determinism()
    -> Result<(), TimeLinerError> {
        // 1. Small network verifying PERT + Triangular tornado sensitivity ranking.
        let mut small = TimeLinerSchedule::new("Tornado Check");
        small.add_task(ScheduleTask {
            id: "CRIT_BIG".to_owned(),
            name: "Dominant Critical Task".to_owned(),
            duration_days: 20.0,
            ..ScheduleTask::default()
        })?;
        small.add_task(ScheduleTask {
            id: "CRIT_SMALL".to_owned(),
            name: "Minor Critical Task".to_owned(),
            duration_days: 5.0,
            dependencies: vec![TaskDependency {
                predecessor_id: "CRIT_BIG".to_owned(),
                kind: DependencyKind::FS,
                lag_days: 0.0,
            }],
            ..ScheduleTask::default()
        })?;
        small.add_task(ScheduleTask {
            id: "SLACK_BRANCH".to_owned(),
            name: "Parallel High-Float Task".to_owned(),
            duration_days: 3.0,
            ..ScheduleTask::default()
        })?;

        let mut dists = std::collections::BTreeMap::new();
        dists.insert(
            "CRIT_BIG".to_owned(),
            DurationDistribution::Pert {
                min_days: 10.0,
                mode_days: 20.0,
                max_days: 40.0,
                lambda: 4.0,
            },
        );
        dists.insert(
            "CRIT_SMALL".to_owned(),
            DurationDistribution::Triangular {
                min_days: 4.5,
                mode_days: 5.0,
                max_days: 5.5,
            },
        );
        dists.insert(
            "SLACK_BRANCH".to_owned(),
            DurationDistribution::Triangular {
                min_days: 1.0,
                mode_days: 3.0,
                max_days: 5.0,
            },
        );

        let small_cfg = MonteCarloConfig {
            seed: 12345,
            trials: 2_000,
            task_distributions: dists,
            default_relative_spread: 0.0,
        };
        let small_res = small.simulate_monte_carlo(&small_cfg)?;
        assert!((small_res.deterministic_duration_days - 25.0).abs() < 1e-9);
        assert!(small_res.min_duration_days <= small_res.p50_days);
        assert!(small_res.p50_days <= small_res.p80_days);
        assert!(small_res.p80_days <= small_res.p95_days);
        assert!(small_res.p95_days <= small_res.max_duration_days);
        let top = small_res
            .tornado_sensitivity
            .first()
            .ok_or_else(|| test_err("expected non-empty tornado sensitivity"))?;
        assert_eq!(top.task_id, "CRIT_BIG");
        assert!(top.spearman_rank_corr > 0.95);
        assert!(
            small_res
                .critical_frequency
                .get("CRIT_BIG")
                .copied()
                .unwrap_or(0.0)
                > 0.99
        );
        assert!(
            small_res
                .critical_frequency
                .get("SLACK_BRANCH")
                .copied()
                .unwrap_or(1.0)
                < 0.01
        );

        // 2. 500-task x 10,000-trial determinism and latency verification.
        let mut big = TimeLinerSchedule::new("Tower 500");
        for i in 0..500_usize {
            let mut deps = Vec::new();
            if i > 0 {
                deps.push(TaskDependency {
                    predecessor_id: format!("T{:03}", i - 1),
                    kind: DependencyKind::FS,
                    lag_days: 0.0,
                });
            }
            if i >= 5 && i % 5 == 0 {
                deps.push(TaskDependency {
                    predecessor_id: format!("T{:03}", i - 5),
                    kind: DependencyKind::SS,
                    lag_days: 1.0,
                });
            }
            big.add_task(ScheduleTask {
                id: format!("T{i:03}"),
                name: format!("Activity {i}"),
                duration_days: 2.0 + ((i % 7) as f64),
                dependencies: deps,
                planned_cost: 1_000.0,
                ..ScheduleTask::default()
            })?;
        }

        let big_cfg = MonteCarloConfig {
            seed: 2026_0500,
            trials: 10_000,
            task_distributions: std::collections::BTreeMap::new(),
            default_relative_spread: 0.2,
        };
        let t0 = std::time::Instant::now();
        let res_a = big.simulate_monte_carlo(&big_cfg)?;
        let elapsed_ms = t0.elapsed().as_millis();
        let res_b = big.simulate_monte_carlo(&big_cfg)?;

        assert_eq!(res_a, res_b);
        assert_eq!(res_a.trials, 10_000);
        assert_eq!(res_a.tornado_sensitivity.len(), 500);
        let budget_ms: u128 = if cfg!(debug_assertions) { 5_000 } else { 500 };
        assert!(
            elapsed_ms < budget_ms,
            "500-task x 10,000-trial simulation took {elapsed_ms} ms (budget {budget_ms} ms)"
        );

        Ok(())
    }
}
