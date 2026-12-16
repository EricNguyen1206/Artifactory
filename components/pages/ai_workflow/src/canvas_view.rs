use std::collections::HashMap;
use std::path::PathBuf;

use agent_harness::{CancellationToken, HarnessId, PermissionMode, ReasoningLevel};
use editor::Editor;
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, Hsla, IntoElement,
    ParentElement, PathBuilder, Pixels, Point, Render, SharedString, Styled, Task, Window, canvas,
    div, point, px,
};
use gpui_tokio::Tokio;
use tokio::sync::watch;
use ui::{
    Button, ButtonStyle, Color, Icon, IconButton, IconName, IconSize, LabelSize, Typography,
    prelude::*,
};
use uuid::Uuid;
use workflow_core::{Edge, EdgeKind, RunEvent};
use workspace::item::{Item, ItemEvent};

use crate::RunWorkflow;
use crate::graph::{
    ConditionOperator, EdgeBranch, NodeKind, TopologyAnalysis, TopologyKind, WorkflowEdge,
    WorkflowGraph, WorkflowIo, WorkflowNode, save_workflow,
};
use crate::runner::{
    NodeIterationRecord, NodeRunState, NodeRunStatus, WorkflowRunSnapshot, run_workflow,
};

const NODE_WIDTH: f32 = 228.0;
const NODE_HEIGHT: f32 = 104.0;
const INSPECTOR_WIDTH: f32 = 380.0;
const BOARD_PADDING: f32 = 48.0;
const NODE_NUDGE_STEP: f32 = 32.0;

#[derive(Clone)]
struct PaintedEdge {
    from_port: Point<Pixels>,
    to_port: Point<Pixels>,
    is_back_edge: bool,
    color: Hsla,
}

pub use crate::minimap::Viewport;
pub use crate::panel::builder::GraphEdit;

pub struct WorkflowView {
    pub(crate) builder: Option<crate::panel::builder::BuilderCanvas>,
    workflow: WorkflowGraph,
    workflows_dir: PathBuf,
    cwd: PathBuf,
    selected_node_id: Option<String>,
    connecting_from_node_id: Option<String>,
    snapshot: WorkflowRunSnapshot,
    cancel_token: Option<CancellationToken>,
    run_task: Option<Task<()>>,
    persistence: WorkflowIo,
    notice_message: Option<(SharedString, bool)>,
    label_editor: Entity<Editor>,
    primary_editor: Entity<Editor>,
    secondary_editor: Entity<Editor>,
    pub(crate) focus_handle: FocusHandle,
}

