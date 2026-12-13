use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use agent_harness::{
    AcpHarness, AgentEvent, CancellationToken, ClaudeHarness, CodexHarness, DoneStatus, Harness,
    HarnessId, OpencodeHarness, PermissionMode, ReasoningLevel, RunControls, RunRequest, Skill,
    SkillRef,
};
use anyhow::{Context as _, Result};
use futures::StreamExt as _;
use regex::Regex;
use tokio::sync::{mpsc, oneshot, watch};

use crate::graph::{
    ConditionOperator, EdgeBranch, NodeKind, TopologyKind, WorkflowGraph, WorkflowNode,
};

const MAX_TOTAL_STEPS: u32 = 100;
const MAX_CONTEXT_FILE_BYTES: usize = 512 * 1024;
const MAX_TOOL_CALL_SUMMARY_CHARS: usize = 120;
const SKILL_DISCOVERY_MAX_DEPTH: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NodeRunStatus {
    #[default]
    Idle,
    Running,
    Completed,
    Failed,
    Skipped,
}

#[derive(Debug, Clone)]
pub struct NodeIterationRecord {
    pub iteration: u32,
    pub effective_context: String,
    pub output: String,
    pub tool_calls: Vec<String>,
    pub elapsed_ms: u64,
    pub status: NodeRunStatus,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct NodeRunState {
    pub status: NodeRunStatus,
    pub current_iteration: u32,
    pub iterations: Vec<NodeIterationRecord>,
}

impl NodeRunState {
    pub fn latest_output(&self) -> Option<&str> {
        self.iterations.last().map(|record| record.output.as_str())
    }
}

#[derive(Debug, Clone)]
pub struct WorkflowRunSnapshot {
    pub is_running: bool,
    pub topology: TopologyKind,
    pub active_node_id: Option<String>,
    pub node_states: HashMap<String, NodeRunState>,
    pub edge_traversals: HashMap<String, u32>,
    pub total_steps_executed: u32,
    pub error: Option<String>,
}

impl WorkflowRunSnapshot {
    pub fn initial(workflow: &WorkflowGraph) -> Self {
        let analysis = workflow.analyze_topology();
        let node_states = workflow
            .nodes
            .iter()
            .map(|node| (node.id.clone(), NodeRunState::default()))
            .collect();
        let edge_traversals = workflow
            .edges
            .iter()
            .map(|edge| (edge.id.clone(), 0))
            .collect();
        Self {
            is_running: false,
            topology: analysis.kind,
            active_node_id: None,
            node_states,
            edge_traversals,
            total_steps_executed: 0,
            error: None,
        }
    }
}

pub fn create_harness(harness_id: HarnessId) -> Arc<dyn Harness> {
    match harness_id {
        HarnessId::ClaudeCode => Arc::new(ClaudeHarness::new()),
        HarnessId::Codex => Arc::new(CodexHarness::new()),
        HarnessId::Opencode => Arc::new(OpencodeHarness::new()),
        HarnessId::Antigravity => {
            Arc::new(AcpHarness::new(&agent_harness::antigravity::ANTIGRAVITY))
        }
    }
}

pub async fn discover_harness_skills(harness_id: HarnessId, cwd: &Path) -> Result<Vec<Skill>> {
    let harness = create_harness(harness_id);
    harness
        .skills(cwd)
        .await
        .with_context(|| format!("failed to discover skills for {harness_id:?}"))
}

pub fn discover_workspace_context_files(cwd: &Path) -> Vec<String> {
    let mut discovered = Vec::new();
    let mut seen = HashSet::new();

    for candidate in ["AGENTS.md", "CLAUDE.md", ".cursorrules", "README.md"] {
        if cwd.join(candidate).is_file() && seen.insert(candidate.to_string()) {
            discovered.push(candidate.to_string());
        }
    }

    let mut skill_files = Vec::new();
    for relative_root in [".agents/skills", ".claude/skills"] {
        let root_path = cwd.join(relative_root);
        if root_path.is_dir() {
            collect_skill_files(cwd, &root_path, 0, &mut skill_files);
        }
    }
    skill_files.sort();
    for path in skill_files {
        if seen.insert(path.clone()) {
            discovered.push(path);
        }
    }

    discovered
}

fn collect_skill_files(cwd: &Path, directory: &Path, depth: usize, output: &mut Vec<String>) {
    if depth > SKILL_DISCOVERY_MAX_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry_result in entries {
        let Ok(entry) = entry_result else {
            continue;
        };
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_skill_files(cwd, &path, depth + 1, output);
        } else if file_type.is_file()
            && path.file_name().and_then(|name| name.to_str()) == Some("SKILL.md")
            && let Ok(relative) = path.strip_prefix(cwd)
        {
            output.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
}

pub async fn run_workflow(
    workflow: WorkflowGraph,
    cwd: PathBuf,
    cancel: CancellationToken,
    updates: watch::Sender<WorkflowRunSnapshot>,
) -> Result<WorkflowRunSnapshot> {
    let analysis = workflow.analyze_topology();
    let mut snapshot = WorkflowRunSnapshot::initial(&workflow);
    snapshot.is_running = true;
    updates.send_replace(snapshot.clone());

    let node_by_id: HashMap<&str, &WorkflowNode> = workflow
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node))
        .collect();

