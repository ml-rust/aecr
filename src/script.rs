//! Pure-Rust visual programming DAG engine for parametric AEC/BIM generation.
//!
//! Provides a JSON-serializable directed acyclic graph ([`ScriptGraph`]) of typed parametric
//! nodes ([`ScriptNodeKind`]), Kahn topological sorting with explicit cycle detection,
//! deterministic dirty-node incremental evaluation, and atomic transactional emission into
//! [`aecr_pig::CommandBus`].

use std::collections::{BTreeMap, BTreeSet};

use aecr_pig::{
    ActorId, Command, CommandBus, ContentHash, ElementGuid, NodeId, NodeKind, NodePayload, PigNode,
    Sha256Hasher, evaluate_param_formula,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default output port name used by single-output script nodes.
pub const DEFAULT_OUT_PORT: &str = "out";

/// Errors returned by visual programming DAG validation, evaluation, and PIG emission.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum ScriptError {
    /// Topological sort detected a cycle involving one or more nodes.
    #[error("cycle detected in script graph involving nodes: {nodes:?}")]
    CycleDetected {
        /// Sorted identifiers of nodes participating in or blocked by a cycle.
        nodes: Vec<String>,
    },

    /// Two or more nodes in the graph share the same identifier.
    #[error("duplicate script node id '{0}'")]
    DuplicateNodeId(String),

    /// An edge or dirty-node query references a node identifier absent from the graph.
    #[error("unknown script node id '{0}'")]
    UnknownNode(String),

    /// A required input port on a node has no connected upstream edge.
    #[error("node '{node_id}' is missing required input port '{port}'")]
    MissingInput {
        /// Identifier of the node missing the input.
        node_id: String,
        /// Name of the required input port.
        port: String,
    },

    /// A connected input port supplied a [`ScriptValue`] variant incompatible with the node.
    #[error("type mismatch on node '{node_id}' port '{port}': expected {expected}, got {actual}")]
    TypeMismatch {
        /// Identifier of the node where the mismatch occurred.
        node_id: String,
        /// Input port name.
        port: String,
        /// Description of the expected value type.
        expected: String,
        /// Description of the actual value type.
        actual: String,
    },

    /// Parametric formula evaluation via `aecr_pig::evaluate_param_formula` failed.
    #[error("formula error on node '{node_id}': {message}")]
    FormulaError {
        /// Identifier of the formula node.
        node_id: String,
        /// Underlying formula evaluation error message.
        message: String,
    },

    /// Node parameter validation or runtime evaluation failed.
    #[error("evaluation error on node '{node_id}': {message}")]
    EvaluationError {
        /// Identifier of the node where evaluation failed.
        node_id: String,
        /// Detailed error description.
        message: String,
    },

    /// JSON serialization or deserialization of a [`ScriptGraph`] failed.
    #[error("script JSON error: {0}")]
    Json(String),

    /// Emitting generated elements into [`CommandBus`] failed.
    #[error("command bus apply error: {0}")]
    CommandBus(String),
}

/// Parametric BIM element specification produced by generative script nodes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScriptElementSpec {
    /// Deterministic element name assigned to the generated [`PigNode`].
    pub name: String,
    /// BIM category label (for example, `"StructuralColumn"` or `"StructuralFraming"`).
    pub category: String,
    /// Minimum corner `[x, y, z]` of the element's axis-aligned bounding box in meters.
    pub origin_m: [f64; 3],
    /// Box extents `[dx, dy, dz]` in meters.
    pub size_m: [f64; 3],
    /// Optional centerline start or base point `[x, y, z]` in meters.
    #[serde(default)]
    pub start_m: Option<[f64; 3]>,
    /// Optional centerline end or top point `[x, y, z]` in meters.
    #[serde(default)]
    pub end_m: Option<[f64; 3]>,
    /// Named numeric engineering properties (for example, `width_m`, `depth_m`, `height_m`, `span_m`).
    #[serde(default)]
    pub properties: BTreeMap<String, f64>,
}

/// Typed runtime value flowing across edges in a [`ScriptGraph`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ScriptValue {
    /// Finite 64-bit floating-point scalar.
    Number(f64),
    /// UTF-8 text string.
    Text(String),
    /// Boolean flag.
    Bool(bool),
    /// 3D Cartesian coordinate `[x, y, z]` in meters.
    Point3([f64; 3]),
    /// Ordered heterogeneous or homogeneous list of nested [`ScriptValue`]s.
    List(Vec<ScriptValue>),
    /// Ordered list of generated parametric BIM element specifications.
    ElementSpecList(Vec<ScriptElementSpec>),
}

impl ScriptValue {
    /// Returns a concise human-readable variant name for diagnostics.
    #[must_use]
    pub const fn type_name(&self) -> &'static str {
        match self {
            Self::Number(_) => "Number",
            Self::Text(_) => "Text",
            Self::Bool(_) => "Bool",
            Self::Point3(_) => "Point3",
            Self::List(_) => "List",
            Self::ElementSpecList(_) => "ElementSpecList",
        }
    }
}

/// Mathematical operator supported by [`ScriptNodeKind::Math`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ScriptMathOp {
    /// Addition (`a + b`).
    Add,
    /// Subtraction (`a - b`).
    Sub,
    /// Multiplication (`a * b`).
    Mul,
    /// Division (`a / b`), rejecting division by zero.
    Div,
    /// Minimum (`a.min(b)`).
    Min,
    /// Maximum (`a.max(b)`).
    Max,
    /// Sine (`x.sin()`, input in radians).
    Sin,
    /// Cosine (`x.cos()`, input in radians).
    Cos,
}

/// Operation variant executed by a [`ScriptNode`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ScriptNodeKind {
    /// Emits a constant finite scalar number.
    ConstantNumber(f64),
    /// Emits a constant text string.
    ConstantText(String),
    /// Emits a list of `count` numbers starting at `start` with increment `step`.
    Range {
        /// First value in the sequence.
        start: f64,
        /// Step increment between consecutive values.
        step: f64,
        /// Number of elements to generate.
        count: usize,
    },
    /// Evaluates a scalar or elementwise mathematical operation over incoming port values.
    ///
    /// Binary operators read ports `"a"` and `"b"`; unary operators (`Sin`, `Cos`) read port `"x"`
    /// (falling back to `"a"`).
    Math {
        /// Mathematical operation to apply.
        op: ScriptMathOp,
    },
    /// Evaluates a parametric arithmetic expression via `aecr_pig::evaluate_param_formula`
    /// over named incoming port values.
    Formula {
        /// Arithmetic expression referencing incoming port names.
        expr: String,
    },
    /// Generates a regular 2D grid of `Point3` coordinates at elevation `z_m`.
    PointGrid {
        /// Number of grid points along the X axis.
        x_count: usize,
        /// Number of grid points along the Y axis.
        y_count: usize,
        /// Spacing between consecutive X grid lines in meters.
        dx_m: f64,
        /// Spacing between consecutive Y grid lines in meters.
        dy_m: f64,
        /// Elevation coordinate in meters.
        z_m: f64,
    },
    /// Converts incoming `Point3` base locations into parametric column [`ScriptElementSpec`]s.
    ColumnArray {
        /// Column cross-section width along X in meters.
        width_m: f64,
        /// Column cross-section depth along Y in meters.
        depth_m: f64,
        /// Column clear height along +Z in meters.
        height_m: f64,
        /// BIM category assigned to generated columns.
        category: String,
    },
    /// Connects sequential `Point3` pairs into parametric beam [`ScriptElementSpec`]s.
    BeamSpan {
        /// Beam cross-section width perpendicular to span in meters.
        width_m: f64,
        /// Beam cross-section depth along Z in meters.
        depth_m: f64,
        /// BIM category assigned to generated beams.
        category: String,
    },
    /// Filters incoming `Point3` lists or `ElementSpecList`s by elevation range `[min_z_m, max_z_m]`.
    FilterByElevation {
        /// Inclusive minimum elevation in meters.
        min_z_m: f64,
        /// Inclusive maximum elevation in meters.
        max_z_m: f64,
    },
    /// Combines multiple upstream streams into a single `ElementSpecList` or `List`.
    Collect,
}

