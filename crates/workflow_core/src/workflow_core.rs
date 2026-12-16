use std::collections::{HashMap, HashSet, VecDeque};

use agent_harness::{HarnessId, PermissionMode, ReasoningLevel};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConditionOperator {
    Contains,
    NotContains,
    MatchesRegex,
    Always,
}

impl ConditionOperator {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Contains => "contains",
            Self::NotContains => "not contains",
            Self::MatchesRegex => "regex",
            Self::Always => "always",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NodeKind {
    /// Loads a context file such as `AGENTS.md`, rules, or a spec document into downstream context.
    ContextFile { path: String },
    /// Runs a harness step with a specific `SKILL.md` skill attached.
    Skill {
        skill_name: String,
        skill_path: String,
        harness: HarnessId,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        reasoning: Option<ReasoningLevel>,
        prompt: String,
    },
    /// Runs a freeform agent harness step (Claude Code, Codex, OpenCode, Antigravity).
    HarnessStep {
        harness: HarnessId,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        reasoning: Option<ReasoningLevel>,
        #[serde(default)]
        permission: PermissionMode,
        prompt: String,
    },
    /// Executes a query against a saved `db_client` connection and feeds the output into AI context.
    DbQuery {
        connection_name: String,
        query: String,
        #[serde(default = "default_db_max_rows")]
        max_rows: usize,
    },
    /// Branches or loops back to an earlier node while the condition holds (up to `max_iterations`).
    ConditionLoop {
        operator: ConditionOperator,
        pattern: String,
        #[serde(default = "default_max_iterations")]
        max_iterations: u32,
    },
}

fn default_db_max_rows() -> usize {
    100
}

fn default_max_iterations() -> u32 {
    3
}

impl NodeKind {
    pub fn short_badge(&self) -> &'static str {
        match self {
            Self::ContextFile { .. } => "CTX",
            Self::Skill { .. } => "SKILL",
            Self::HarnessStep { .. } => "AGENT",
            Self::DbQuery { .. } => "DB",
            Self::ConditionLoop { .. } => "LOOP",
        }
    }