impl WorkflowView {
    pub fn new(
        workflow: WorkflowGraph,
        workflows_dir: PathBuf,
        cwd: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let snapshot = WorkflowRunSnapshot::initial(&workflow);
        let selected_node_id = workflow.nodes.first().map(|node| node.id.clone());

        let label_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Node label", window, cx);
            editor
        });
        let primary_editor = cx.new(|cx| {
            let mut editor = Editor::multi_line(window, cx);
            editor.set_placeholder_text("Prompt, file path, SQL query, or pattern", window, cx);
            editor
        });
        let secondary_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Skill name or DB connection name", window, cx);
            editor
        });

        let mut view = Self {
            builder: None,
            workflow,
            workflows_dir,
            cwd,
            selected_node_id,
            connecting_from_node_id: None,
            snapshot,
            cancel_token: None,
            run_task: None,
            persistence: WorkflowIo::default(),
            notice_message: None,
            label_editor,
            primary_editor,
            secondary_editor,
            focus_handle: cx.focus_handle(),
        };
        view.sync_editors_for_selected_node(window, cx);
        view
    }

    fn selected_node(&self) -> Option<&WorkflowNode> {
        let selected_id = self.selected_node_id.as_deref()?;
        self.workflow
            .nodes
            .iter()
            .find(|node| node.id == selected_id)
    }

    fn select_node(
        &mut self,
        node_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_node_id = node_id;
        self.sync_editors_for_selected_node(window, cx);
        cx.notify();
    }

    fn sync_editors_for_selected_node(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(node) = self.selected_node().cloned() else {
            self.label_editor.update(cx, |editor, cx| {
                editor.set_text(String::new(), window, cx);
            });
            self.primary_editor.update(cx, |editor, cx| {
                editor.set_text(String::new(), window, cx);
            });
            self.secondary_editor.update(cx, |editor, cx| {
                editor.set_text(String::new(), window, cx);
            });
            return;
        };

        let (primary_text, primary_placeholder, secondary_text, secondary_placeholder) =
            match &node.kind {
                NodeKind::ContextFile { path } => (
                    path.clone(),
                    "Relative or absolute path (e.g. AGENTS.md)",
                    String::new(),
                    "",
                ),
                NodeKind::Skill {
                    skill_name, prompt, ..
                } => (
                    prompt.clone(),
                    "Prompt for the skill step (supports {{node_id.output}})",
                    skill_name.clone(),
                    "Skill name (e.g. ponytail)",
                ),
                NodeKind::HarnessStep { prompt, .. } => (
                    prompt.clone(),
                    "Agent prompt (supports {{node_id.output}})",
                    String::new(),
                    "",
                ),
                NodeKind::DbQuery {
                    connection_name,
                    query,
                    ..
                } => (
                    query.clone(),
                    "SQL or DB query to execute",
                    connection_name.clone(),
                    "Saved db_client connection name",
                ),
                NodeKind::ConditionLoop { pattern, .. } => (
                    pattern.clone(),
                    "Condition pattern (e.g. NEEDS_FIX)",
                    String::new(),
                    "",
                ),
            };

        self.label_editor.update(cx, |editor, cx| {
            editor.set_text(node.label, window, cx);
        });
        self.primary_editor.update(cx, |editor, cx| {
            editor.set_placeholder_text(primary_placeholder, window, cx);
            editor.set_text(primary_text, window, cx);
        });
        self.secondary_editor.update(cx, |editor, cx| {
            editor.set_placeholder_text(secondary_placeholder, window, cx);
            editor.set_text(secondary_text, window, cx);
        });
    }

    fn apply_selected_node_edits(&mut self, cx: &mut Context<Self>) {
        let Some(selected_id) = self.selected_node_id.clone() else {
            return;
        };
        let label_text = self.label_editor.read(cx).text(cx).trim().to_string();
        let primary_text = self.primary_editor.read(cx).text(cx);
        let secondary_text = self.secondary_editor.read(cx).text(cx).trim().to_string();

        if let Some(node) = self
            .workflow
            .nodes
            .iter_mut()
            .find(|node| node.id == selected_id)
        {
            if !label_text.is_empty() {
                node.label = label_text;
            }
            match &mut node.kind {
                NodeKind::ContextFile { path } => {
                    *path = primary_text.trim().to_string();
                }
                NodeKind::Skill {
                    skill_name, prompt, ..
                } => {
                    *skill_name = secondary_text;
                    *prompt = primary_text;
                }
                NodeKind::HarnessStep { prompt, .. } => {
                    *prompt = primary_text;
                }
                NodeKind::DbQuery {
                    connection_name,
                    query,
                    ..
                } => {
                    *connection_name = secondary_text;
                    *query = primary_text;
                }
                NodeKind::ConditionLoop { pattern, .. } => {
                    *pattern = primary_text.trim().to_string();
                }
            }
            self.notice_message = Some((SharedString::new_static("Node changes applied."), false));
        }
        cx.notify();
    }

    fn add_node(
        &mut self,
        kind: NodeKind,
        default_label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next_index = self.workflow.nodes.len() + 1;
        let prefix = match &kind {
            NodeKind::ContextFile { .. } => "context",
            NodeKind::Skill { .. } => "skill",
            NodeKind::HarnessStep { .. } => "agent",
            NodeKind::DbQuery { .. } => "db_query",
            NodeKind::ConditionLoop { .. } => "loop_gate",
        };
        let mut node_id = format!("{prefix}_{next_index}");
        let mut suffix = next_index;
        while self
            .workflow
            .nodes
            .iter()
            .any(|existing| existing.id == node_id)
        {
            suffix += 1;
            node_id = format!("{prefix}_{suffix}");
        }

        let (x, y) = self.next_non_overlapping_position();
        self.workflow.nodes.push(WorkflowNode {
            id: node_id.clone(),
            label: default_label.to_string(),
            kind,
            x,
            y,
        });
        if self.cancel_token.is_none() {
            self.snapshot = WorkflowRunSnapshot::initial(&self.workflow);
        }
        self.notice_message = None;
        self.select_node(Some(node_id), window, cx);
    }

    fn next_non_overlapping_position(&self) -> (f32, f32) {
        let mut candidate_x = BOARD_PADDING;
        let mut candidate_y = BOARD_PADDING;
        for _ in 0..64 {
            let overlaps = self.workflow.nodes.iter().any(|node| {
                (node.x - candidate_x).abs() < NODE_WIDTH * 0.8
                    && (node.y - candidate_y).abs() < NODE_HEIGHT * 0.8
            });
            if !overlaps {
                return (candidate_x, candidate_y);
            }
            candidate_x += 280.0;
            if candidate_x > 880.0 {
                candidate_x = BOARD_PADDING;
                candidate_y += 150.0;
            }
        }
        (candidate_x, candidate_y)
    }

    fn delete_node(&mut self, node_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.workflow.nodes.retain(|node| node.id != node_id);
        self.workflow
            .edges
            .retain(|edge| edge.from != node_id && edge.to != node_id);
        if self.connecting_from_node_id.as_deref() == Some(node_id) {
            self.connecting_from_node_id = None;
        }
        if self.selected_node_id.as_deref() == Some(node_id) {
            self.selected_node_id = self.workflow.nodes.first().map(|node| node.id.clone());
            self.sync_editors_for_selected_node(window, cx);
        }
        if self.cancel_token.is_none() {
            self.snapshot = WorkflowRunSnapshot::initial(&self.workflow);
        }
        cx.notify();
    }

    fn nudge_node(&mut self, node_id: &str, delta_x: f32, delta_y: f32, cx: &mut Context<Self>) {
        if let Some(node) = self
            .workflow
            .nodes
            .iter_mut()
            .find(|node| node.id == node_id)
        {
            node.x = (node.x + delta_x).max(16.0);
            node.y = (node.y + delta_y).max(16.0);
            cx.notify();
        }
    }

    fn handle_connect_click(&mut self, node_id: String, cx: &mut Context<Self>) {
        match self.connecting_from_node_id.clone() {
            None => {
                self.connecting_from_node_id = Some(node_id);
                self.notice_message = Some((
                    SharedString::new_static("Select a target node to finish connecting the edge."),
                    false,
                ));
            }
            Some(source_id) if source_id == node_id => {
                self.connecting_from_node_id = None;
                self.notice_message = None;
            }
            Some(source_id) => {
                self.add_edge(source_id, node_id);
                self.connecting_from_node_id = None;
            }
        }
        cx.notify();
    }

    fn handle_node_card_click(
        &mut self,
        node_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(source_id) = self.connecting_from_node_id.take() {
            if source_id != node_id {
                self.add_edge(source_id, node_id.clone());
            }
        }
        self.select_node(Some(node_id), window, cx);
    }

    fn add_edge(&mut self, from_id: String, to_id: String) {
        let already_exists = self
            .workflow
            .edges
            .iter()
            .any(|edge| edge.from == from_id && edge.to == to_id);
        if already_exists {
            self.notice_message = Some((
                SharedString::new_static("An edge between these nodes already exists."),
                false,
            ));
            return;
        }

        let source_is_condition = self
            .workflow
            .nodes
            .iter()
            .find(|node| node.id == from_id)
            .is_some_and(|node| matches!(node.kind, NodeKind::ConditionLoop { .. }));

        let branch = if source_is_condition {
            EdgeBranch::OnTrue
        } else {
            EdgeBranch::Always
        };

        let mut index = self.workflow.edges.len() + 1;
        let mut edge_id = format!("e{index}");
        while self.workflow.edges.iter().any(|edge| edge.id == edge_id) {
            index += 1;
            edge_id = format!("e{index}");
        }

        self.workflow.edges.push(WorkflowEdge {
            id: edge_id,
            from: from_id,
            to: to_id,
            branch,
        });
        self.notice_message = Some((SharedString::new_static("Connected nodes."), false));
    }

    fn cycle_edge_branch(&mut self, edge_id: &str, cx: &mut Context<Self>) {
        if let Some(edge) = self
            .workflow
            .edges
            .iter_mut()
            .find(|edge| edge.id == edge_id)
        {
            edge.branch = match edge.branch {
                EdgeBranch::Always => EdgeBranch::OnTrue,
                EdgeBranch::OnTrue => EdgeBranch::OnFalse,
                EdgeBranch::OnFalse => EdgeBranch::Always,
            };
            cx.notify();
        }
    }

    fn delete_edge(&mut self, edge_id: &str, cx: &mut Context<Self>) {
        self.workflow.edges.retain(|edge| edge.id != edge_id);
        cx.notify();
    }

    fn set_selected_node_harness(&mut self, harness_id: HarnessId, cx: &mut Context<Self>) {
        let Some(selected_id) = self.selected_node_id.as_deref() else {
            return;
        };
        if let Some(node) = self
            .workflow
            .nodes
            .iter_mut()
            .find(|node| node.id == selected_id)
        {
            match &mut node.kind {
                NodeKind::Skill { harness, .. } | NodeKind::HarnessStep { harness, .. } => {
                    *harness = harness_id;
                    cx.notify();
                }
                _ => {}
            }
        }
    }

    fn set_selected_node_operator(
        &mut self,
        next_operator: ConditionOperator,
        cx: &mut Context<Self>,
    ) {
        let Some(selected_id) = self.selected_node_id.as_deref() else {
            return;
        };
        if let Some(node) = self
            .workflow
            .nodes
            .iter_mut()
            .find(|node| node.id == selected_id)
        {
            if let NodeKind::ConditionLoop { operator, .. } = &mut node.kind {
                *operator = next_operator;
                cx.notify();
            }
        }
    }

    fn adjust_selected_node_max_iterations(&mut self, delta: i32, cx: &mut Context<Self>) {
        let Some(selected_id) = self.selected_node_id.as_deref() else {
            return;
        };
        if let Some(node) = self
            .workflow
            .nodes
            .iter_mut()
            .find(|node| node.id == selected_id)
        {
            if let NodeKind::ConditionLoop { max_iterations, .. } = &mut node.kind {
                let updated = (*max_iterations as i32 + delta).clamp(1, 20) as u32;
                *max_iterations = updated;
                cx.notify();
            }
        }
    }

    fn save_current_workflow(&mut self, cx: &mut Context<Self>) {
        self.apply_selected_node_edits(cx);
        let directory = self.workflows_dir.clone();
        let snapshot = self.workflow.clone();
        self.persistence.submit(
            cx,
            move || save_workflow(&directory, &snapshot),
            |view, result, _| {
                view.notice_message = Some(match result {
                    Ok(path) => (
                        SharedString::from(format!("Saved workflow to {}", path.display())),
                        false,
                    ),
                    Err(error) => (
                        SharedString::from(format!("Failed to save workflow: {error:#}")),
                        true,
                    ),
                });
            },
        );
    }

    pub fn run_current_workflow(&mut self, cx: &mut Context<Self>) {
        if self.cancel_token.is_some() {
            return;
        }
        self.apply_selected_node_edits(cx);

        let initial_snapshot = WorkflowRunSnapshot::initial(&self.workflow);
        self.snapshot = initial_snapshot.clone();
        let cancel_token = CancellationToken::new();
        self.cancel_token = Some(cancel_token.clone());
        self.notice_message = Some((SharedString::new_static("Running workflow..."), false));

        let (updates_tx, mut updates_rx) = watch::channel(initial_snapshot);
        let workflow_to_run = self.workflow.clone();
        let cwd = self.cwd.clone();

        let tokio_task = Tokio::spawn_result(cx, async move {
            run_workflow(workflow_to_run, cwd, cancel_token, updates_tx).await
        });

        self.run_task = Some(cx.spawn(async move |this, cx| {
            while updates_rx.changed().await.is_ok() {
                let latest_snapshot = updates_rx.borrow_and_update().clone();
                if let Err(error) = this.update(cx, |view, cx| {
                    view.snapshot = latest_snapshot;
                    cx.notify();
                }) {
                    log::warn!("failed to apply live workflow snapshot: {error:#}");
                    break;
                }
            }

            let run_result = tokio_task.await;
            if let Err(error) = this.update(cx, |view, cx| {
                view.cancel_token = None;
                view.run_task = None;
                match run_result {
                    Ok(final_snapshot) => {
                        view.snapshot = final_snapshot;
                        view.notice_message =
                            Some((SharedString::new_static("Workflow run completed."), false));
                    }
                    Err(run_error) => {
                        view.notice_message = Some((
                            SharedString::from(format!("Workflow run failed: {run_error:#}")),
                            true,
                        ));
                    }
                }
                cx.notify();
            }) {
                log::warn!("failed to finalize workflow run: {error:#}");
            }
        }));
        cx.notify();
    }

    pub fn stop_current_workflow(&mut self, cx: &mut Context<Self>) {
        if let Some(token) = self.cancel_token.take() {
            token.cancel();
        }
        self.run_task = None;
        self.notice_message = Some((SharedString::new_static("Workflow run stopped."), true));
        cx.notify();
    }

    fn render_toolbar(&self, analysis: &TopologyAnalysis, cx: &mut Context<Self>) -> AnyElement {
        let border_color = cx.theme().colors().border;
        let toolbar_bg = cx.theme().colors().toolbar_background;
        let element_bg = cx.theme().colors().element_background;
        let is_running = self.cancel_token.is_some();

        let (topology_badge, topology_color) = match analysis.kind {
            TopologyKind::Dag => (analysis.kind.badge(), Color::Accent),
            TopologyKind::CyclicLoop => (analysis.kind.badge(), Color::Warning),
        };

        h_flex()
            .w_full()
            .px_3()
            .py_1p5()
            .gap_2()
            .justify_between()
            .bg(toolbar_bg)
            .border_b_1()
            .border_color(border_color)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .min_w_0()
                    .child(
                        Typography::new(self.workflow.name.clone())
                            .size(LabelSize::Small)
                            .single_line()
                            .truncate(),
                    )
                    .child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .bg(element_bg)
                            .border_1()
                            .border_color(if analysis.kind == TopologyKind::CyclicLoop {
                                cx.theme().status().warning_border
                            } else {
                                cx.theme().colors().border_focused
                            })
                            .child(
                                Typography::new(topology_badge)
                                    .size(LabelSize::XSmall)
                                    .color(topology_color),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        Button::new("wf-add-ctx", "+ AGENTS.md")
                            .style(ButtonStyle::Subtle)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_node(
                                    NodeKind::ContextFile {
                                        path: "AGENTS.md".to_string(),
                                    },
                                    "AGENTS.md Context",
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("wf-add-skill", "+ Skill")
                            .style(ButtonStyle::Subtle)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_node(
                                    NodeKind::Skill {
                                        skill_name: "ponytail".to_string(),
                                        skill_path: String::new(),
                                        harness: HarnessId::ClaudeCode,
                                        model: None,
                                        reasoning: Some(ReasoningLevel::Medium),
                                        prompt: "Apply the skill to the current task.".to_string(),
                                    },
                                    "Skill Step",
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("wf-add-agent", "+ Agent")
                            .style(ButtonStyle::Subtle)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_node(
                                    NodeKind::HarnessStep {
                                        harness: HarnessId::ClaudeCode,
                                        model: None,
                                        reasoning: Some(ReasoningLevel::Medium),
                                        permission: PermissionMode::Auto,
                                        prompt: "Complete the next step using upstream context."
                                            .to_string(),
                                    },
                                    "Agent Step",
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("wf-add-db", "+ DB")
                            .style(ButtonStyle::Subtle)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_node(
                                    NodeKind::DbQuery {
                                        connection_name: "Local Postgres".to_string(),
                                        query: "SELECT 1;".to_string(),
                                        max_rows: 100,
                                    },
                                    "DB Query",
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("wf-add-loop", "+ Loop")
                            .style(ButtonStyle::Subtle)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_node(
                                    NodeKind::ConditionLoop {
                                        operator: ConditionOperator::Contains,
                                        pattern: "NEEDS_FIX".to_string(),
                                        max_iterations: 3,
                                    },
                                    "Loop Gate",
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("wf-auto-layout", "Auto Layout")
                            .style(ButtonStyle::Subtle)
                            .start_icon(Icon::new(IconName::RotateCw).size(IconSize::XSmall))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.workflow.auto_layout();
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("wf-save", "Save")
                            .style(ButtonStyle::Subtle)
                            .start_icon(Icon::new(IconName::Check).size(IconSize::XSmall))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.save_current_workflow(cx);
                            })),
                    )
                    .when(is_running, |element| {
                        element.child(
                            Button::new("wf-stop", "Stop")
                                .style(ButtonStyle::Filled)
                                .color(Color::Error)
                                .start_icon(Icon::new(IconName::Stop).size(IconSize::XSmall))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.stop_current_workflow(cx);
                                })),
                        )
                    })
                    .when(!is_running, |element| {
                        element.child(
                            Button::new("wf-run", "Run")
                                .style(ButtonStyle::Filled)
                                .start_icon(Icon::new(IconName::PlayFilled).size(IconSize::XSmall))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run_current_workflow(cx);
                                })),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_board(&self, analysis: &TopologyAnalysis, cx: &mut Context<Self>) -> AnyElement {
        let normal_edge_color = cx.theme().colors().border_focused;
        let back_edge_color = cx.theme().status().warning;
        let surface_bg = cx.theme().colors().surface_background;
        let border_color = cx.theme().colors().border;
        let selected_bg = cx.theme().colors().element_selected;
        let element_bg = cx.theme().colors().element_background;

        let nodes_by_id: HashMap<&str, &WorkflowNode> = self
            .workflow
            .nodes
            .iter()
            .map(|node| (node.id.as_str(), node))
            .collect();

        let mut painted_edges = Vec::new();
        let mut edge_badges = Vec::new();

        for edge in &self.workflow.edges {
            let (Some(from_node), Some(to_node)) = (
                nodes_by_id.get(edge.from.as_str()),
                nodes_by_id.get(edge.to.as_str()),
            ) else {
                continue;
            };
            let is_back_edge = analysis.back_edge_ids.contains(&edge.id);
            let from_port = point(
                px(from_node.x + NODE_WIDTH),
                px(from_node.y + NODE_HEIGHT / 2.0),
            );
            let to_port = point(px(to_node.x), px(to_node.y + NODE_HEIGHT / 2.0));

            painted_edges.push(PaintedEdge {
                from_port,
                to_port,
                is_back_edge,
                color: if is_back_edge {
                    back_edge_color
                } else {
                    normal_edge_color
                },
            });

            let traversal_count = self
                .snapshot
                .edge_traversals
                .get(&edge.id)
                .copied()
                .unwrap_or(0);
            let badge_label = if is_back_edge && traversal_count > 0 {
                Some(format!("loop ×{traversal_count}"))
            } else if is_back_edge {
                Some(edge.branch.label().unwrap_or("loop").to_string())
            } else if traversal_count > 0 {
                match edge.branch.label() {
                    Some(branch_text) => Some(format!("{branch_text} ×{traversal_count}")),
                    None => Some(format!("×{traversal_count}")),
                }
            } else {
                edge.branch.label().map(str::to_string)
            };

            if let Some(label_text) = badge_label {
                let mid_x = (from_node.x + NODE_WIDTH + to_node.x) * 0.5 - 36.0;
                let mid_y = if is_back_edge {
                    from_node.y.max(to_node.y) + NODE_HEIGHT + 30.0
                } else {
                    (from_node.y + to_node.y) * 0.5 + NODE_HEIGHT * 0.5 - 12.0
                };
                edge_badges.push((
                    edge.id.clone(),
                    label_text,
                    mid_x.max(8.0),
                    mid_y.max(8.0),
                    is_back_edge,
                ));
            }
        }

        let edge_canvas = canvas(
            |_bounds, _window, _cx| (),
            move |bounds, _, window, _cx| {
                for edge in &painted_edges {
                    let start = point(
                        bounds.origin.x + edge.from_port.x,
                        bounds.origin.y + edge.from_port.y,
                    );
                    let end = point(
                        bounds.origin.x + edge.to_port.x,
                        bounds.origin.y + edge.to_port.y,
                    );

                    if edge.is_back_edge {
                        let under_y = start.y.max(end.y) + px(NODE_HEIGHT * 0.95);
                        let control_a = point(start.x + px(48.0), under_y);
                        let control_b = point(end.x - px(48.0), under_y);
                        let mut stroke_builder =
                            PathBuilder::stroke(px(2.0)).dash_array(&[px(6.0), px(4.0)]);
                        stroke_builder.move_to(start);
                        stroke_builder.cubic_bezier_to(end, control_a, control_b);
                        if let Ok(path) = stroke_builder.build() {
                            window.paint_path(path, edge.color);
                        }
                        paint_arrowhead(window, control_b, end, edge.color);
                    } else {
                        let horizontal_span = ((end.x - start.x).abs() * 0.5).max(px(48.0));
                        let control_a = point(start.x + horizontal_span, start.y);
                        let control_b = point(end.x - horizontal_span, end.y);
                        let mut stroke_builder = PathBuilder::stroke(px(2.0));
                        stroke_builder.move_to(start);
                        stroke_builder.cubic_bezier_to(end, control_a, control_b);
                        if let Ok(path) = stroke_builder.build() {
                            window.paint_path(path, edge.color);
                        }
                        paint_arrowhead(window, control_b, end, edge.color);
                    }
                }
            },
        )
        .size_full()
        .absolute()
        .inset_0();

        div()
            .id("ai-workflow-board")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .relative()
            .child(edge_canvas)
            .children(edge_badges.into_iter().map(
                |(edge_id, label_text, badge_x, badge_y, is_back_edge)| {
                    div()
                        .id(SharedString::from(format!("wf-edge-badge-{edge_id}")))
                        .absolute()
                        .left(px(badge_x))
                        .top(px(badge_y))
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(surface_bg)
                        .border_1()
                        .border_color(if is_back_edge {
                            cx.theme().status().warning_border
                        } else {
                            border_color
                        })
                        .child(Typography::new(label_text).size(LabelSize::XSmall).color(
                            if is_back_edge {
                                Color::Warning
                            } else {
                                Color::Muted
                            },
                        ))
                },
            ))
            .children(self.workflow.nodes.iter().map(|node| {
                let node_id = node.id.clone();
                let is_selected = self.selected_node_id.as_deref() == Some(node.id.as_str());
                let is_connecting_source =
                    self.connecting_from_node_id.as_deref() == Some(node.id.as_str());
                let node_state = self.snapshot.node_states.get(&node.id);
                let (status_label, status_color) = format_node_status(node_state);
                let preview = node_preview_text(&node.kind);

                let card_border = if is_connecting_source {
                    cx.theme().status().warning_border
                } else if is_selected {
                    cx.theme().colors().border_focused
                } else {
                    match node_state.map(|state| state.status) {
                        Some(NodeRunStatus::Running) => cx.theme().status().info_border,
                        Some(NodeRunStatus::Completed) => cx.theme().status().success_border,
                        Some(NodeRunStatus::Failed) => cx.theme().status().error_border,
                        _ => border_color,
                    }
                };

                let select_node_id = node_id.clone();
                let connect_node_id = node_id.clone();
                let nudge_node_id = node_id.clone();
                let delete_node_id = node_id.clone();

                v_flex()
                    .id(SharedString::from(format!("wf-node-card-{node_id}")))
                    .absolute()
                    .left(px(node.x))
                    .top(px(node.y))
                    .w(px(NODE_WIDTH))
                    .min_h(px(NODE_HEIGHT))
                    .p_2()
                    .gap_1p5()
                    .rounded_md()
                    .bg(if is_selected { selected_bg } else { surface_bg })
                    .border_1()
                    .border_color(card_border)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.handle_node_card_click(select_node_id.clone(), window, cx);
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .gap_1()
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .min_w_0()
                                    .child(
                                        div().px_1().py_0p5().rounded_sm().bg(element_bg).child(
                                            Typography::new(node.kind.short_badge())
                                                .size(LabelSize::XSmall)
                                                .color(kind_badge_color(&node.kind)),
                                        ),
                                    )
                                    .child(
                                        Typography::new(node.label.clone())
                                            .size(LabelSize::Small)
                                            .single_line()
                                            .truncate(),
                                    ),
                            )
                            .child(
                                Typography::new(status_label)
                                    .size(LabelSize::XSmall)
                                    .color(status_color),
                            ),
                    )
                    .child(
                        Typography::new(preview)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                            .single_line()
                            .truncate(),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .pt_1()
                            .border_t_1()
                            .border_color(cx.theme().colors().border_variant)
                            .child(
                                Button::new(
                                    SharedString::from(format!("wf-connect-{node_id}")),
                                    if is_connecting_source {
                                        "Cancel Link"
                                    } else {
                                        "Connect"
                                    },
                                )
                                .style(if is_connecting_source {
                                    ButtonStyle::Filled
                                } else {
                                    ButtonStyle::Subtle
                                })
                                .start_icon(Icon::new(IconName::Link).size(IconSize::XSmall))
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.handle_connect_click(connect_node_id.clone(), cx);
                                    },
                                )),
                            )
                            .child(
                                h_flex()
                                    .gap_0p5()
                                    .items_center()
                                    .child(
                                        Button::new(
                                            SharedString::from(format!("wf-nudge-{node_id}")),
                                            "Nudge",
                                        )
                                        .style(ButtonStyle::Subtle)
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.nudge_node(
                                                    &nudge_node_id,
                                                    NODE_NUDGE_STEP,
                                                    NODE_NUDGE_STEP,
                                                    cx,
                                                );
                                            }),
                                        ),
                                    )
                                    .child(
                                        IconButton::new(
                                            SharedString::from(format!("wf-delete-{node_id}")),
                                            IconName::Trash,
                                        )
                                        .icon_size(IconSize::XSmall)
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.delete_node(&delete_node_id, window, cx);
                                            }),
                                        ),
                                    ),
                            ),
                    )
            }))
            .into_any_element()
    }

    fn render_inspector(&self, analysis: &TopologyAnalysis, cx: &mut Context<Self>) -> AnyElement {
        let border_color = cx.theme().colors().border;
        let panel_bg = cx.theme().colors().panel_background;

        let content = if let Some(selected_node) = self.selected_node().cloned() {
            self.render_selected_node_inspector(&selected_node, cx)
        } else {
            self.render_workflow_summary(analysis, cx)
        };

        v_flex()
            .id("ai-workflow-inspector")
            .w(px(INSPECTOR_WIDTH))
            .flex_shrink_0()
            .h_full()
            .bg(panel_bg)
            .border_l_1()
            .border_color(border_color)
            .overflow_y_scroll()
            .p_3()
            .gap_3()
            .child(content)
            .into_any_element()
    }

    fn render_selected_node_inspector(
        &self,
        node: &WorkflowNode,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let border_color = cx.theme().colors().border;
        let editor_bg = cx.theme().colors().editor_background;
        let surface_bg = cx.theme().colors().surface_background;

        let primary_label = match &node.kind {
            NodeKind::ContextFile { .. } => "File Path (AGENTS.md / Rules / Spec)",
            NodeKind::Skill { .. } => "Skill Prompt",
            NodeKind::HarnessStep { .. } => "Agent Prompt",
            NodeKind::DbQuery { .. } => "Database Query",
            NodeKind::ConditionLoop { .. } => "Condition Pattern",
        };
        let secondary_label = match &node.kind {
            NodeKind::Skill { .. } => Some("Skill Name"),
            NodeKind::DbQuery { .. } => Some("DB Connection Name"),
            _ => None,
        };

        let outgoing_edges: Vec<WorkflowEdge> = self
            .workflow
            .edges
            .iter()
            .filter(|edge| edge.from == node.id)
            .cloned()
            .collect();

        let iterations: Vec<NodeIterationRecord> = self
            .snapshot
            .node_states
            .get(&node.id)
            .map(|state| state.iterations.clone())
            .unwrap_or_default();

        v_flex()
            .w_full()
            .gap_3()
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(Typography::new("Node Inspector").size(LabelSize::Small))
                            .child(
                                Typography::new(format!(
                                    "{} • id: {}",
                                    node.kind.display_type(),
                                    node.id
                                ))
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                            ),
                    )
                    .child(
                        Button::new("wf-apply-node", "Apply")
                            .style(ButtonStyle::Filled)
                            .start_icon(Icon::new(IconName::Check).size(IconSize::XSmall))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.apply_selected_node_edits(cx);
                            })),
                    ),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap_2()
                    .p_2()
                    .rounded_md()
                    .bg(surface_bg)
                    .border_1()
                    .border_color(border_color)
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                Typography::new("Label")
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .p_1()
                                    .rounded_sm()
                                    .bg(editor_bg)
                                    .border_1()
                                    .border_color(border_color)
                                    .child(self.label_editor.clone()),
                            ),
                    )
                    .when_some(secondary_label, |element, field_label| {
                        element.child(
                            v_flex()
                                .gap_1()
                                .child(
                                    Typography::new(field_label)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .p_1()
                                        .rounded_sm()
                                        .bg(editor_bg)
                                        .border_1()
                                        .border_color(border_color)
                                        .child(self.secondary_editor.clone()),
                                ),
                        )
                    })
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                Typography::new(primary_label)
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(96.0))
                                    .p_1()
                                    .rounded_sm()
                                    .bg(editor_bg)
                                    .border_1()
                                    .border_color(border_color)
                                    .child(self.primary_editor.clone()),
                            ),
                    )
                    .when_some(node_harness(&node.kind), |element, current_harness| {
                        element.child(
                            v_flex()
                                .gap_1()
                                .child(
                                    Typography::new("Harness")
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                )
                                .child(h_flex().gap_1().flex_wrap().children(
                                    [
                                        HarnessId::ClaudeCode,
                                        HarnessId::Codex,
                                        HarnessId::Opencode,
                                        HarnessId::Antigravity,
                                    ]
                                    .into_iter()
                                    .map(|harness_option| {
                                        let is_active = harness_option == current_harness;
                                        Button::new(
                                            SharedString::from(format!(
                                                "wf-harness-{}",
                                                harness_display_name(harness_option)
                                            )),
                                            harness_display_name(harness_option),
                                        )
                                        .style(if is_active {
                                            ButtonStyle::Filled
                                        } else {
                                            ButtonStyle::Subtle
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.set_selected_node_harness(harness_option, cx);
                                        }))
                                    }),
                                )),
                        )
                    })
                    .when_some(
                        node_condition_settings(&node.kind),
                        |element, (current_operator, max_iterations)| {
                            element
                                .child(
                                    v_flex()
                                        .gap_1()
                                        .child(
                                            Typography::new("Condition Operator")
                                                .size(LabelSize::XSmall)
                                                .color(Color::Muted),
                                        )
                                        .child(h_flex().gap_1().flex_wrap().children(
                                            [
                                                ConditionOperator::Contains,
                                                ConditionOperator::NotContains,
                                                ConditionOperator::MatchesRegex,
                                                ConditionOperator::Always,
                                            ]
                                            .into_iter()
                                            .map(|operator_option| {
                                                let is_active =
                                                    operator_option == current_operator;
                                                Button::new(
                                                    SharedString::from(format!(
                                                        "wf-op-{}",
                                                        operator_option.display_name()
                                                    )),
                                                    operator_option.display_name(),
                                                )
                                                .style(if is_active {
                                                    ButtonStyle::Filled
                                                } else {
                                                    ButtonStyle::Subtle
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.set_selected_node_operator(
                                                        operator_option,
                                                        cx,
                                                    );
                                                }))
                                            }),
                                        )),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .justify_between()
                                        .items_center()
                                        .child(
                                            Typography::new(format!(
                                                "Max Iterations: {max_iterations}"
                                            ))
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_1()
                                                .child(
                                                    Button::new("wf-iter-dec", "-")
                                                        .style(ButtonStyle::Subtle)
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.adjust_selected_node_max_iterations(
                                                                -1, cx,
                                                            );
                                                        })),
                                                )
                                                .child(
                                                    Button::new("wf-iter-inc", "+")
                                                        .style(ButtonStyle::Subtle)
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.adjust_selected_node_max_iterations(
                                                                1, cx,
                                                            );
                                                        })),
                                                ),
                                        ),
                                )
                        },
                    ),
            )
            .when(!outgoing_edges.is_empty(), |element| {
                element.child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(
                            Typography::new("Outgoing Edges")
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                        .children(outgoing_edges.into_iter().map(|edge| {
                            let cycle_edge_id = edge.id.clone();
                            let delete_edge_id = edge.id.clone();
                            let branch_label = edge.branch.label().unwrap_or("always");
                            h_flex()
                                .w_full()
                                .justify_between()
                                .items_center()
                                .p_1p5()
                                .rounded_sm()
                                .bg(surface_bg)
                                .border_1()
                                .border_color(border_color)
                                .child(
                                    Typography::new(format!("-> {}", edge.to))
                                        .size(LabelSize::XSmall),
                                )
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .items_center()
                                        .child(
                                            Button::new(
                                                SharedString::from(format!(
                                                    "wf-edge-branch-{}",
                                                    edge.id
                                                )),
                                                branch_label,
                                            )
                                            .style(ButtonStyle::Subtle)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.cycle_edge_branch(&cycle_edge_id, cx);
                                            })),
                                        )
                                        .child(
                                            IconButton::new(
                                                SharedString::from(format!(
                                                    "wf-edge-del-{}",
                                                    edge.id
                                                )),
                                                IconName::Trash,
                                            )
                                            .icon_size(IconSize::XSmall)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.delete_edge(&delete_edge_id, cx);
                                            })),
                                        ),
                                )
                        })),
                )
            })
            .child(
                v_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        Typography::new("Live Context & Output Trace")
                            .size(LabelSize::Small),
                    )
                    .when(iterations.is_empty(), |element| {
                        element.child(
                            Typography::new("No runs recorded for this node yet. Press Run to execute.")
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                    })
                    .children(iterations.iter().enumerate().map(|(index, record)| {
                        self.render_iteration_record(index, record, cx)
                    })),
            )
            .into_any_element()
    }

    fn render_iteration_record(
        &self,
        index: usize,
        record: &NodeIterationRecord,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let border_color = cx.theme().colors().border;
        let surface_bg = cx.theme().colors().surface_background;
        let editor_bg = cx.theme().colors().editor_background;

        let (status_text, status_color) = status_label_and_color(record.status);
        let header = format!(
            "Iteration #{} — {} ms — {}",
            record.iteration, record.elapsed_ms, status_text
        );

        v_flex()
            .w_full()
            .p_2()
            .gap_2()
            .rounded_md()
            .bg(surface_bg)
            .border_1()
            .border_color(border_color)
            .child(
                Typography::new(header)
                    .size(LabelSize::XSmall)
                    .color(status_color),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(
                        Typography::new("Input Context (AGENTS.md + Upstream)")
                            .size(LabelSize::XSmall)
                            .color(Color::Accent),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("wf-iter-ctx-{index}")))
                            .w_full()
                            .max_h(px(140.0))
                            .overflow_y_scroll()
                            .p_1p5()
                            .rounded_sm()
                            .bg(editor_bg)
                            .border_1()
                            .border_color(border_color)
                            .child(
                                Typography::new(if record.effective_context.is_empty() {
                                    "(empty)".to_string()
                                } else {
                                    record.effective_context.clone()
                                })
                                .size(LabelSize::XSmall),
                            ),
                    ),
            )
            .when(!record.tool_calls.is_empty(), |element| {
                element.child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(
                            Typography::new("Tool Calls")
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                        .children(record.tool_calls.iter().map(|tool_call| {
                            Typography::new(format!("• {tool_call}"))
                                .size(LabelSize::XSmall)
                                .color(Color::Muted)
                        })),
                )
            })
            .child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(
                        Typography::new("Output")
                            .size(LabelSize::XSmall)
                            .color(Color::Success),
                    )
                    .when_some(record.error.clone(), |element, error_text| {
                        element.child(
                            div()
                                .w_full()
                                .p_1p5()
                                .rounded_sm()
                                .bg(cx.theme().status().error_background)
                                .border_1()
                                .border_color(cx.theme().status().error_border)
                                .child(
                                    Typography::new(error_text)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Error),
                                ),
                        )
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("wf-iter-out-{index}")))
                            .w_full()
                            .max_h(px(180.0))
                            .overflow_y_scroll()
                            .p_1p5()
                            .rounded_sm()
                            .bg(editor_bg)
                            .border_1()
                            .border_color(border_color)
                            .child(
                                Typography::new(if record.output.is_empty() {
                                    "(no output yet)".to_string()
                                } else {
                                    record.output.clone()
                                })
                                .size(LabelSize::XSmall),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_workflow_summary(
        &self,
        analysis: &TopologyAnalysis,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let border_color = cx.theme().colors().border;
        let surface_bg = cx.theme().colors().surface_background;

        v_flex()
            .w_full()
            .gap_2()
            .child(Typography::new("Workflow Summary").size(LabelSize::Small))
            .child(
                Typography::new(format!(
                    "Topology: {} • {} node(s), {} edge(s)",
                    analysis.kind.badge(),
                    self.workflow.nodes.len(),
                    self.workflow.edges.len()
                ))
                .size(LabelSize::XSmall)
                .color(if analysis.kind == TopologyKind::CyclicLoop {
                    Color::Warning
                } else {
                    Color::Accent
                }),
            )
            .children(self.workflow.nodes.iter().map(|node| {
                let node_id = node.id.clone();
                let state = self.snapshot.node_states.get(&node.id);
                let (status_text, status_color) = format_node_status(state);
                let latest_output = state
                    .and_then(|run_state| run_state.iterations.last())
                    .map(|record| {
                        record
                            .output
                            .lines()
                            .next()
                            .unwrap_or_default()
                            .trim()
                            .to_string()
                    })
                    .unwrap_or_default();

                v_flex()
                    .id(SharedString::from(format!("wf-summary-node-{node_id}")))
                    .w_full()
                    .p_2()
                    .gap_1()
                    .rounded_md()
                    .bg(surface_bg)
                    .border_1()
                    .border_color(border_color)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_node(Some(node_id.clone()), window, cx);
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .child(Typography::new(node.label.clone()).size(LabelSize::Small))
                            .child(
                                Typography::new(status_text)
                                    .size(LabelSize::XSmall)
                                    .color(status_color),
                            ),
                    )
                    .when(!latest_output.is_empty(), |element| {
                        element.child(
                            Typography::new(latest_output)
                                .size(LabelSize::XSmall)
                                .color(Color::Muted)
                                .single_line()
                                .truncate(),
                        )
                    })
            }))
            .into_any_element()
    }
}