/// Single node in a visual programming [`ScriptGraph`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScriptNode {
    /// Unique identifier of this node within the graph.
    pub id: String,
    /// Human-readable display label for canvas editors.
    pub label: String,
    /// Operation performed by this node.
    pub kind: ScriptNodeKind,
    /// 2D editor canvas position `[x, y]`.
    pub position_xy: [f64; 2],
}

/// Directed data-flow connection between an upstream output port and a downstream input port.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ScriptEdge {
    /// Upstream source node identifier.
    pub from_node: String,
    /// Output port name on the upstream node.
    pub from_port: String,
    /// Downstream target node identifier.
    pub to_node: String,
    /// Input port name on the downstream node.
    pub to_port: String,
}

/// Serializable visual programming directed acyclic graph (`.aecr-script.json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ScriptGraph {
    /// Nodes defined in the script graph.
    pub nodes: Vec<ScriptNode>,
    /// Directed port-to-port data-flow edges.
    pub edges: Vec<ScriptEdge>,
}

impl ScriptGraph {
    /// Creates an empty [`ScriptGraph`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a [`ScriptNode`] to the graph.
    pub fn add_node(&mut self, node: ScriptNode) -> &mut Self {
        self.nodes.push(node);
        self
    }

    /// Appends a [`ScriptEdge`] to the graph.
    pub fn add_edge(&mut self, edge: ScriptEdge) -> &mut Self {
        self.edges.push(edge);
        self
    }

    /// Serializes this graph to pretty-printed JSON suitable for `.aecr-script.json` files.
    pub fn to_json_pretty(&self) -> Result<String, ScriptError> {
        serde_json::to_string_pretty(self).map_err(|err| ScriptError::Json(err.to_string()))
    }

    /// Deserializes a [`ScriptGraph`] from a JSON string.
    pub fn from_json(json: &str) -> Result<Self, ScriptError> {
        serde_json::from_str(json).map_err(|err| ScriptError::Json(err.to_string()))
    }
}

/// Complete deterministic output of evaluating a [`ScriptGraph`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScriptEvalResult {
    /// Deterministic topological execution order of all node identifiers.
    pub eval_order: Vec<String>,
    /// Evaluated output value for every node in the graph.
    pub outputs: BTreeMap<String, ScriptValue>,
    /// Node identifiers that were computed during this evaluation pass.
    pub evaluated_nodes: Vec<String>,
    /// Node identifiers whose cached outputs were reused without re-evaluation.
    pub skipped_nodes: Vec<String>,
    /// Element specifications collected from sink nodes in deterministic topological order.
    pub emitted_elements: Vec<ScriptElementSpec>,
}

/// Deterministic visual programming DAG evaluator and [`CommandBus`] emitter.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScriptEngine;

impl ScriptEngine {
    /// Computes a deterministic Kahn topological sort of `graph`, rejecting cycles and invalid edges.
    pub fn topological_sort(graph: &ScriptGraph) -> Result<Vec<String>, ScriptError> {
        let (node_map, _) = index_graph(graph)?;
        kahn_topological_sort(&node_map, &graph.edges)
    }

    /// Evaluates every node in `graph` in deterministic topological order.
    pub fn evaluate(graph: &ScriptGraph) -> Result<ScriptEvalResult, ScriptError> {
        let (node_map, incoming_by_node) = index_graph(graph)?;
        let eval_order = kahn_topological_sort(&node_map, &graph.edges)?;

        let mut outputs: BTreeMap<String, ScriptValue> = BTreeMap::new();
        let mut evaluated_nodes = Vec::with_capacity(eval_order.len());

        for node_id in &eval_order {
            let node = node_map
                .get(node_id.as_str())
                .ok_or_else(|| ScriptError::UnknownNode(node_id.clone()))?;
            let incoming = incoming_by_node
                .get(node_id.as_str())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let value = eval_node(node, incoming, &outputs)?;
            outputs.insert(node_id.clone(), value);
            evaluated_nodes.push(node_id.clone());
        }

        let emitted_elements = collect_sink_elements(&eval_order, &graph.edges, &outputs);

        Ok(ScriptEvalResult {
            eval_order,
            outputs,
            evaluated_nodes,
            skipped_nodes: Vec::new(),
            emitted_elements,
        })
    }

    /// Incrementally re-evaluates only `dirty_nodes` and their transitive downstream closure,
    /// reusing cached outputs from `prev_result` for untouched upstream subgraphs.
    pub fn evaluate_incremental(
        graph: &ScriptGraph,
        prev_result: &ScriptEvalResult,
        dirty_nodes: &BTreeSet<String>,
    ) -> Result<ScriptEvalResult, ScriptError> {
        let (node_map, incoming_by_node) = index_graph(graph)?;
        for dirty_id in dirty_nodes {
            if !node_map.contains_key(dirty_id.as_str()) {
                return Err(ScriptError::UnknownNode(dirty_id.clone()));
            }
        }

        let eval_order = kahn_topological_sort(&node_map, &graph.edges)?;
        let recompute_set =
            compute_dirty_closure(&eval_order, &graph.edges, dirty_nodes, prev_result);

        let mut outputs: BTreeMap<String, ScriptValue> = BTreeMap::new();
        let mut evaluated_nodes = Vec::new();
        let mut skipped_nodes = Vec::new();

        for node_id in &eval_order {
            if recompute_set.contains(node_id) {
                let node = node_map
                    .get(node_id.as_str())
                    .ok_or_else(|| ScriptError::UnknownNode(node_id.clone()))?;
                let incoming = incoming_by_node
                    .get(node_id.as_str())
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let value = eval_node(node, incoming, &outputs)?;
                outputs.insert(node_id.clone(), value);
                evaluated_nodes.push(node_id.clone());
            } else if let Some(cached) = prev_result.outputs.get(node_id) {
                outputs.insert(node_id.clone(), cached.clone());
                skipped_nodes.push(node_id.clone());
            } else {
                let node = node_map
                    .get(node_id.as_str())
                    .ok_or_else(|| ScriptError::UnknownNode(node_id.clone()))?;
                let incoming = incoming_by_node
                    .get(node_id.as_str())
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let value = eval_node(node, incoming, &outputs)?;
                outputs.insert(node_id.clone(), value);
                evaluated_nodes.push(node_id.clone());
            }
        }

        let emitted_elements = collect_sink_elements(&eval_order, &graph.edges, &outputs);

        Ok(ScriptEvalResult {
            eval_order,
            outputs,
            evaluated_nodes,
            skipped_nodes,
            emitted_elements,
        })
    }

    /// Emits all generated elements in `eval_result.emitted_elements` into `bus` in a single
    /// atomic, undoable [`CommandBus`] transaction and returns the allocated [`NodeId`]s.
    pub fn apply_to_command_bus(
        eval_result: &ScriptEvalResult,
        bus: &mut CommandBus,
        actor: ActorId,
        timestamp_utc_ns: u64,
    ) -> Result<Vec<NodeId>, ScriptError> {
        if eval_result.emitted_elements.is_empty() {
            return Ok(Vec::new());
        }

        let next_start = bus
            .graph()
            .nodes()
            .keys()
            .next_back()
            .map_or(1_u64, |id| id.get().saturating_add(1));

        let mut commands = Vec::with_capacity(eval_result.emitted_elements.len());
        let mut created_ids = Vec::with_capacity(eval_result.emitted_elements.len());

        for (idx, spec) in eval_result.emitted_elements.iter().enumerate() {
            let raw_id = next_start.saturating_add(idx as u64);
            let node_id = NodeId::new(raw_id);
            let guid = derive_spec_guid(spec, idx);
            let pig_node = PigNode {
                id: node_id,
                guid,
                name: spec.name.clone(),
                kind: NodeKind::SolidFeature,
                inputs: Vec::new(),
                anchors: Vec::new(),
                payload: NodePayload::BoxSolid {
                    origin: spec.origin_m,
                    size: spec.size_m,
                },
                content_hash: ContentHash::ZERO,
            };
            commands.push(Command::UpsertNode { node: pig_node });
            created_ids.push(node_id);
        }

        let _record = bus
            .apply_batch(actor, timestamp_utc_ns, commands)
            .map_err(|err| ScriptError::CommandBus(err.to_string()))?;

        Ok(created_ids)
    }
}