    let mut ready_queue: VecDeque<String> = if !analysis.entry_node_ids.is_empty() {
        analysis.entry_node_ids.into_iter().collect()
    } else if let Some(first_node) = workflow.nodes.first() {
        VecDeque::from([first_node.id.clone()])
    } else {
        VecDeque::new()
    };

    let mut loop_true_counts: HashMap<String, u32> = HashMap::new();

    while let Some(node_id) = ready_queue.pop_front() {
        if cancel.is_cancelled() {
            snapshot.is_running = false;
            snapshot.active_node_id = None;
            snapshot.error = Some("Workflow cancelled.".to_string());
            updates.send_replace(snapshot.clone());
            return Ok(snapshot);
        }

        if snapshot.total_steps_executed >= MAX_TOTAL_STEPS {
            let message = format!("Workflow exceeded safety limit of {MAX_TOTAL_STEPS} steps.");
            snapshot.is_running = false;
            snapshot.active_node_id = None;
            snapshot.error = Some(message.clone());
            updates.send_replace(snapshot.clone());
            anyhow::bail!("{message}");
        }

        let Some(&node) = node_by_id.get(node_id.as_str()) else {
            continue;
        };

        let effective_context =
            build_effective_context(&workflow, &node_by_id, &snapshot.node_states, &node.id);

        snapshot.total_steps_executed += 1;
        snapshot.active_node_id = Some(node.id.clone());

        let iteration = {
            let state = snapshot.node_states.entry(node.id.clone()).or_default();
            state.status = NodeRunStatus::Running;
            state.current_iteration += 1;
            let iteration_number = state.current_iteration;
            state.iterations.push(NodeIterationRecord {
                iteration: iteration_number,
                effective_context: effective_context.clone(),
                output: String::new(),
                tool_calls: Vec::new(),
                elapsed_ms: 0,
                status: NodeRunStatus::Running,
                error: None,
            });
            iteration_number
        };
        updates.send_replace(snapshot.clone());

        let started_at = Instant::now();
        let execution_result = execute_node(
            node,
            &cwd,
            &effective_context,
            &cancel,
            &mut snapshot,
            &updates,
            &mut loop_true_counts,
        )
        .await;
        let elapsed_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);