    pub fn display_type(&self) -> &'static str {
        match self {
            Self::ContextFile { .. } => "Context / AGENTS.md",
            Self::Skill { .. } => "Skill Step",
            Self::HarnessStep { .. } => "Harness Step",
            Self::DbQuery { .. } => "DB Query",
            Self::ConditionLoop { .. } => "Condition / Loop",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowNode {
    pub id: String,
    pub label: String,
    pub kind: NodeKind,
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeBranch {
    #[default]
    Always,
    OnTrue,
    OnFalse,
}

impl EdgeBranch {
    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::Always => None,
            Self::OnTrue => Some("true / loop"),
            Self::OnFalse => Some("false / exit"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowEdge {
    pub id: String,
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub branch: EdgeBranch,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowGraph {
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub cwd: Option<String>,
    pub nodes: Vec<WorkflowNode>,
    pub edges: Vec<WorkflowEdge>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopologyKind {
    Dag,
    CyclicLoop,
}

impl TopologyKind {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Dag => "GRAPH (DAG)",
            Self::CyclicLoop => "LOOP (CYCLIC)",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopologyAnalysis {
    pub kind: TopologyKind,
    pub back_edge_ids: HashSet<String>,
    pub entry_node_ids: Vec<String>,
    pub topological_order: Vec<String>,
}

impl WorkflowGraph {
    pub fn analyze_topology(&self) -> TopologyAnalysis {
        let node_ids: HashSet<&str> = self.nodes.iter().map(|node| node.id.as_str()).collect();
        let mut outgoing: HashMap<&str, Vec<&WorkflowEdge>> = HashMap::new();

        for node in &self.nodes {
            outgoing.entry(node.id.as_str()).or_default();
        }

        for edge in &self.edges {
            if node_ids.contains(edge.from.as_str()) && node_ids.contains(edge.to.as_str()) {
                outgoing.entry(edge.from.as_str()).or_default().push(edge);
            }
        }

        let mut back_edge_ids = HashSet::new();
        let mut visiting: HashSet<&str> = HashSet::new();
        let mut visited: HashSet<&str> = HashSet::new();

        for node in &self.nodes {
            if !visited.contains(node.id.as_str()) {
                detect_back_edges(
                    node.id.as_str(),
                    &outgoing,
                    &mut visiting,
                    &mut visited,
                    &mut back_edge_ids,
                );
            }
        }

        let mut dag_in_degree: HashMap<&str, usize> = self
            .nodes
            .iter()
            .map(|node| (node.id.as_str(), 0))
            .collect();
        let mut dag_outgoing: HashMap<&str, Vec<&str>> = HashMap::new();

        for edge in &self.edges {
            if back_edge_ids.contains(&edge.id) {
                continue;
            }
            if node_ids.contains(edge.from.as_str()) && node_ids.contains(edge.to.as_str()) {
                dag_outgoing
                    .entry(edge.from.as_str())
                    .or_default()
                    .push(edge.to.as_str());
                *dag_in_degree.entry(edge.to.as_str()).or_insert(0) += 1;
            }
        }

        let entry_node_ids: Vec<String> = self
            .nodes
            .iter()
            .filter(|node| dag_in_degree.get(node.id.as_str()).copied().unwrap_or(0) == 0)
            .map(|node| node.id.clone())
            .collect();

        let mut queue: VecDeque<&str> = entry_node_ids.iter().map(String::as_str).collect();
        let mut topological_order = Vec::with_capacity(self.nodes.len());

        while let Some(current) = queue.pop_front() {
            topological_order.push(current.to_string());
            if let Some(neighbors) = dag_outgoing.get(current) {
                for &neighbor in neighbors {
                    if let Some(degree) = dag_in_degree.get_mut(neighbor) {
                        *degree = degree.saturating_sub(1);
                        if *degree == 0 {
                            queue.push_back(neighbor);
                        }
                    }
                }
            }
        }

        let kind = if back_edge_ids.is_empty() {
            TopologyKind::Dag
        } else {
            TopologyKind::CyclicLoop
        };

        TopologyAnalysis {
            kind,
            back_edge_ids,
            entry_node_ids,
            topological_order,
        }
    }

    pub fn auto_layout(&mut self) {
        let analysis = self.analyze_topology();
        let mut depth_by_node: HashMap<String, usize> = HashMap::new();

        for node_id in &analysis.topological_order {
            let parent_depth = self
                .edges
                .iter()
                .filter(|edge| edge.to == *node_id && !analysis.back_edge_ids.contains(&edge.id))
                .filter_map(|edge| depth_by_node.get(&edge.from).copied())
                .max();
            let depth = parent_depth.map_or(0, |value| value + 1);
            depth_by_node.insert(node_id.clone(), depth);
        }

        let mut rows_per_column: HashMap<usize, usize> = HashMap::new();
        for node in &mut self.nodes {
            let column = depth_by_node.get(&node.id).copied().unwrap_or(0);
            let row = rows_per_column.entry(column).or_insert(0);
            node.x = 48.0 + (column as f32) * 280.0;
            node.y = 48.0 + (*row as f32) * 150.0;
            *row += 1;
        }
    }

    pub fn template_agents_skill_loop() -> Self {
        let mut workflow = Self {
            id: Uuid::new_v4(),
            name: "AGENTS.md + Skill Review Loop".to_string(),
            description: "Loads AGENTS.md rules, runs a Skill step, verifies output, and loops back if issues remain.".to_string(),
            cwd: None,
            nodes: vec![
                WorkflowNode {
                    id: "agents_md".to_string(),
                    label: "AGENTS.md Rules".to_string(),
                    kind: NodeKind::ContextFile {
                        path: "AGENTS.md".to_string(),
                    },
                    x: 48.0,
                    y: 80.0,
                },
                WorkflowNode {
                    id: "implement".to_string(),
                    label: "Implement with Skill".to_string(),
                    kind: NodeKind::Skill {
                        skill_name: "ponytail".to_string(),
                        skill_path: String::new(),
                        harness: HarnessId::ClaudeCode,
                        model: None,
                        reasoning: Some(ReasoningLevel::Medium),
                        prompt: "Follow the loaded rules and complete the task. Previous review feedback (if any):\n{{review.output}}".to_string(),
                    },
                    x: 330.0,
                    y: 80.0,
                },
                WorkflowNode {
                    id: "review".to_string(),
                    label: "Verify & Review".to_string(),
                    kind: NodeKind::HarnessStep {
                        harness: HarnessId::ClaudeCode,
                        model: None,
                        reasoning: Some(ReasoningLevel::Medium),
                        permission: PermissionMode::ReadOnly,
                        prompt: "Review the output below against AGENTS.md. Reply with PASS if clean, or NEEDS_FIX with concrete issues:\n{{implement.output}}".to_string(),
                    },
                    x: 610.0,
                    y: 80.0,
                },
                WorkflowNode {
                    id: "loop_gate".to_string(),
                    label: "Needs Fix?".to_string(),
                    kind: NodeKind::ConditionLoop {
                        operator: ConditionOperator::Contains,
                        pattern: "NEEDS_FIX".to_string(),
                        max_iterations: 3,
                    },
                    x: 890.0,
                    y: 80.0,
                },
            ],
            edges: vec![
                WorkflowEdge {
                    id: "e1".to_string(),
                    from: "agents_md".to_string(),
                    to: "implement".to_string(),
                    branch: EdgeBranch::Always,
                },
                WorkflowEdge {
                    id: "e2".to_string(),
                    from: "implement".to_string(),
                    to: "review".to_string(),
                    branch: EdgeBranch::Always,
                },
                WorkflowEdge {
                    id: "e3".to_string(),
                    from: "review".to_string(),
                    to: "loop_gate".to_string(),
                    branch: EdgeBranch::Always,
                },
                WorkflowEdge {
                    id: "e4".to_string(),
                    from: "loop_gate".to_string(),
                    to: "implement".to_string(),
                    branch: EdgeBranch::OnTrue,
                },
            ],
        };
        workflow.auto_layout();
        workflow
    }

    pub fn template_db_to_ai_graph() -> Self {
        let mut workflow = Self {
            id: Uuid::new_v4(),
            name: "DB Query -> AI Analysis (DAG)".to_string(),
            description: "Fetches live rows from a saved DB connection and summarizes insights with an agent harness.".to_string(),
            cwd: None,
            nodes: vec![
                WorkflowNode {
                    id: "agents_md".to_string(),
                    label: "AGENTS.md Context".to_string(),
                    kind: NodeKind::ContextFile {
                        path: "AGENTS.md".to_string(),
                    },
                    x: 48.0,
                    y: 48.0,
                },
                WorkflowNode {
                    id: "db_fetch".to_string(),
                    label: "Query Database".to_string(),
                    kind: NodeKind::DbQuery {
                        connection_name: "Local Postgres".to_string(),
                        query: "SELECT table_name FROM information_schema.tables WHERE table_schema = 'public' LIMIT 50;".to_string(),
                        max_rows: 100,
                    },
                    x: 48.0,
                    y: 200.0,
                },
                WorkflowNode {
                    id: "analyze".to_string(),
                    label: "AI Schema Analyst".to_string(),
                    kind: NodeKind::HarnessStep {
                        harness: HarnessId::ClaudeCode,
                        model: None,
                        reasoning: Some(ReasoningLevel::Medium),
                        permission: PermissionMode::ReadOnly,
                        prompt: "Analyze these database query results and propose optimizations:\n{{db_fetch.output}}".to_string(),
                    },
                    x: 340.0,
                    y: 120.0,
                },
            ],
            edges: vec![
                WorkflowEdge {
                    id: "e1".to_string(),
                    from: "agents_md".to_string(),
                    to: "analyze".to_string(),
                    branch: EdgeBranch::Always,
                },
                WorkflowEdge {
                    id: "e2".to_string(),
                    from: "db_fetch".to_string(),
                    to: "analyze".to_string(),
                    branch: EdgeBranch::Always,
                },
            ],
        };
        workflow.auto_layout();
        workflow
    }
}

fn detect_back_edges<'a>(
    node_id: &'a str,
    outgoing: &HashMap<&'a str, Vec<&'a WorkflowEdge>>,
    visiting: &mut HashSet<&'a str>,
    visited: &mut HashSet<&'a str>,
    back_edge_ids: &mut HashSet<String>,
) {
    visiting.insert(node_id);
    if let Some(edges) = outgoing.get(node_id) {
        for edge in edges {
            let target = edge.to.as_str();
            if visiting.contains(target) {
                back_edge_ids.insert(edge.id.clone());
            } else if !visited.contains(target) {
                detect_back_edges(target, outgoing, visiting, visited, back_edge_ids);
            }
        }
    }
    visiting.remove(node_id);
    visited.insert(node_id);
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoordinatorRef {
    Local,
    Server { profile: Uuid, server: Uuid },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortDirection {
    Input,
    Output,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortType {
    Flow,
    Text,
    Json,
    Artifact(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Port {
    pub name: String,
    pub direction: PortDirection,
    pub kind: PortType,
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Endpoint {
    pub node: String,
    pub port: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Binding {
    Task,
    ThreadSummary,
    Iteration,
    Static(serde_json::Value),
    Output { source: Endpoint, revision: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionPolicy {
    Automatic,
    Manual,
    Approval,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub id: String,
    pub label: String,
    pub node_type: String,
    pub version: u32,
    #[serde(default = "default_type_version")]
    pub type_version: f64,
    #[serde(default)]
    pub parameters: serde_json::Value,
    #[serde(default)]
    pub on_error: OnError,
    #[serde(default)]
    pub retry_on_fail: bool,
    #[serde(default)]
    pub always_output_data: bool,
    #[serde(default)]
    pub credential: Option<Uuid>,
    pub configuration: serde_json::Value,
    pub x: f32,
    pub y: f32,
    pub ports: Vec<Port>,
    pub bindings: std::collections::BTreeMap<String, Binding>,
    pub worker: Option<Uuid>,
    pub policy: ExecutionPolicy,
    /// The original n8n node object, kept so export can round-trip keys Wu does
    /// not model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<serde_json::Value>,
}

fn default_type_version() -> f64 {
    1.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnError {
    #[default]
    Stop,
    Continue,
    ErrorOutput,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    Flow,
    Data,
    Async,
    Bidi {
        initiator: String,
        max_turns: u32,
        timeout_ms: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edge {
    pub id: String,
    pub from: Endpoint,
    pub to: Endpoint,
    pub branch: EdgeBranch,
    pub kind: EdgeKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphV2 {
    pub version: u32,
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub cwd: Option<String>,
    pub profile: Uuid,
    pub workspace: Option<Uuid>,
    pub coordinator: CoordinatorRef,
    pub revision: u64,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    /// The original n8n file minus `nodes`, `connections` and `wu`, kept so
    /// export can round-trip file-level keys Wu does not model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Document {
    Legacy(WorkflowGraph),
    V2(GraphV2),
    N8n(n8n::WorkflowFile),
    Unsupported { version: u64, name: Option<String> },
}

impl Document {
    pub fn name(&self) -> &str {
        match self {
            Self::Legacy(graph) => &graph.name,
            Self::V2(graph) => &graph.name,
            Self::N8n(file) => &file.name,
            Self::Unsupported { name, .. } => name.as_deref().unwrap_or("Unknown workflow"),
        }
    }
}

pub fn read_document(bytes: &[u8]) -> Result<Document> {
    #[derive(Deserialize)]
    struct Header {
        #[serde(default = "legacy_version")]
        version: u64,
    }
    fn legacy_version() -> u64 {
        1
    }

    // A file nested past serde_json's depth limit cannot be loaded, but it must
    // still be listed; it is classified from its header and kept read-only.
    fn too_deep(error: &serde_json::Error) -> bool {
        error.to_string().contains("recursion limit exceeded")
    }
    fn unsupported(version: u64, bytes: &[u8]) -> Document {
        #[derive(Deserialize)]
        struct DisplayName {
            name: Option<String>,
        }

        // Future formats may change even the type of the optional display name.
        let name = serde_json::from_slice::<DisplayName>(bytes)
            .ok()
            .and_then(|metadata| metadata.name);
        Document::Unsupported { version, name }
    }

    if n8n::looks_like_n8n(bytes)? {
        return match n8n::read(bytes) {
            Ok(file) => Ok(Document::N8n(file)),
            Err(error)
                if error
                    .downcast_ref::<serde_json::Error>()
                    .is_some_and(too_deep) =>
            {
                Ok(unsupported(0, bytes))
            }
            Err(error) => Err(error),
        };
    }

    let version = serde_json::from_slice::<Header>(bytes)?.version;
    let parsed = match version {
        1 => serde_json::from_slice(bytes).map(Document::Legacy),
        2 => serde_json::from_slice::<GraphV2>(bytes).map(Document::V2),
        _ => return Ok(unsupported(version, bytes)),
    };
    match parsed {
        Ok(Document::V2(graph)) => {
            ensure!(!graph.profile.is_nil(), "Missing workflow profile");
            if let CoordinatorRef::Server { profile, server } = graph.coordinator {
                ensure!(
                    profile == graph.profile && !server.is_nil(),
                    "Invalid server for workflow profile"
                );
            }
            Ok(Document::V2(graph))
        }
        Ok(document) => Ok(document),
        Err(error) if too_deep(&error) => Ok(unsupported(version, bytes)),
        Err(error) => Err(error.into()),
    }
}

impl WorkflowGraph {
    pub fn to_v2(&self, profile: Uuid) -> Result<GraphV2> {
        ensure!(!profile.is_nil(), "Choose a profile before upgrading");
        let mut node_ids = HashSet::new();
        let mut nodes = Vec::new();
        for node in &self.nodes {
            ensure!(
                !node.id.is_empty() && node_ids.insert(&node.id),
                "Empty or duplicate node ID: {}",
                node.id
            );
            let configuration = serde_json::to_value(&node.kind)?;
            let node_type = configuration
                .get("type")
                .and_then(|value| value.as_str())
                .ok_or_else(|| anyhow::anyhow!("Missing node type for {}", node.id))?;
            let ports = migrated_ports(node_type);
            nodes.push(Node {
                id: node.id.clone(),
                label: node.label.clone(),
                node_type: node_type.to_owned(),
                version: 1,
                type_version: 1.0,
                parameters: serde_json::json!({}),
                on_error: OnError::Stop,
                retry_on_fail: false,
                always_output_data: false,
                credential: None,
                configuration,
                x: node.x,
                y: node.y,
                ports,
                bindings: Default::default(),
                worker: None,
                policy: ExecutionPolicy::Automatic,
                source: None,
            });
        }
        let mut edge_ids = HashSet::new();
        let mut edges = Vec::new();
        for edge in &self.edges {
            ensure!(
                !edge.id.is_empty() && edge_ids.insert(&edge.id),
                "Empty or duplicate edge ID: {}",
                edge.id
            );
            ensure!(
                node_ids.contains(&edge.from) && node_ids.contains(&edge.to),
                "Missing endpoint for edge {}",
                edge.id
            );
            let port = match edge.branch {
                EdgeBranch::Always => "out",
                EdgeBranch::OnTrue => "true",
                EdgeBranch::OnFalse => "false",
            };
            ensure!(
                nodes.iter().any(|node| node.id == edge.from
                    && node.ports.iter().any(|output| output.name == port)),
                "Missing branch port on {}",
                edge.from
            );
            edges.push(Edge {
                id: edge.id.clone(),
                from: Endpoint {
                    node: edge.from.clone(),
                    port: port.into(),
                },
                to: Endpoint {
                    node: edge.to.clone(),
                    port: "in".into(),
                },
                branch: edge.branch,
                kind: EdgeKind::Flow,
            });
        }
        Ok(GraphV2 {
            version: 2,
            id: self.id,
            name: self.name.clone(),
            description: self.description.clone(),
            cwd: self.cwd.clone(),
            profile,
            workspace: None,
            coordinator: CoordinatorRef::Local,
            revision: 1,
            nodes,
            edges,
            source: None,
        })
    }
}

pub fn migrated_ports(node_type: &str) -> Vec<Port> {
    let mut ports = vec![
        Port {
            name: "in".into(),
            direction: PortDirection::Input,
            kind: PortType::Flow,
            required: false,
        },
        Port {
            name: "out".into(),
            direction: PortDirection::Output,
            kind: PortType::Flow,
            required: false,
        },
        Port {
            name: "output".into(),
            direction: PortDirection::Output,
            kind: PortType::Text,
            required: false,
        },
    ];
    if node_type == "condition_loop" {
        for name in ["true", "false"] {
            ports.push(Port {
                name: name.into(),
                direction: PortDirection::Output,
                kind: PortType::Flow,
                required: false,
            });
        }
    }

    ports
}

pub mod validation;
pub use validation::{Catalog, ExecutionPlan, try_connect, validate};

pub mod scheduler;
pub use scheduler::{Attempt, Command, OutputRef, RunEvent, RunStatus, Scheduler, port_branch};

pub mod n8n;

pub mod items;
pub use items::{
    BinaryRef, Item, Items, NodeOutput, OutputMode, item, paired_item, split_by_paired,
};

pub mod expression;
pub use expression::{Compiled, Outcome, PathStep, Scope, Segment, compile, evaluate, render};

pub mod nodes;
pub use nodes::{Failure, RunContext, run};