type NodeMap<'a> = BTreeMap<&'a str, &'a ScriptNode>;
type IncomingMap<'a> = BTreeMap<&'a str, Vec<&'a ScriptEdge>>;

fn index_graph(graph: &ScriptGraph) -> Result<(NodeMap<'_>, IncomingMap<'_>), ScriptError> {
    let mut node_map: NodeMap<'_> = BTreeMap::new();
    for node in &graph.nodes {
        if node_map.insert(node.id.as_str(), node).is_some() {
            return Err(ScriptError::DuplicateNodeId(node.id.clone()));
        }
        if !node.position_xy[0].is_finite() || !node.position_xy[1].is_finite() {
            return Err(ScriptError::EvaluationError {
                node_id: node.id.clone(),
                message: "node position_xy must contain finite coordinates".to_owned(),
            });
        }
    }

    let mut incoming: IncomingMap<'_> = BTreeMap::new();
    for edge in &graph.edges {
        if !node_map.contains_key(edge.from_node.as_str()) {
            return Err(ScriptError::UnknownNode(edge.from_node.clone()));
        }
        if !node_map.contains_key(edge.to_node.as_str()) {
            return Err(ScriptError::UnknownNode(edge.to_node.clone()));
        }
        incoming
            .entry(edge.to_node.as_str())
            .or_default()
            .push(edge);
    }

    for edges in incoming.values_mut() {
        edges.sort_by(|a, b| {
            a.to_port
                .cmp(&b.to_port)
                .then_with(|| a.from_node.cmp(&b.from_node))
                .then_with(|| a.from_port.cmp(&b.from_port))
        });
    }

    Ok((node_map, incoming))
}

fn kahn_topological_sort(
    node_map: &NodeMap<'_>,
    edges: &[ScriptEdge],
) -> Result<Vec<String>, ScriptError> {
    let mut in_degree: BTreeMap<String, usize> = BTreeMap::new();
    let mut adjacency: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for &node_id in node_map.keys() {
        in_degree.insert(node_id.to_owned(), 0);
        adjacency.insert(node_id.to_owned(), BTreeSet::new());
    }

    for edge in edges {
        if edge.from_node == edge.to_node {
            return Err(ScriptError::CycleDetected {
                nodes: vec![edge.from_node.clone()],
            });
        }
        let inserted = adjacency
            .entry(edge.from_node.clone())
            .or_default()
            .insert(edge.to_node.clone());
        if inserted && let Some(deg) = in_degree.get_mut(&edge.to_node) {
            *deg += 1;
        }
    }

    let mut ready: BTreeSet<String> = in_degree
        .iter()
        .filter_map(|(id, &deg)| if deg == 0 { Some(id.clone()) } else { None })
        .collect();

    let mut order = Vec::with_capacity(node_map.len());
    while let Some(current) = ready.pop_first() {
        order.push(current.clone());
        if let Some(neighbors) = adjacency.get(&current) {
            for next in neighbors {
                if let Some(deg) = in_degree.get_mut(next) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        ready.insert(next.clone());
                    }
                }
            }
        }
    }

    if order.len() != node_map.len() {
        let cycle_nodes: Vec<String> = in_degree
            .into_iter()
            .filter_map(|(id, deg)| if deg > 0 { Some(id) } else { None })
            .collect();
        return Err(ScriptError::CycleDetected { nodes: cycle_nodes });
    }

    Ok(order)
}

fn compute_dirty_closure(
    eval_order: &[String],
    edges: &[ScriptEdge],
    dirty_nodes: &BTreeSet<String>,
    prev_result: &ScriptEvalResult,
) -> BTreeSet<String> {
    let mut downstream: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for edge in edges {
        downstream
            .entry(edge.from_node.as_str())
            .or_default()
            .push(edge.to_node.as_str());
    }

    let mut recompute = BTreeSet::new();
    let mut stack: Vec<String> = Vec::new();

    for node_id in eval_order {
        if (dirty_nodes.contains(node_id) || !prev_result.outputs.contains_key(node_id))
            && recompute.insert(node_id.clone())
        {
            stack.push(node_id.clone());
        }
    }

    while let Some(current) = stack.pop() {
        if let Some(children) = downstream.get(current.as_str()) {
            for &child in children {
                if recompute.insert(child.to_owned()) {
                    stack.push(child.to_owned());
                }
            }
        }
    }

    recompute
}

fn collect_sink_elements(
    eval_order: &[String],
    edges: &[ScriptEdge],
    outputs: &BTreeMap<String, ScriptValue>,
) -> Vec<ScriptElementSpec> {
    let mut has_outgoing: BTreeSet<&str> = BTreeSet::new();
    for edge in edges {
        has_outgoing.insert(edge.from_node.as_str());
    }

    let mut emitted = Vec::new();
    for node_id in eval_order {
        if has_outgoing.contains(node_id.as_str()) {
            continue;
        }
        if let Some(ScriptValue::ElementSpecList(specs)) = outputs.get(node_id) {
            emitted.extend(specs.iter().cloned());
        }
    }
    emitted
}

fn derive_spec_guid(spec: &ScriptElementSpec, index: usize) -> ElementGuid {
    let mut hasher = Sha256Hasher::new();
    hasher.update(b"aecr::script::element::");
    hasher.update(&(index as u64).to_le_bytes());
    hasher.update(spec.category.as_bytes());
    hasher.update(b"::");
    hasher.update(spec.name.as_bytes());
    for coord in spec.origin_m {
        hasher.update(&coord.to_bits().to_le_bytes());
    }
    for dim in spec.size_m {
        hasher.update(&dim.to_bits().to_le_bytes());
    }
    let digest = hasher.finalize();
    ElementGuid::from_seed(digest.as_bytes())
}