impl EventEmitter<ItemEvent> for WorkflowView {}

impl Focusable for WorkflowView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for WorkflowView {
    type Event = ItemEvent;

    fn added_to_workspace(
        &mut self,
        workspace: &mut workspace::Workspace,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.persistence = WorkflowIo::new(workspace.weak_handle());
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        if self.builder.is_some() {
            return "Workflow Builder".into();
        }
        SharedString::from(self.workflow.name.clone())
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::ListTree).size(IconSize::Small))
    }

    fn show_toolbar(&self) -> bool {
        false
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        f(*event);
    }
}

impl Render for WorkflowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.builder.is_some() {
            return self.render_builder(window, cx);
        }
        let analysis = self.workflow.analyze_topology();
        let editor_bg = cx.theme().colors().editor_background;
        let toolbar_bg = cx.theme().colors().toolbar_background;
        let border_color = cx.theme().colors().border;

        v_flex()
            .key_context("AiWorkflowView")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &RunWorkflow, _, cx| {
                this.run_current_workflow(cx);
            }))
            .size_full()
            .bg(editor_bg)
            .child(self.render_toolbar(&analysis, cx))
            .when_some(
                self.notice_message.clone(),
                |element, (message, is_error)| {
                    element.child(
                        div()
                            .px_3()
                            .py_1()
                            .bg(toolbar_bg)
                            .border_b_1()
                            .border_color(border_color)
                            .child(Typography::new(message).size(LabelSize::XSmall).color(
                                if is_error {
                                    Color::Error
                                } else {
                                    Color::Success
                                },
                            )),
                    )
                },
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.render_board(&analysis, cx))
                    .child(self.render_inspector(&analysis, cx)),
            )
            .into_any_element()
    }
}