        match execution_result {
            Ok(outcome) => {
                if let Some(state) = snapshot.node_states.get_mut(&node.id) {
                    state.status = NodeRunStatus::Completed;
                    if let Some(record) = state.iterations.last_mut() {
                        record.iteration = iteration;
                        record.output = outcome.output;
                        record.elapsed_ms = elapsed_ms;
                        record.status = NodeRunStatus::Completed;
                        record.error = None;
                    }
                }

                for edge in workflow.edges.iter().filter(|edge| edge.from == node.id) {
                    let should_follow = match outcome.branch_selection {
                        BranchSelection::All => true,
                        BranchSelection::TrueAndAlways => {
                            matches!(edge.branch, EdgeBranch::OnTrue | EdgeBranch::Always)
                        }
                        BranchSelection::FalseOnly => edge.branch == EdgeBranch::OnFalse,
                    };
                    if should_follow {
                        *snapshot.edge_traversals.entry(edge.id.clone()).or_insert(0) += 1;
                        if !ready_queue.contains(&edge.to) {
                            ready_queue.push_back(edge.to.clone());
                        }
                    }
                }

                updates.send_replace(snapshot.clone());
            }
            Err(error) => {
                let error_message = error.to_string();
                if let Some(state) = snapshot.node_states.get_mut(&node.id) {
                    state.status = NodeRunStatus::Failed;
                    if let Some(record) = state.iterations.last_mut() {
                        record.iteration = iteration;
                        record.elapsed_ms = elapsed_ms;
                        record.status = NodeRunStatus::Failed;
                        record.error = Some(error_message.clone());
                    }
                }
                snapshot.is_running = false;
                snapshot.active_node_id = None;
                if cancel.is_cancelled() {
                    snapshot.error = Some("Workflow cancelled.".to_string());
                    updates.send_replace(snapshot.clone());
                    return Ok(snapshot);
                }
                snapshot.error = Some(format!("Node `{}` failed: {error_message}", node.label));
                updates.send_replace(snapshot.clone());
                return Err(error);
            }
        }
    }

    snapshot.is_running = false;
    snapshot.active_node_id = None;
    updates.send_replace(snapshot.clone());
    Ok(snapshot)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BranchSelection {
    All,
    TrueAndAlways,
    FalseOnly,
}

struct NodeExecutionOutcome {
    output: String,
    branch_selection: BranchSelection,
}