fn eval_node(
    node: &ScriptNode,
    incoming: &[&ScriptEdge],
    outputs: &BTreeMap<String, ScriptValue>,
) -> Result<ScriptValue, ScriptError> {
    match &node.kind {
        ScriptNodeKind::ConstantNumber(val) => {
            check_finite(&node.id, *val, "ConstantNumber")?;
            Ok(ScriptValue::Number(*val))
        }
        ScriptNodeKind::ConstantText(text) => Ok(ScriptValue::Text(text.clone())),
        ScriptNodeKind::Range { start, step, count } => {
            let start_val = optional_port_number(&node.id, incoming, outputs, "start", *start)?;
            let step_val = optional_port_number(&node.id, incoming, outputs, "step", *step)?;
            let count_val = optional_port_usize(&node.id, incoming, outputs, "count", *count)?;
            check_finite(&node.id, start_val, "Range.start")?;
            check_finite(&node.id, step_val, "Range.step")?;

            let mut values = Vec::with_capacity(count_val);
            for i in 0..count_val {
                let v = start_val + (i as f64) * step_val;
                check_finite(&node.id, v, "Range element")?;
                values.push(ScriptValue::Number(v));
            }
            Ok(ScriptValue::List(values))
        }
        ScriptNodeKind::Math { op } => eval_math(&node.id, *op, incoming, outputs),
        ScriptNodeKind::Formula { expr } => eval_formula(&node.id, expr, incoming, outputs),
        ScriptNodeKind::PointGrid {
            x_count,
            y_count,
            dx_m,
            dy_m,
            z_m,
        } => {
            let nx = optional_port_usize(&node.id, incoming, outputs, "x_count", *x_count)?;
            let ny = optional_port_usize(&node.id, incoming, outputs, "y_count", *y_count)?;
            let dx = optional_port_number(&node.id, incoming, outputs, "dx_m", *dx_m)?;
            let dy = optional_port_number(&node.id, incoming, outputs, "dy_m", *dy_m)?;
            let z = optional_port_number(&node.id, incoming, outputs, "z_m", *z_m)?;
            check_finite(&node.id, dx, "PointGrid.dx_m")?;
            check_finite(&node.id, dy, "PointGrid.dy_m")?;
            check_finite(&node.id, z, "PointGrid.z_m")?;

            let total = nx
                .checked_mul(ny)
                .ok_or_else(|| ScriptError::EvaluationError {
                    node_id: node.id.clone(),
                    message: "PointGrid dimensions overflowed usize".to_owned(),
                })?;
            let mut points = Vec::with_capacity(total);
            for iy in 0..ny {
                for ix in 0..nx {
                    let x = (ix as f64) * dx;
                    let y = (iy as f64) * dy;
                    check_finite(&node.id, x, "PointGrid.x")?;
                    check_finite(&node.id, y, "PointGrid.y")?;
                    points.push(ScriptValue::Point3([x, y, z]));
                }
            }
            Ok(ScriptValue::List(points))
        }
        ScriptNodeKind::ColumnArray {
            width_m,
            depth_m,
            height_m,
            category,
        } => {
            let w = optional_port_number(&node.id, incoming, outputs, "width_m", *width_m)?;
            let d = optional_port_number(&node.id, incoming, outputs, "depth_m", *depth_m)?;
            let h = optional_port_number(&node.id, incoming, outputs, "height_m", *height_m)?;
            let cat = optional_port_text(&node.id, incoming, outputs, "category", category)?;
            check_positive_finite(&node.id, w, "ColumnArray.width_m")?;
            check_positive_finite(&node.id, d, "ColumnArray.depth_m")?;
            check_positive_finite(&node.id, h, "ColumnArray.height_m")?;

            let input = required_port_or_single(&node.id, incoming, outputs, "points")?;
            let points = extract_points(&node.id, "points", input)?;

            let mut specs = Vec::with_capacity(points.len());
            for (idx, p) in points.into_iter().enumerate() {
                check_finite_point(&node.id, p, "ColumnArray.point")?;
                let origin_m = [p[0] - w * 0.5, p[1] - d * 0.5, p[2]];
                let size_m = [w, d, h];
                let mut properties = BTreeMap::new();
                properties.insert("width_m".to_owned(), w);
                properties.insert("depth_m".to_owned(), d);
                properties.insert("height_m".to_owned(), h);
                specs.push(ScriptElementSpec {
                    name: format!("{cat}_{idx:03}"),
                    category: cat.clone(),
                    origin_m,
                    size_m,
                    start_m: Some(p),
                    end_m: Some([p[0], p[1], p[2] + h]),
                    properties,
                });
            }
            Ok(ScriptValue::ElementSpecList(specs))
        }
        ScriptNodeKind::BeamSpan {
            width_m,
            depth_m,
            category,
        } => {
            let w = optional_port_number(&node.id, incoming, outputs, "width_m", *width_m)?;
            let d = optional_port_number(&node.id, incoming, outputs, "depth_m", *depth_m)?;
            let cat = optional_port_text(&node.id, incoming, outputs, "category", category)?;
            check_positive_finite(&node.id, w, "BeamSpan.width_m")?;
            check_positive_finite(&node.id, d, "BeamSpan.depth_m")?;

            let input = required_port_or_single(&node.id, incoming, outputs, "points")?;
            let points = extract_points(&node.id, "points", input)?;

            if points.len() < 2 {
                return Ok(ScriptValue::ElementSpecList(Vec::new()));
            }

            let mut specs = Vec::with_capacity(points.len() - 1);
            for (idx, pair) in points.windows(2).enumerate() {
                let p0 = pair[0];
                let p1 = pair[1];
                check_finite_point(&node.id, p0, "BeamSpan.start")?;
                check_finite_point(&node.id, p1, "BeamSpan.end")?;

                let dx = p1[0] - p0[0];
                let dy = p1[1] - p0[1];
                let dz = p1[2] - p0[2];
                let span_m = (dx * dx + dy * dy + dz * dz).sqrt();
                if span_m < 1e-9 || !span_m.is_finite() {
                    return Err(ScriptError::EvaluationError {
                        node_id: node.id.clone(),
                        message: format!(
                            "BeamSpan pair {idx} has degenerate zero-length span between {p0:?} and {p1:?}"
                        ),
                    });
                }

                let horiz_len = dx.hypot(dy);
                let (pad_x, pad_y) = if horiz_len > 1e-12 {
                    let nx = -dy / horiz_len;
                    let ny = dx / horiz_len;
                    (nx.abs() * w * 0.5, ny.abs() * w * 0.5)
                } else {
                    (w * 0.5, w * 0.5)
                };

                let min_x = p0[0].min(p1[0]) - pad_x;
                let max_x = p0[0].max(p1[0]) + pad_x;
                let min_y = p0[1].min(p1[1]) - pad_y;
                let max_y = p0[1].max(p1[1]) + pad_y;
                let min_z = p0[2].min(p1[2]) - d * 0.5;
                let max_z = p0[2].max(p1[2]) + d * 0.5;

                let origin_m = [min_x, min_y, min_z];
                let size_m = [max_x - min_x, max_y - min_y, max_z - min_z];

                let mut properties = BTreeMap::new();
                properties.insert("width_m".to_owned(), w);
                properties.insert("depth_m".to_owned(), d);
                properties.insert("span_m".to_owned(), span_m);

                specs.push(ScriptElementSpec {
                    name: format!("{cat}_{idx:03}"),
                    category: cat.clone(),
                    origin_m,
                    size_m,
                    start_m: Some(p0),
                    end_m: Some(p1),
                    properties,
                });
            }
            Ok(ScriptValue::ElementSpecList(specs))
        }
        ScriptNodeKind::FilterByElevation { min_z_m, max_z_m } => {
            let min_z = optional_port_number(&node.id, incoming, outputs, "min_z_m", *min_z_m)?;
            let max_z = optional_port_number(&node.id, incoming, outputs, "max_z_m", *max_z_m)?;
            check_finite(&node.id, min_z, "FilterByElevation.min_z_m")?;
            check_finite(&node.id, max_z, "FilterByElevation.max_z_m")?;
            if min_z > max_z {
                return Err(ScriptError::EvaluationError {
                    node_id: node.id.clone(),
                    message: format!("min_z_m ({min_z}) exceeds max_z_m ({max_z})"),
                });
            }

            let input = required_port_or_single(&node.id, incoming, outputs, "in")?;
            match input {
                ScriptValue::Point3(p) => {
                    check_finite_point(&node.id, *p, "FilterByElevation.point")?;
                    if p[2] >= min_z && p[2] <= max_z {
                        Ok(ScriptValue::List(vec![ScriptValue::Point3(*p)]))
                    } else {
                        Ok(ScriptValue::List(Vec::new()))
                    }
                }
                ScriptValue::List(items) => {
                    let mut filtered = Vec::new();
                    for item in items {
                        match item {
                            ScriptValue::Point3(p) => {
                                check_finite_point(&node.id, *p, "FilterByElevation.point")?;
                                if p[2] >= min_z && p[2] <= max_z {
                                    filtered.push(ScriptValue::Point3(*p));
                                }
                            }
                            other => {
                                return Err(ScriptError::TypeMismatch {
                                    node_id: node.id.clone(),
                                    port: "in".to_owned(),
                                    expected: "List<Point3>".to_owned(),
                                    actual: format!("List<{}>", other.type_name()),
                                });
                            }
                        }
                    }
                    Ok(ScriptValue::List(filtered))
                }
                ScriptValue::ElementSpecList(specs) => {
                    let filtered = specs
                        .iter()
                        .filter(|spec| {
                            let z = spec.start_m.map_or(spec.origin_m[2], |p| p[2]);
                            z >= min_z && z <= max_z
                        })
                        .cloned()
                        .collect();
                    Ok(ScriptValue::ElementSpecList(filtered))
                }
                other => Err(ScriptError::TypeMismatch {
                    node_id: node.id.clone(),
                    port: "in".to_owned(),
                    expected: "Point3, List<Point3>, or ElementSpecList".to_owned(),
                    actual: other.type_name().to_owned(),
                }),
            }
        }
        ScriptNodeKind::Collect => {
            if incoming.is_empty() {
                return Ok(ScriptValue::List(Vec::new()));
            }
            let mut values = Vec::with_capacity(incoming.len());
            for edge in incoming {
                let val = outputs
                    .get(&edge.from_node)
                    .ok_or_else(|| ScriptError::UnknownNode(edge.from_node.clone()))?;
                values.push(val);
            }

            if values
                .iter()
                .all(|v| matches!(v, ScriptValue::ElementSpecList(_)))
            {
                let mut combined = Vec::new();
                for val in values {
                    if let ScriptValue::ElementSpecList(specs) = val {
                        combined.extend(specs.iter().cloned());
                    }
                }
                Ok(ScriptValue::ElementSpecList(combined))
            } else {
                Ok(ScriptValue::List(values.into_iter().cloned().collect()))
            }
        }
    }
}