pub(crate) fn paint_arrowhead(
    window: &mut Window,
    from: Point<Pixels>,
    tip: Point<Pixels>,
    color: Hsla,
) {
    let delta_x = f32::from(tip.x - from.x);
    let delta_y = f32::from(tip.y - from.y);
    let length = (delta_x * delta_x + delta_y * delta_y).sqrt();
    if length < 1.0 {
        return;
    }
    let unit_x = delta_x / length;
    let unit_y = delta_y / length;
    let arrow_length = 8.0;
    let arrow_half_width = 4.5;

    let base_x = f32::from(tip.x) - unit_x * arrow_length;
    let base_y = f32::from(tip.y) - unit_y * arrow_length;
    let left_point = point(
        px(base_x - unit_y * arrow_half_width),
        px(base_y + unit_x * arrow_half_width),
    );
    let right_point = point(
        px(base_x + unit_y * arrow_half_width),
        px(base_y - unit_x * arrow_half_width),
    );

    let mut fill_builder = PathBuilder::fill();
    fill_builder.move_to(tip);
    fill_builder.line_to(left_point);
    fill_builder.line_to(right_point);
    fill_builder.close();
    if let Ok(path) = fill_builder.build() {
        window.paint_path(path, color);
    }
}

fn kind_badge_color(kind: &NodeKind) -> Color {
    match kind {
        NodeKind::ContextFile { .. } => Color::Accent,
        NodeKind::Skill { .. } => Color::Success,
        NodeKind::HarnessStep { .. } => Color::Info,
        NodeKind::DbQuery { .. } => Color::Muted,
        NodeKind::ConditionLoop { .. } => Color::Warning,
    }
}