async fn execute_node(
    node: &WorkflowNode,
    cwd: &Path,
    effective_context: &str,
    cancel: &CancellationToken,
    snapshot: &mut WorkflowRunSnapshot,
    updates: &watch::Sender<WorkflowRunSnapshot>,
    loop_true_counts: &mut HashMap<String, u32>,
) -> Result<NodeExecutionOutcome> {
    match &node.kind {
        NodeKind::ContextFile { path } => {
            let output = read_context_file(cwd, path)?;
            Ok(NodeExecutionOutcome {
                output,
                branch_selection: BranchSelection::All,
            })
        }
        NodeKind::Skill {
            skill_name,
            skill_path,
            harness,
            model,
            reasoning,
            prompt,
        } => {
            let mut resolved_skill_path = skill_path.trim().to_string();
            if resolved_skill_path.is_empty() && !skill_name.trim().is_empty() {
                match discover_harness_skills(*harness, cwd).await {
                    Ok(skills) => {
                        if let Some(found_path) = skills
                            .into_iter()
                            .find(|skill| skill.name.eq_ignore_ascii_case(skill_name))
                            .and_then(|skill| skill.path)
                            .filter(|path| !path.trim().is_empty())
                        {
                            resolved_skill_path = found_path;
                        }
                    }
                    Err(error) => {
                        log::warn!(
                            "failed to resolve skill `{skill_name}` for {harness:?}: {error}"
                        );
                    }
                }
            }

            let mut skills = Vec::new();
            let mut effective_prompt = interpolate_template(prompt, &snapshot.node_states);
            if !resolved_skill_path.is_empty() {
                skills.push(SkillRef {
                    name: skill_name.clone(),
                    path: resolved_skill_path,
                });
            } else if !skill_name.trim().is_empty() {
                effective_prompt = format!("[Use skill: {skill_name}]\n\n{effective_prompt}");
            }

            let output = execute_harness_step(
                &node.id,
                *harness,
                model.as_deref(),
                *reasoning,
                PermissionMode::Auto,
                skills,
                effective_context,
                &effective_prompt,
                cwd,
                cancel,
                snapshot,
                updates,
            )
            .await?;

            Ok(NodeExecutionOutcome {
                output,
                branch_selection: BranchSelection::All,
            })
        }
        NodeKind::HarnessStep {
            harness,
            model,
            reasoning,
            permission,
            prompt,
        } => {
            let interpolated_prompt = interpolate_template(prompt, &snapshot.node_states);
            let output = execute_harness_step(
                &node.id,
                *harness,
                model.as_deref(),
                *reasoning,
                *permission,
                Vec::new(),
                effective_context,
                &interpolated_prompt,
                cwd,
                cancel,
                snapshot,
                updates,
            )
            .await?;

            Ok(NodeExecutionOutcome {
                output,
                branch_selection: BranchSelection::All,
            })
        }
        NodeKind::DbQuery {
            connection_name,
            query,
            max_rows,
        } => {
            let connections_path = db_client::connection::default_connections_path();
            let connections = db_client::connection::load_connections(&connections_path)?;
            let config = connections
                .iter()
                .find(|connection| connection.name.eq_ignore_ascii_case(connection_name))
                .with_context(|| {
                    format!(
                        "database connection `{connection_name}` not found in {}",
                        connections_path.display()
                    )
                })?;

            let driver = db_client::drivers::connect(config).await?;
            let interpolated_query = interpolate_template(query, &snapshot.node_states);
            let execution_result = driver.execute(&interpolated_query, *max_rows).await;
            if let Err(disconnect_error) = driver.disconnect().await {
                log::warn!(
                    "failed to disconnect database `{connection_name}` cleanly: {disconnect_error}"
                );
            }
            let execution = execution_result?;
            let output = db_client::export::format_as_json(&execution.result)?;

            Ok(NodeExecutionOutcome {
                output,
                branch_selection: BranchSelection::All,
            })
        }
        NodeKind::ConditionLoop {
            operator,
            pattern,
            max_iterations,
        } => {
            let condition_met = evaluate_condition(*operator, pattern, effective_context)?;
            let true_count = loop_true_counts.get(&node.id).copied().unwrap_or(0);
            if condition_met && true_count < *max_iterations {
                let next_count = true_count + 1;
                loop_true_counts.insert(node.id.clone(), next_count);
                Ok(NodeExecutionOutcome {
                    output: format!(
                        "Condition matched (iter {next_count}/{max_iterations}) -> continuing loop"
                    ),
                    branch_selection: BranchSelection::TrueAndAlways,
                })
            } else {
                let reason = if condition_met {
                    format!("max_iterations {max_iterations} reached")
                } else {
                    "condition false".to_string()
                };
                Ok(NodeExecutionOutcome {
                    output: format!("Loop exited ({reason})"),
                    branch_selection: BranchSelection::FalseOnly,
                })
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_harness_step(
    node_id: &str,
    harness_id: HarnessId,
    model: Option<&str>,
    reasoning: Option<ReasoningLevel>,
    permission: PermissionMode,
    skills: Vec<SkillRef>,
    effective_context: &str,
    interpolated_prompt: &str,
    cwd: &Path,
    cancel: &CancellationToken,
    snapshot: &mut WorkflowRunSnapshot,
    updates: &watch::Sender<WorkflowRunSnapshot>,
) -> Result<String> {
    let full_prompt = if effective_context.is_empty() {
        interpolated_prompt.to_string()
    } else if interpolated_prompt.is_empty() {
        effective_context.to_string()
    } else {
        format!("{effective_context}\n\n{interpolated_prompt}")
    };

    let request = RunRequest {
        prompt: full_prompt,
        model: model.map(str::to_string),
        reasoning,
        model_options: serde_json::Map::new(),
        cwd: cwd.to_string_lossy().into_owned(),
        permission,
        resume: None,
        fork: None,
        attachments: Vec::new(),
        skills,
        auto_compact_tokens: None,
        chrome: false,
        drop_prompt: None,
        ephemeral: true,
    };

    let (_steering_sender, steering_receiver) = mpsc::channel(8);
    let (_permission_sender, permission_receiver) = watch::channel(permission);
    let controls = RunControls {
        request_input: Box::new(|_questions| {
            let (_sender, receiver) = oneshot::channel();
            receiver
        }),
        steering: steering_receiver,
        interrupt: cancel.clone(),
        permission: permission_receiver,
    };

    let harness = create_harness(harness_id);
    let mut event_stream = harness
        .run(request, controls)
        .await
        .with_context(|| format!("failed to start harness {harness_id:?}"))?;

    let mut output = String::new();
    let mut stream_error: Option<String> = None;

    while let Some(event_result) = event_stream.next().await {
        if cancel.is_cancelled() {
            anyhow::bail!("Workflow cancelled.");
        }
        let event = event_result.with_context(|| format!("harness {harness_id:?} stream error"))?;
        match event {
            AgentEvent::TextDelta { text } => {
                output.push_str(&text);
                if let Some(record) = snapshot
                    .node_states
                    .get_mut(node_id)
                    .and_then(|state| state.iterations.last_mut())
                {
                    record.output = output.clone();
                }
                updates.send_replace(snapshot.clone());
            }
            AgentEvent::ToolCall { call, .. } => {
                let summary = truncate_chars(&format!("{call:?}"), MAX_TOOL_CALL_SUMMARY_CHARS);
                if let Some(record) = snapshot
                    .node_states
                    .get_mut(node_id)
                    .and_then(|state| state.iterations.last_mut())
                {
                    record.tool_calls.push(summary);
                }
                updates.send_replace(snapshot.clone());
            }
            AgentEvent::Error { message } => {
                stream_error = Some(message);
            }
            AgentEvent::Done {
                status,
                result,
                error,
                ..
            } => {
                if output.is_empty()
                    && let Some(result_text) = result
                {
                    output = result_text;
                }
                match status {
                    DoneStatus::Completed => {}
                    DoneStatus::Interrupted => {
                        anyhow::bail!("Harness step interrupted.");
                    }
                    DoneStatus::Errored => {
                        let message = error
                            .or_else(|| stream_error.take())
                            .unwrap_or_else(|| "Harness step failed.".to_string());
                        anyhow::bail!("{message}");
                    }
                }
            }
            _ => {}
        }
    }

    if let Some(message) = stream_error {
        anyhow::bail!("{message}");
    }

    Ok(output)
}

fn read_context_file(cwd: &Path, raw_path: &str) -> Result<String> {
    let candidate = Path::new(raw_path);
    let resolved_path = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        cwd.join(candidate)
    };
    let file = fs::File::open(&resolved_path)
        .with_context(|| format!("failed to open context file {}", resolved_path.display()))?;
    let mut buffer = Vec::new();
    file.take(MAX_CONTEXT_FILE_BYTES as u64)
        .read_to_end(&mut buffer)
        .with_context(|| format!("failed to read context file {}", resolved_path.display()))?;
    Ok(String::from_utf8_lossy(&buffer).into_owned())
}

fn build_effective_context(
    workflow: &WorkflowGraph,
    node_by_id: &HashMap<&str, &WorkflowNode>,
    node_states: &HashMap<String, NodeRunState>,
    target_node_id: &str,
) -> String {
    let mut sections = Vec::new();
    let mut seen_parents = HashSet::new();

    for edge in &workflow.edges {
        if edge.to != target_node_id || !seen_parents.insert(edge.from.as_str()) {
            continue;
        }
        let Some(&parent_node) = node_by_id.get(edge.from.as_str()) else {
            continue;
        };
        if let Some(output) = node_states
            .get(&parent_node.id)
            .and_then(NodeRunState::latest_output)
        {
            sections.push(format!(
                "### Context from {} ({})\n{}",
                parent_node.label, parent_node.id, output
            ));
        }
    }

    sections.join("\n\n")
}

pub(crate) fn interpolate_template(
    template: &str,
    node_states: &HashMap<String, NodeRunState>,
) -> String {
    let mut result = String::with_capacity(template.len());
    let mut remaining = template;

    while let Some(open_index) = remaining.find("{{") {
        result.push_str(&remaining[..open_index]);
        let after_open = &remaining[open_index + 2..];
        let Some(close_index) = after_open.find("}}") else {
            result.push_str(&remaining[open_index..]);
            return result;
        };

        let expression = after_open[..close_index].trim();
        if let Some(node_id) = expression.strip_suffix(".output")
            && !node_id.is_empty()
            && !node_id.contains('{')
            && !node_id.contains('}')
        {
            if let Some(output) = node_states
                .get(node_id)
                .and_then(NodeRunState::latest_output)
            {
                result.push_str(output);
            }
        } else {
            result.push_str(&remaining[open_index..open_index + 2 + close_index + 2]);
        }

        remaining = &after_open[close_index + 2..];
    }

    result.push_str(remaining);
    result
}

pub(crate) fn evaluate_condition(
    operator: ConditionOperator,
    pattern: &str,
    input: &str,
) -> Result<bool> {
    match operator {
        ConditionOperator::Contains => Ok(input.contains(pattern)),
        ConditionOperator::NotContains => Ok(!input.contains(pattern)),
        ConditionOperator::MatchesRegex => {
            let expression = Regex::new(pattern)
                .with_context(|| format!("invalid condition regex pattern: {pattern}"))?;
            Ok(expression.is_match(input))
        }
        ConditionOperator::Always => Ok(true),
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let truncated: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{truncated}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::WorkflowEdge;
    use uuid::Uuid;

    fn state_with_output(output: &str) -> NodeRunState {
        NodeRunState {
            status: NodeRunStatus::Completed,
            current_iteration: 1,
            iterations: vec![NodeIterationRecord {
                iteration: 1,
                effective_context: String::new(),
                output: output.to_string(),
                tool_calls: Vec::new(),
                elapsed_ms: 1,
                status: NodeRunStatus::Completed,
                error: None,
            }],
        }
    }

    #[test]
    fn interpolates_existing_and_missing_node_outputs() {
        let mut node_states = HashMap::new();
        node_states.insert("db_fetch".to_string(), state_with_output("rows=42"));
        node_states.insert("review".to_string(), state_with_output("PASS"));

        let rendered = interpolate_template(
            "Data: {{db_fetch.output}} | Feedback: {{missing.output}} | Review: {{ review.output }} | Literal: {{other}}",
            &node_states,
        );
        assert_eq!(
            rendered,
            "Data: rows=42 | Feedback:  | Review: PASS | Literal: {{other}}"
        );
    }

    #[test]
    fn evaluates_all_condition_operators() -> Result<()> {
        assert!(evaluate_condition(
            ConditionOperator::Contains,
            "NEEDS_FIX",
            "Result: NEEDS_FIX in module A"
        )?);
        assert!(!evaluate_condition(
            ConditionOperator::Contains,
            "NEEDS_FIX",
            "Result: PASS"
        )?);

        assert!(evaluate_condition(
            ConditionOperator::NotContains,
            "ERROR",
            "All checks passed"
        )?);
        assert!(!evaluate_condition(
            ConditionOperator::NotContains,
            "ERROR",
            "Fatal ERROR occurred"
        )?);

        assert!(evaluate_condition(
            ConditionOperator::MatchesRegex,
            r"(?i)issue\s+#\d+",
            "Found ISSUE #123 in logs"
        )?);
        assert!(!evaluate_condition(
            ConditionOperator::MatchesRegex,
            r"^PASS$",
            "NEEDS_FIX"
        )?);

        assert!(evaluate_condition(ConditionOperator::Always, "", "")?);

        let invalid_regex = evaluate_condition(ConditionOperator::MatchesRegex, "[unclosed", "abc");
        assert!(invalid_regex.is_err());
        Ok(())
    }

    #[test]
    fn discovers_workspace_context_and_skill_files() -> Result<()> {
        let temp_dir = tempfile::tempdir()?;
        fs::write(temp_dir.path().join("AGENTS.md"), "# Rules")?;
        fs::write(temp_dir.path().join("README.md"), "# Readme")?;
        let skill_dir = temp_dir.path().join(".agents/skills/ponytail");
        fs::create_dir_all(&skill_dir)?;
        fs::write(skill_dir.join("SKILL.md"), "# Skill")?;

        let discovered = discover_workspace_context_files(temp_dir.path());
        assert_eq!(
            discovered,
            vec![
                "AGENTS.md".to_string(),
                "README.md".to_string(),
                ".agents/skills/ponytail/SKILL.md".to_string(),
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn runs_context_file_and_condition_loop_workflow() -> Result<()> {
        let temp_dir = tempfile::tempdir()?;
        let agents_content = "Rule 1: Always verify.\nNEEDS_FIX";
        fs::write(temp_dir.path().join("AGENTS.md"), agents_content)?;

        let workflow = WorkflowGraph {
            id: Uuid::new_v4(),
            name: "Context Loop Test".to_string(),
            description: "Reads AGENTS.md and loops 3 times.".to_string(),
            cwd: Some(temp_dir.path().to_string_lossy().into_owned()),
            nodes: vec![
                WorkflowNode {
                    id: "agents_md".to_string(),
                    label: "AGENTS.md Rules".to_string(),
                    kind: NodeKind::ContextFile {
                        path: "AGENTS.md".to_string(),
                    },
                    x: 40.0,
                    y: 40.0,
                },
                WorkflowNode {
                    id: "loop_gate".to_string(),
                    label: "Needs Fix?".to_string(),
                    kind: NodeKind::ConditionLoop {
                        operator: ConditionOperator::Contains,
                        pattern: "NEEDS_FIX".to_string(),
                        max_iterations: 3,
                    },
                    x: 320.0,
                    y: 40.0,
                },
            ],
            edges: vec![
                WorkflowEdge {
                    id: "e_forward".to_string(),
                    from: "agents_md".to_string(),
                    to: "loop_gate".to_string(),
                    branch: EdgeBranch::Always,
                },
                WorkflowEdge {
                    id: "e_loop".to_string(),
                    from: "loop_gate".to_string(),
                    to: "agents_md".to_string(),
                    branch: EdgeBranch::OnTrue,
                },
            ],
        };

        let (sender, _receiver) = watch::channel(WorkflowRunSnapshot::initial(&workflow));
        let cancel = CancellationToken::new();

        let final_snapshot =
            run_workflow(workflow, temp_dir.path().to_path_buf(), cancel, sender).await?;

        assert!(!final_snapshot.is_running);
        assert_eq!(final_snapshot.topology, TopologyKind::CyclicLoop);
        assert_eq!(final_snapshot.active_node_id, None);
        assert_eq!(final_snapshot.error, None);

        // Initial pass (agents_md -> loop_gate) + 3 loop-back passes = 4 executions each = 8 steps.
        assert_eq!(final_snapshot.total_steps_executed, 8);
        assert_eq!(final_snapshot.edge_traversals.get("e_forward"), Some(&4));
        assert_eq!(final_snapshot.edge_traversals.get("e_loop"), Some(&3));

        let Some(agents_state) = final_snapshot.node_states.get("agents_md") else {
            anyhow::bail!("missing agents_md state");
        };
        assert_eq!(agents_state.status, NodeRunStatus::Completed);
        assert_eq!(agents_state.current_iteration, 4);
        assert_eq!(agents_state.iterations.len(), 4);
        assert_eq!(agents_state.latest_output(), Some(agents_content));

        let Some(loop_state) = final_snapshot.node_states.get("loop_gate") else {
            anyhow::bail!("missing loop_gate state");
        };
        assert_eq!(loop_state.status, NodeRunStatus::Completed);
        assert_eq!(loop_state.current_iteration, 4);
        assert_eq!(loop_state.iterations.len(), 4);
        for record in &loop_state.iterations {
            assert!(record.effective_context.contains("AGENTS.md Rules"));
            assert!(record.effective_context.contains(agents_content));
            assert_eq!(record.status, NodeRunStatus::Completed);
        }
        assert!(
            loop_state
                .iterations
                .first()
                .is_some_and(|record| record.output.contains("iter 1/3"))
        );
        assert!(
            loop_state
                .iterations
                .last()
                .is_some_and(|record| record.output.contains("Loop exited"))
        );

        Ok(())
    }
}