fn eval_math(
    node_id: &str,
    op: ScriptMathOp,
    incoming: &[&ScriptEdge],
    outputs: &BTreeMap<String, ScriptValue>,
) -> Result<ScriptValue, ScriptError> {
    match op {
        ScriptMathOp::Sin | ScriptMathOp::Cos => {
            let input = find_port(incoming, outputs, "x")
                .or_else(|| find_port(incoming, outputs, "a"))
                .or_else(|| {
                    if incoming.len() == 1 {
                        outputs.get(&incoming[0].from_node)
                    } else {
                        None
                    }
                })
                .ok_or_else(|| ScriptError::MissingInput {
                    node_id: node_id.to_owned(),
                    port: "x".to_owned(),
                })?;

            let apply_unary = |x: f64| -> Result<f64, ScriptError> {
                check_finite(node_id, x, "Math unary input")?;
                let res = match op {
                    ScriptMathOp::Sin => x.sin(),
                    ScriptMathOp::Cos => x.cos(),
                    _ => x,
                };
                check_finite(node_id, res, "Math unary output")?;
                Ok(res)
            };

            match input {
                ScriptValue::Number(x) => Ok(ScriptValue::Number(apply_unary(*x)?)),
                ScriptValue::List(items) => {
                    let mut out = Vec::with_capacity(items.len());
                    for item in items {
                        match item {
                            ScriptValue::Number(x) => {
                                out.push(ScriptValue::Number(apply_unary(*x)?));
                            }
                            other => {
                                return Err(ScriptError::TypeMismatch {
                                    node_id: node_id.to_owned(),
                                    port: "x".to_owned(),
                                    expected: "Number or List<Number>".to_owned(),
                                    actual: format!("List<{}>", other.type_name()),
                                });
                            }
                        }
                    }
                    Ok(ScriptValue::List(out))
                }
                other => Err(ScriptError::TypeMismatch {
                    node_id: node_id.to_owned(),
                    port: "x".to_owned(),
                    expected: "Number or List<Number>".to_owned(),
                    actual: other.type_name().to_owned(),
                }),
            }
        }
        ScriptMathOp::Add
        | ScriptMathOp::Sub
        | ScriptMathOp::Mul
        | ScriptMathOp::Div
        | ScriptMathOp::Min
        | ScriptMathOp::Max => {
            let lhs =
                find_port(incoming, outputs, "a").ok_or_else(|| ScriptError::MissingInput {
                    node_id: node_id.to_owned(),
                    port: "a".to_owned(),
                })?;
            let rhs =
                find_port(incoming, outputs, "b").ok_or_else(|| ScriptError::MissingInput {
                    node_id: node_id.to_owned(),
                    port: "b".to_owned(),
                })?;

            let apply_binary = |a: f64, b: f64| -> Result<f64, ScriptError> {
                check_finite(node_id, a, "Math input a")?;
                check_finite(node_id, b, "Math input b")?;
                let res = match op {
                    ScriptMathOp::Add => a + b,
                    ScriptMathOp::Sub => a - b,
                    ScriptMathOp::Mul => a * b,
                    ScriptMathOp::Div => {
                        if b == 0.0 {
                            return Err(ScriptError::EvaluationError {
                                node_id: node_id.to_owned(),
                                message: "division by zero in Math::Div".to_owned(),
                            });
                        }
                        a / b
                    }
                    ScriptMathOp::Min => a.min(b),
                    ScriptMathOp::Max => a.max(b),
                    ScriptMathOp::Sin | ScriptMathOp::Cos => a,
                };
                check_finite(node_id, res, "Math binary output")?;
                Ok(res)
            };

            match (lhs, rhs) {
                (ScriptValue::Number(a), ScriptValue::Number(b)) => {
                    Ok(ScriptValue::Number(apply_binary(*a, *b)?))
                }
                (ScriptValue::List(xs), ScriptValue::Number(b)) => {
                    let nums = extract_number_list(node_id, "a", xs)?;
                    let mut out = Vec::with_capacity(nums.len());
                    for a in nums {
                        out.push(ScriptValue::Number(apply_binary(a, *b)?));
                    }
                    Ok(ScriptValue::List(out))
                }
                (ScriptValue::Number(a), ScriptValue::List(ys)) => {
                    let nums = extract_number_list(node_id, "b", ys)?;
                    let mut out = Vec::with_capacity(nums.len());
                    for b in nums {
                        out.push(ScriptValue::Number(apply_binary(*a, b)?));
                    }
                    Ok(ScriptValue::List(out))
                }
                (ScriptValue::List(xs), ScriptValue::List(ys)) => {
                    let lhs_nums = extract_number_list(node_id, "a", xs)?;
                    let rhs_nums = extract_number_list(node_id, "b", ys)?;
                    if lhs_nums.len() != rhs_nums.len() {
                        return Err(ScriptError::EvaluationError {
                            node_id: node_id.to_owned(),
                            message: format!(
                                "mismatched list lengths in Math node: {} vs {}",
                                lhs_nums.len(),
                                rhs_nums.len()
                            ),
                        });
                    }
                    let mut out = Vec::with_capacity(lhs_nums.len());
                    for (a, b) in lhs_nums.into_iter().zip(rhs_nums) {
                        out.push(ScriptValue::Number(apply_binary(a, b)?));
                    }
                    Ok(ScriptValue::List(out))
                }
                (ScriptValue::Number(_) | ScriptValue::List(_), other) => {
                    Err(ScriptError::TypeMismatch {
                        node_id: node_id.to_owned(),
                        port: "b".to_owned(),
                        expected: "Number or List<Number>".to_owned(),
                        actual: other.type_name().to_owned(),
                    })
                }
                (other, _) => Err(ScriptError::TypeMismatch {
                    node_id: node_id.to_owned(),
                    port: "a".to_owned(),
                    expected: "Number or List<Number>".to_owned(),
                    actual: other.type_name().to_owned(),
                }),
            }
        }
    }
}