fn harness_display_name(harness: HarnessId) -> &'static str {
    match harness {
        HarnessId::ClaudeCode => "ClaudeCode",
        HarnessId::Codex => "Codex",
        HarnessId::Opencode => "OpenCode",
        HarnessId::Antigravity => "Antigravity",
    }
}

fn node_harness(kind: &NodeKind) -> Option<HarnessId> {
    match kind {
        NodeKind::Skill { harness, .. } | NodeKind::HarnessStep { harness, .. } => Some(*harness),
        _ => None,
    }
}

fn node_condition_settings(kind: &NodeKind) -> Option<(ConditionOperator, u32)> {
    match kind {
        NodeKind::ConditionLoop {
            operator,
            max_iterations,
            ..
        } => Some((*operator, *max_iterations)),
        _ => None,
    }
}

fn node_preview_text(kind: &NodeKind) -> String {
    match kind {
        NodeKind::ContextFile { path } => path.clone(),
        NodeKind::Skill {
            skill_name,
            harness,
            ..
        } => format!("skill: {skill_name} ({})", harness_display_name(*harness)),
        NodeKind::HarnessStep {
            harness, prompt, ..
        } => {
            let first_line = prompt.lines().next().unwrap_or_default().trim();
            if first_line.is_empty() {
                harness_display_name(*harness).to_string()
            } else {
                format!("{}: {first_line}", harness_display_name(*harness))
            }
        }
        NodeKind::DbQuery {
            connection_name,
            query,
            ..
        } => {
            let first_line = query.lines().next().unwrap_or_default().trim();
            format!("{connection_name}: {first_line}")
        }
        NodeKind::ConditionLoop {
            operator,
            pattern,
            max_iterations,
        } => format!(
            "{} \"{pattern}\" (max {max_iterations})",
            operator.display_name()
        ),
    }
}

