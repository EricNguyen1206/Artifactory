use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use agent_harness::{HarnessId, PermissionMode, ReasoningLevel};
use anyhow::{Context as _, Result};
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
    ContextFile {
        path: String,
    },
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
                .filter(|edge| {
                    edge.to == *node_id && !analysis.back_edge_ids.contains(&edge.id)
                })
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

pub fn default_workflows_dir() -> PathBuf {
    paths::config_dir().join("ai_workflows")
}

pub fn load_workflows(dir: &Path) -> Result<Vec<WorkflowGraph>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut workflows = Vec::new();
    for entry_result in fs::read_dir(dir)
        .with_context(|| format!("failed to read workflows directory {}", dir.display()))?
    {
        let entry = entry_result?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let content = fs::read_to_string(&path)
            .with_context(|| format!("failed to read workflow file {}", path.display()))?;
        let workflow: WorkflowGraph = serde_json::from_str(&content)
            .with_context(|| format!("failed to parse workflow file {}", path.display()))?;
        workflows.push(workflow);
    }
    workflows.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(workflows)
}

pub fn save_workflow(dir: &Path, workflow: &WorkflowGraph) -> Result<PathBuf> {
    fs::create_dir_all(dir)
        .with_context(|| format!("failed to create workflows directory {}", dir.display()))?;
    let file_path = dir.join(format!("{}.json", workflow.id));
    let serialized =
        serde_json::to_string_pretty(workflow).context("failed to serialize workflow")?;
    fs::write(&file_path, serialized)
        .with_context(|| format!("failed to write workflow file {}", file_path.display()))?;
    Ok(file_path)
}

pub fn delete_workflow(dir: &Path, workflow_id: Uuid) -> Result<()> {
    let file_path = dir.join(format!("{workflow_id}.json"));
    if file_path.exists() {
        fs::remove_file(&file_path)
            .with_context(|| format!("failed to delete workflow file {}", file_path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analyzes_cyclic_loop_template() {
        let workflow = WorkflowGraph::template_agents_skill_loop();
        let analysis = workflow.analyze_topology();
        assert_eq!(analysis.kind, TopologyKind::CyclicLoop);
        assert!(analysis.back_edge_ids.contains("e4"));
        assert_eq!(analysis.entry_node_ids, vec!["agents_md".to_string()]);
        assert_eq!(analysis.topological_order.len(), 4);
    }

    #[test]
    fn analyzes_dag_template() {
        let workflow = WorkflowGraph::template_db_to_ai_graph();
        let analysis = workflow.analyze_topology();
        assert_eq!(analysis.kind, TopologyKind::Dag);
        assert!(analysis.back_edge_ids.is_empty());
        assert_eq!(analysis.entry_node_ids.len(), 2);
        assert_eq!(analysis.topological_order.len(), 3);
    }

    #[test]
    fn round_trips_workflow_persistence() -> Result<()> {
        let temp_dir = tempfile::tempdir()?;
        let workflow = WorkflowGraph::template_agents_skill_loop();
        save_workflow(temp_dir.path(), &workflow)?;
        let loaded = load_workflows(temp_dir.path())?;
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded.first().map(|item| item.id), Some(workflow.id));
        delete_workflow(temp_dir.path(), workflow.id)?;
        assert!(load_workflows(temp_dir.path())?.is_empty());
        Ok(())
    }
}