fn eval_formula(
    node_id: &str,
    expr: &str,
    incoming: &[&ScriptEdge],
    outputs: &BTreeMap<String, ScriptValue>,
) -> Result<ScriptValue, ScriptError> {
    let mut scalar_params: BTreeMap<String, f64> = BTreeMap::new();
    let mut list_params: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let mut list_len: Option<usize> = None;

    for edge in incoming {
        let val = outputs
            .get(&edge.from_node)
            .ok_or_else(|| ScriptError::UnknownNode(edge.from_node.clone()))?;
        match val {
            ScriptValue::Number(v) => {
                check_finite(node_id, *v, &edge.to_port)?;
                scalar_params.insert(edge.to_port.clone(), *v);
            }
            ScriptValue::List(items) => {
                let nums = extract_number_list(node_id, &edge.to_port, items)?;
                if let Some(expected_len) = list_len {
                    if nums.len() != expected_len {
                        return Err(ScriptError::EvaluationError {
                            node_id: node_id.to_owned(),
                            message: format!(
                                "mismatched list lengths in Formula node: expected {expected_len}, got {}",
                                nums.len()
                            ),
                        });
                    }
                } else {
                    list_len = Some(nums.len());
                }
                list_params.insert(edge.to_port.clone(), nums);
            }
            other => {
                return Err(ScriptError::TypeMismatch {
                    node_id: node_id.to_owned(),
                    port: edge.to_port.clone(),
                    expected: "Number or List<Number>".to_owned(),
                    actual: other.type_name().to_owned(),
                });
            }
        }
    }

    if let Some(len) = list_len {
        let mut results = Vec::with_capacity(len);
        for idx in 0..len {
            let mut env = scalar_params.clone();
            for (name, vec) in &list_params {
                env.insert(name.clone(), vec[idx]);
            }
            let evaluated =
                evaluate_param_formula(expr, &env).map_err(|err| ScriptError::FormulaError {
                    node_id: node_id.to_owned(),
                    message: err.to_string(),
                })?;
            results.push(ScriptValue::Number(evaluated));
        }
        Ok(ScriptValue::List(results))
    } else {
        let evaluated = evaluate_param_formula(expr, &scalar_params).map_err(|err| {
            ScriptError::FormulaError {
                node_id: node_id.to_owned(),
                message: err.to_string(),
            }
        })?;
        Ok(ScriptValue::Number(evaluated))
    }
}

fn find_port<'a>(
    incoming: &[&ScriptEdge],
    outputs: &'a BTreeMap<String, ScriptValue>,
    port: &str,
) -> Option<&'a ScriptValue> {
    incoming
        .iter()
        .find(|edge| edge.to_port == port)
        .and_then(|edge| outputs.get(&edge.from_node))
}

fn required_port_or_single<'a>(
    node_id: &str,
    incoming: &[&ScriptEdge],
    outputs: &'a BTreeMap<String, ScriptValue>,
    port: &str,
) -> Result<&'a ScriptValue, ScriptError> {
    if let Some(val) = find_port(incoming, outputs, port) {
        return Ok(val);
    }
    if incoming.len() == 1
        && let Some(val) = outputs.get(&incoming[0].from_node)
    {
        return Ok(val);
    }
    Err(ScriptError::MissingInput {
        node_id: node_id.to_owned(),
        port: port.to_owned(),
    })
}

fn optional_port_number(
    node_id: &str,
    incoming: &[&ScriptEdge],
    outputs: &BTreeMap<String, ScriptValue>,
    port: &str,
    default_value: f64,
) -> Result<f64, ScriptError> {
    match find_port(incoming, outputs, port) {
        None => Ok(default_value),
        Some(ScriptValue::Number(v)) => Ok(*v),
        Some(other) => Err(ScriptError::TypeMismatch {
            node_id: node_id.to_owned(),
            port: port.to_owned(),
            expected: "Number".to_owned(),
            actual: other.type_name().to_owned(),
        }),
    }
}

fn optional_port_usize(
    node_id: &str,
    incoming: &[&ScriptEdge],
    outputs: &BTreeMap<String, ScriptValue>,
    port: &str,
    default_value: usize,
) -> Result<usize, ScriptError> {
    match find_port(incoming, outputs, port) {
        None => Ok(default_value),
        Some(ScriptValue::Number(v)) => {
            if !v.is_finite() || *v < 0.0 || v.fract() != 0.0 {
                return Err(ScriptError::EvaluationError {
                    node_id: node_id.to_owned(),
                    message: format!(
                        "port '{port}' requires a non-negative integer count, got {v}"
                    ),
                });
            }
            Ok(*v as usize)
        }
        Some(other) => Err(ScriptError::TypeMismatch {
            node_id: node_id.to_owned(),
            port: port.to_owned(),
            expected: "Number".to_owned(),
            actual: other.type_name().to_owned(),
        }),
    }
}

fn optional_port_text(
    node_id: &str,
    incoming: &[&ScriptEdge],
    outputs: &BTreeMap<String, ScriptValue>,
    port: &str,
    default_value: &str,
) -> Result<String, ScriptError> {
    match find_port(incoming, outputs, port) {
        None => Ok(default_value.to_owned()),
        Some(ScriptValue::Text(s)) => Ok(s.clone()),
        Some(other) => Err(ScriptError::TypeMismatch {
            node_id: node_id.to_owned(),
            port: port.to_owned(),
            expected: "Text".to_owned(),
            actual: other.type_name().to_owned(),
        }),
    }
}

fn extract_number_list(
    node_id: &str,
    port: &str,
    items: &[ScriptValue],
) -> Result<Vec<f64>, ScriptError> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match item {
            ScriptValue::Number(v) => {
                check_finite(node_id, *v, port)?;
                out.push(*v);
            }
            other => {
                return Err(ScriptError::TypeMismatch {
                    node_id: node_id.to_owned(),
                    port: port.to_owned(),
                    expected: "List<Number>".to_owned(),
                    actual: format!("List<{}>", other.type_name()),
                });
            }
        }
    }
    Ok(out)
}

fn extract_points(
    node_id: &str,
    port: &str,
    val: &ScriptValue,
) -> Result<Vec<[f64; 3]>, ScriptError> {
    match val {
        ScriptValue::Point3(p) => Ok(vec![*p]),
        ScriptValue::List(items) => {
            let mut pts = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    ScriptValue::Point3(p) => pts.push(*p),
                    other => {
                        return Err(ScriptError::TypeMismatch {
                            node_id: node_id.to_owned(),
                            port: port.to_owned(),
                            expected: "Point3 or List<Point3>".to_owned(),
                            actual: format!("List<{}>", other.type_name()),
                        });
                    }
                }
            }
            Ok(pts)
        }
        other => Err(ScriptError::TypeMismatch {
            node_id: node_id.to_owned(),
            port: port.to_owned(),
            expected: "Point3 or List<Point3>".to_owned(),
            actual: other.type_name().to_owned(),
        }),
    }
}

fn check_finite(node_id: &str, val: f64, label: &str) -> Result<(), ScriptError> {
    if !val.is_finite() {
        return Err(ScriptError::EvaluationError {
            node_id: node_id.to_owned(),
            message: format!("{label} must be finite, got {val}"),
        });
    }
    Ok(())
}

fn check_positive_finite(node_id: &str, val: f64, label: &str) -> Result<(), ScriptError> {
    if !val.is_finite() || val <= 0.0 {
        return Err(ScriptError::EvaluationError {
            node_id: node_id.to_owned(),
            message: format!("{label} must be finite and positive, got {val}"),
        });
    }
    Ok(())
}