fn status_label_and_color(status: NodeRunStatus) -> (&'static str, Color) {
    match status {
        NodeRunStatus::Idle => ("Idle", Color::Muted),
        NodeRunStatus::Running => ("Running", Color::Info),
        NodeRunStatus::Completed => ("Completed", Color::Success),
        NodeRunStatus::Failed => ("Failed", Color::Error),
        NodeRunStatus::Skipped => ("Skipped", Color::Muted),
    }
}

fn format_node_status(state: Option<&NodeRunState>) -> (String, Color) {
    let Some(run_state) = state else {
        return ("Idle".to_string(), Color::Muted);
    };
    let (short_label, color) = match run_state.status {
        NodeRunStatus::Idle => ("Idle", Color::Muted),
        NodeRunStatus::Running => ("Running", Color::Info),
        NodeRunStatus::Completed => ("Done", Color::Success),
        NodeRunStatus::Failed => ("Failed", Color::Error),
        NodeRunStatus::Skipped => ("Skipped", Color::Muted),
    };
    let iteration_count = run_state.iterations.len();
    if iteration_count > 0 {
        (format!("{short_label} · iter {iteration_count}"), color)
    } else {
        (short_label.to_string(), color)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Waiting,
    Active,
    Completed,
    Failed,
    Canceled,
    Skipped,
}

#[derive(Default, Clone)]
pub(crate) struct Activity {
    attempts: HashMap<Uuid, String>,
    states: HashMap<String, Status>,
    conditions: HashMap<String, bool>,
    paused: bool,
}

impl Activity {
    pub(crate) fn start(&mut self, graph: &workflow_core::GraphV2) {
        *self = Self::default();
        self.states.extend(
            graph
                .nodes
                .iter()
                .map(|node| (node.id.clone(), Status::Waiting)),
        );
    }

    pub(crate) fn status(&self, node: &str) -> Option<Status> {
        self.states.get(node).copied().map(|status| {
            if self.paused && status == Status::Active {
                Status::Waiting
            } else {
                status
            }
        })
    }

    #[cfg(unix)]
    pub(crate) fn waiting(&mut self, id: Uuid, node: String) {
        self.states.insert(node.clone(), Status::Waiting);
        self.attempts.insert(id, node);
    }

    pub(crate) fn dispatch(&mut self, id: Uuid, node: String) {
        self.states.insert(node.clone(), Status::Active);
        self.attempts.insert(id, node);
    }

    pub(crate) fn finish(&mut self, status: Status) -> bool {
        let mut changed = false;
        self.attempts.clear();
        for state in self.states.values_mut() {
            if matches!(state, Status::Active | Status::Waiting) {
                changed |= *state != status;
                *state = status;
            }
        }
        changed
    }

    pub(crate) fn apply_event_batch(&mut self, events: &[RunEvent]) -> bool {
        let paused = self.paused;
        let mut changed = false;
        for event in events {
            match event {
                RunEvent::Pause => self.paused = true,
                RunEvent::Resume => self.paused = false,
                RunEvent::Cancel => changed |= self.finish(Status::Canceled),
                RunEvent::Succeeded {
                    attempt, condition, ..
                } => {
                    if let Some(node) = self.attempts.remove(attempt) {
                        changed = true;
                        if let Some(condition) = condition {
                            self.conditions.insert(node.clone(), *condition);
                        }
                        self.states.insert(node, Status::Completed);
                    }
                }
                RunEvent::Failed(id) | RunEvent::Retry(id) | RunEvent::Reject(id) => {
                    if let Some(node) = self.attempts.remove(id) {
                        changed = true;
                        self.states.insert(
                            node,
                            if matches!(event, RunEvent::Retry(_)) {
                                Status::Waiting
                            } else {
                                Status::Failed
                            },
                        );
                    }
                }
                _ => {}
            }
        }
        changed || paused != self.paused
    }

    pub(crate) fn active(&self, edge: &Edge) -> bool {
        let (source, target) = match &edge.kind {
            EdgeKind::Bidi { initiator, .. } if initiator == &edge.to.node => {
                (&edge.to.node, &edge.from.node)
            }
            _ => (&edge.from.node, &edge.to.node),
        };
        self.status(target) == Some(Status::Active)
            && self.status(source) == Some(Status::Completed)
            && match edge.branch {
                workflow_core::EdgeBranch::Always => true,
                workflow_core::EdgeBranch::OnTrue => self.conditions.get(source) == Some(&true),
                workflow_core::EdgeBranch::OnFalse => self.conditions.get(source) == Some(&false),
            }
    }

    pub(crate) fn packets(&self, edge: &Edge, reduced: bool) -> u8 {
        if reduced || !self.active(edge) {
            0
        } else if matches!(edge.kind, EdgeKind::Bidi { .. }) {
            2
        } else {
            1
        }
    }
}

impl WorkflowView {
    pub fn apply_events(&mut self, events: &[RunEvent], cx: &mut Context<Self>) {
        if let Some(canvas) = self.builder.as_mut()
            && canvas.activity.apply_event_batch(events)
        {
            cx.notify();
        }
    }
}