fn check_finite_point(node_id: &str, p: [f64; 3], label: &str) -> Result<(), ScriptError> {
    if !p[0].is_finite() || !p[1].is_finite() || !p[2].is_finite() {
        return Err(ScriptError::EvaluationError {
            node_id: node_id.to_owned(),
            message: format!("{label} contains non-finite coordinates: {p:?}"),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use aecr_pig::{ActorId, CommandBus, NodePayload};

    use super::{
        DEFAULT_OUT_PORT, ScriptEdge, ScriptEngine, ScriptError, ScriptGraph, ScriptMathOp,
        ScriptNode, ScriptNodeKind, ScriptValue,
    };

    fn edge(from_node: &str, to_node: &str, to_port: &str) -> ScriptEdge {
        ScriptEdge {
            from_node: from_node.to_owned(),
            from_port: DEFAULT_OUT_PORT.to_owned(),
            to_node: to_node.to_owned(),
            to_port: to_port.to_owned(),
        }
    }

    fn build_column_and_beam_graph(bay_spacing_m: f64) -> ScriptGraph {
        let mut graph = ScriptGraph::new();
        graph.add_node(ScriptNode {
            id: "bay_dx".to_owned(),
            label: "Bay Spacing X".to_owned(),
            kind: ScriptNodeKind::ConstantNumber(bay_spacing_m),
            position_xy: [0.0, 0.0],
        });
        graph.add_node(ScriptNode {
            id: "grid".to_owned(),
            label: "Column Grid".to_owned(),
            kind: ScriptNodeKind::PointGrid {
                x_count: 3,
                y_count: 2,
                dx_m: 5.0,
                dy_m: 4.0,
                z_m: 0.0,
            },
            position_xy: [160.0, 0.0],
        });
        graph.add_node(ScriptNode {
            id: "columns".to_owned(),
            label: "Columns".to_owned(),
            kind: ScriptNodeKind::ColumnArray {
                width_m: 0.4,
                depth_m: 0.4,
                height_m: 3.5,
                category: "StructuralColumn".to_owned(),
            },
            position_xy: [360.0, -80.0],
        });
        graph.add_node(ScriptNode {
            id: "beam_line".to_owned(),
            label: "Beam Line Points".to_owned(),
            kind: ScriptNodeKind::PointGrid {
                x_count: 3,
                y_count: 1,
                dx_m: 5.0,
                dy_m: 0.0,
                z_m: 3.5,
            },
            position_xy: [160.0, 140.0],
        });
        graph.add_node(ScriptNode {
            id: "beams".to_owned(),
            label: "Roof Beams".to_owned(),
            kind: ScriptNodeKind::BeamSpan {
                width_m: 0.3,
                depth_m: 0.5,
                category: "StructuralFraming".to_owned(),
            },
            position_xy: [360.0, 140.0],
        });
        graph.add_node(ScriptNode {
            id: "collect".to_owned(),
            label: "Emit All".to_owned(),
            kind: ScriptNodeKind::Collect,
            position_xy: [560.0, 40.0],
        });

        graph.add_edge(edge("bay_dx", "grid", "dx_m"));
        graph.add_edge(edge("bay_dx", "beam_line", "dx_m"));
        graph.add_edge(edge("grid", "columns", "points"));
        graph.add_edge(edge("beam_line", "beams", "points"));
        graph.add_edge(edge("columns", "collect", "in_0"));
        graph.add_edge(edge("beams", "collect", "in_1"));
        graph
    }

    #[test]
    fn column_grid_and_beam_span_apply_to_command_bus_and_undo_bit_exact() -> Result<(), ScriptError>
    {
        let graph = build_column_and_beam_graph(6.0);
        let eval = ScriptEngine::evaluate(&graph)?;

        // 3x2 = 6 columns + 2 beam spans = 8 generated elements.
        assert_eq!(eval.emitted_elements.len(), 8);

        let mut bus = CommandBus::new();
        let pre_hash = bus.graph().root_hash();
        let pre_rev = bus.graph().revision();

        let created = ScriptEngine::apply_to_command_bus(
            &eval,
            &mut bus,
            ActorId::new("script-test"),
            1_700_000_000,
        )?;
        assert_eq!(created.len(), 8);
        assert_eq!(bus.graph().nodes().len(), 8);
        assert_eq!(bus.history().len(), 1);

        // Verify first column (at x=0, y=0, z=0) and last column (at x=12, y=4, z=0).
        let first_col = bus
            .graph()
            .get(created[0])
            .ok_or_else(|| ScriptError::UnknownNode("created[0]".to_owned()))?;
        assert_eq!(first_col.name, "StructuralColumn_000");
        assert_eq!(
            first_col.payload,
            NodePayload::BoxSolid {
                origin: [-0.2, -0.2, 0.0],
                size: [0.4, 0.4, 3.5],
            }
        );

        let last_col = bus
            .graph()
            .get(created[5])
            .ok_or_else(|| ScriptError::UnknownNode("created[5]".to_owned()))?;
        assert_eq!(last_col.name, "StructuralColumn_005");
        assert_eq!(
            last_col.payload,
            NodePayload::BoxSolid {
                origin: [11.8, 3.8, 0.0],
                size: [0.4, 0.4, 3.5],
            }
        );

        // Verify first beam spanning from [0, 0, 3.5] to [6, 0, 3.5].
        let first_beam = bus
            .graph()
            .get(created[6])
            .ok_or_else(|| ScriptError::UnknownNode("created[6]".to_owned()))?;
        assert_eq!(first_beam.name, "StructuralFraming_000");
        assert_eq!(
            first_beam.payload,
            NodePayload::BoxSolid {
                origin: [0.0, -0.15, 3.25],
                size: [6.0, 0.3, 0.5],
            }
        );

        // Single atomic undo restores the exact pre-transaction root hash and revision.
        let _undone = bus
            .undo()
            .map_err(|err| ScriptError::CommandBus(err.to_string()))?;
        assert_eq!(bus.graph().nodes().len(), 0);
        assert_eq!(bus.graph().root_hash(), pre_hash);
        assert_eq!(bus.graph().revision(), pre_rev);

        // Redo restores all 8 elements identically.
        let _redone = bus
            .redo()
            .map_err(|err| ScriptError::CommandBus(err.to_string()))?;
        assert_eq!(bus.graph().nodes().len(), 8);

        Ok(())
    }

    #[test]
    fn formula_math_range_and_filter_by_elevation_pipeline() -> Result<(), ScriptError> {
        let mut graph = ScriptGraph::new();
        graph.add_node(ScriptNode {
            id: "span".to_owned(),
            label: "Span".to_owned(),
            kind: ScriptNodeKind::ConstantNumber(8.0),
            position_xy: [0.0, 0.0],
        });
        graph.add_node(ScriptNode {
            id: "factor".to_owned(),
            label: "Factor".to_owned(),
            kind: ScriptNodeKind::ConstantNumber(12.0),
            position_xy: [0.0, 60.0],
        });
        graph.add_node(ScriptNode {
            id: "beam_depth".to_owned(),
            label: "Rule of Thumb Depth".to_owned(),
            kind: ScriptNodeKind::Formula {
                expr: "max(0.3, span / factor)".to_owned(),
            },
            position_xy: [180.0, 30.0],
        });
        graph.add_node(ScriptNode {
            id: "range".to_owned(),
            label: "Angles".to_owned(),
            kind: ScriptNodeKind::Range {
                start: 0.0,
                step: 1.0,
                count: 4,
            },
            position_xy: [0.0, 140.0],
        });
        graph.add_node(ScriptNode {
            id: "scaled".to_owned(),
            label: "Scaled Range".to_owned(),
            kind: ScriptNodeKind::Math {
                op: ScriptMathOp::Mul,
            },
            position_xy: [180.0, 140.0],
        });
        graph.add_node(ScriptNode {
            id: "scale_val".to_owned(),
            label: "Scale".to_owned(),
            kind: ScriptNodeKind::ConstantNumber(2.0),
            position_xy: [0.0, 200.0],
        });
        graph.add_node(ScriptNode {
            id: "cos_zero".to_owned(),
            label: "Cosine".to_owned(),
            kind: ScriptNodeKind::Math {
                op: ScriptMathOp::Cos,
            },
            position_xy: [180.0, 240.0],
        });
        graph.add_node(ScriptNode {
            id: "zero".to_owned(),
            label: "Zero".to_owned(),
            kind: ScriptNodeKind::ConstantNumber(0.0),
            position_xy: [0.0, 260.0],
        });
        graph.add_node(ScriptNode {
            id: "low_grid".to_owned(),
            label: "Level 0".to_owned(),
            kind: ScriptNodeKind::PointGrid {
                x_count: 2,
                y_count: 1,
                dx_m: 4.0,
                dy_m: 0.0,
                z_m: 0.0,
            },
            position_xy: [0.0, 340.0],
        });
        graph.add_node(ScriptNode {
            id: "high_grid".to_owned(),
            label: "Level 1".to_owned(),
            kind: ScriptNodeKind::PointGrid {
                x_count: 2,
                y_count: 1,
                dx_m: 4.0,
                dy_m: 0.0,
                z_m: 4.0,
            },
            position_xy: [0.0, 400.0],
        });
        graph.add_node(ScriptNode {
            id: "low_cols".to_owned(),
            label: "Low Columns".to_owned(),
            kind: ScriptNodeKind::ColumnArray {
                width_m: 0.3,
                depth_m: 0.3,
                height_m: 3.0,
                category: "ColumnL0".to_owned(),
            },
            position_xy: [180.0, 340.0],
        });
        graph.add_node(ScriptNode {
            id: "high_cols".to_owned(),
            label: "High Columns".to_owned(),
            kind: ScriptNodeKind::ColumnArray {
                width_m: 0.3,
                depth_m: 0.3,
                height_m: 3.0,
                category: "ColumnL1".to_owned(),
            },
            position_xy: [180.0, 400.0],
        });
        graph.add_node(ScriptNode {
            id: "all_cols".to_owned(),
            label: "All Columns".to_owned(),
            kind: ScriptNodeKind::Collect,
            position_xy: [360.0, 370.0],
        });
        graph.add_node(ScriptNode {
            id: "upper_only".to_owned(),
            label: "Upper Filter".to_owned(),
            kind: ScriptNodeKind::FilterByElevation {
                min_z_m: 3.0,
                max_z_m: 5.0,
            },
            position_xy: [520.0, 370.0],
        });

        graph.add_edge(edge("span", "beam_depth", "span"));
        graph.add_edge(edge("factor", "beam_depth", "factor"));
        graph.add_edge(edge("range", "scaled", "a"));
        graph.add_edge(edge("scale_val", "scaled", "b"));
        graph.add_edge(edge("zero", "cos_zero", "x"));
        graph.add_edge(edge("low_grid", "low_cols", "points"));
        graph.add_edge(edge("high_grid", "high_cols", "points"));
        graph.add_edge(edge("low_cols", "all_cols", "a"));
        graph.add_edge(edge("high_cols", "all_cols", "b"));
        graph.add_edge(edge("all_cols", "upper_only", "in"));

        let eval = ScriptEngine::evaluate(&graph)?;

        match eval.outputs.get("beam_depth") {
            Some(ScriptValue::Number(v)) => assert!((*v - (8.0 / 12.0)).abs() < 1e-12),
            other => {
                return Err(ScriptError::EvaluationError {
                    node_id: "beam_depth".to_owned(),
                    message: format!("unexpected output: {other:?}"),
                });
            }
        }

        assert_eq!(
            eval.outputs.get("scaled"),
            Some(&ScriptValue::List(vec![
                ScriptValue::Number(0.0),
                ScriptValue::Number(2.0),
                ScriptValue::Number(4.0),
                ScriptValue::Number(6.0),
            ]))
        );

        assert_eq!(
            eval.outputs.get("cos_zero"),
            Some(&ScriptValue::Number(1.0))
        );

        // Only the 2 columns at z = 4.0 pass the [3.0, 5.0] elevation filter.
        assert_eq!(eval.emitted_elements.len(), 2);
        assert!(
            eval.emitted_elements
                .iter()
                .all(|spec| spec.category == "ColumnL1")
        );

        Ok(())
    }

    #[test]
    fn cycle_detection_returns_cycle_detected_error() {
        let mut graph = ScriptGraph::new();
        graph.add_node(ScriptNode {
            id: "a".to_owned(),
            label: "A".to_owned(),
            kind: ScriptNodeKind::Formula {
                expr: "b + 1".to_owned(),
            },
            position_xy: [0.0, 0.0],
        });
        graph.add_node(ScriptNode {
            id: "b".to_owned(),
            label: "B".to_owned(),
            kind: ScriptNodeKind::Formula {
                expr: "a + 1".to_owned(),
            },
            position_xy: [100.0, 0.0],
        });
        graph.add_edge(edge("a", "b", "a"));
        graph.add_edge(edge("b", "a", "b"));

        let err = ScriptEngine::evaluate(&graph);
        assert!(matches!(err, Err(ScriptError::CycleDetected { .. })));

        // Self-loop is also rejected cleanly.
        let mut self_loop = ScriptGraph::new();
        self_loop.add_node(ScriptNode {
            id: "self_node".to_owned(),
            label: "Self".to_owned(),
            kind: ScriptNodeKind::Formula {
                expr: "x + 1".to_owned(),
            },
            position_xy: [0.0, 0.0],
        });
        self_loop.add_edge(edge("self_node", "self_node", "x"));
        assert!(matches!(
            ScriptEngine::evaluate(&self_loop),
            Err(ScriptError::CycleDetected { .. })
        ));
    }

    #[test]
    fn incremental_evaluation_skips_clean_upstream_and_matches_full_bit_for_bit()
    -> Result<(), ScriptError> {
        let mut graph = build_column_and_beam_graph(5.0);
        let initial = ScriptEngine::evaluate(&graph)?;
        assert_eq!(initial.evaluated_nodes.len(), 6);
        assert!(initial.skipped_nodes.is_empty());

        // Mutate only the `beams` node (depth_m 0.5 -> 0.75); upstream `bay_dx`, `grid`, `columns`,
        // and `beam_line` are clean and must be skipped.
        for node in &mut graph.nodes {
            if node.id == "beams" {
                node.kind = ScriptNodeKind::BeamSpan {
                    width_m: 0.3,
                    depth_m: 0.75,
                    category: "StructuralFraming".to_owned(),
                };
            }
        }

        let mut dirty = BTreeSet::new();
        dirty.insert("beams".to_owned());

        let incremental = ScriptEngine::evaluate_incremental(&graph, &initial, &dirty)?;
        let full = ScriptEngine::evaluate(&graph)?;

        assert_eq!(incremental.eval_order, full.eval_order);
        assert_eq!(incremental.outputs, full.outputs);
        assert_eq!(incremental.emitted_elements, full.emitted_elements);

        // Only `beams` and its downstream `collect` node were re-evaluated.
        assert_eq!(
            incremental.evaluated_nodes,
            vec!["beams".to_owned(), "collect".to_owned()]
        );
        assert_eq!(incremental.skipped_nodes.len(), 4);
        assert!(incremental.skipped_nodes.contains(&"bay_dx".to_owned()));
        assert!(incremental.skipped_nodes.contains(&"grid".to_owned()));
        assert!(incremental.skipped_nodes.contains(&"columns".to_owned()));
        assert!(incremental.skipped_nodes.contains(&"beam_line".to_owned()));

        Ok(())
    }

    #[test]
    fn script_graph_json_roundtrip_is_exact() -> Result<(), ScriptError> {
        let graph = build_column_and_beam_graph(7.5);
        let json = graph.to_json_pretty()?;
        let restored = ScriptGraph::from_json(&json)?;
        assert_eq!(graph, restored);

        let eval_orig = ScriptEngine::evaluate(&graph)?;
        let eval_restored = ScriptEngine::evaluate(&restored)?;
        assert_eq!(eval_orig, eval_restored);
        Ok(())
    }
}
