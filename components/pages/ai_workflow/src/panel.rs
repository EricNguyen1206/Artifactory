use std::path::PathBuf;

use anyhow::Result;
use gpui::{
    Action, AnyElement, App, AsyncWindowContext, Context, Entity, EventEmitter, FocusHandle,
    Focusable, IntoElement, ParentElement, Pixels, Render, SharedString, Styled, WeakEntity,
    Window, div, px,
};
use ui::{
    Button, ButtonStyle, Color, Icon, IconButton, IconName, IconSize, LabelSize, ListItem,
    ListItemSpacing, Typography, prelude::*,
};
use uuid::Uuid;
use workspace::Workspace;
use workspace::dock::{DockPosition, Panel, PanelEvent};

use crate::ToggleFocus;
use crate::canvas_view::WorkflowView;
use crate::graph::{
    Document, TopologyKind, WorkflowGraph, WorkflowIo, default_workflows_dir, delete_workflow,
    load_workflows, save_workflow,
};
use crate::runner::discover_workspace_context_files;

const WORKFLOW_PANEL_KEY: &str = "AiWorkflowPanel";

pub struct WorkflowPanel {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    position: DockPosition,
    workflows_dir: PathBuf,
    workflows: Vec<Document>,
    persistence: WorkflowIo,
    discovered_context_files: Vec<String>,
    status_message: Option<(SharedString, bool)>,
}

impl WorkflowPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, _window, cx| {
            let cwd = resolve_workspace_cwd(workspace, cx);
            cx.new(|cx| Self::new(workspace.weak_handle(), cwd, cx))
        })
    }

    pub fn new(workspace: WeakEntity<Workspace>, cwd: PathBuf, cx: &mut Context<Self>) -> Self {
        let mut panel = Self {
            persistence: WorkflowIo::new(workspace.clone()),
            workspace,
            focus_handle: cx.focus_handle(),
            position: DockPosition::Left,
            workflows_dir: default_workflows_dir(),
            workflows: Vec::new(),
            discovered_context_files: Vec::new(),
            status_message: None,
        };
        panel.load_directory(Some(cwd), cx);
        panel
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.load_directory(self.current_cwd(cx), cx);
    }

    fn load_directory(&mut self, cwd: Option<PathBuf>, cx: &mut Context<Self>) {
        let directory = self.workflows_dir.clone();
        self.persistence.submit(
            cx,
            move || {
                let workflows = load_workflows(&directory)?;
                let files = cwd.as_deref().map(discover_workspace_context_files);
                Ok((workflows, files))
            },
            |panel, result, _| match result {
                Ok((workflows, files)) => {
                    panel.workflows = workflows;
                    if let Some(files) = files {
                        panel.discovered_context_files = files;
                    }
                    panel.status_message = None;
                }
                Err(error) => {
                    panel.status_message = Some((
                        SharedString::from(format!("Failed to load workflows: {error:#}")),
                        true,
                    ));
                }
            },
        );
    }

    pub fn create_from_template(
        &mut self,
        template: WorkflowGraph,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let directory = self.workflows_dir.clone();
        let window = window.window_handle();
        self.persistence.submit(
            cx,
            move || {
                save_workflow(&directory, &template)?;
                Ok(template)
            },
            move |panel, result, cx| match result {
                Ok(template) => {
                    panel.workflows.push(Document::Legacy(template.clone()));
                    panel
                        .workflows
                        .sort_by(|left, right| left.name().cmp(right.name()));
                    panel.status_message = window
                        .update(cx, |_, window, cx| {
                            panel.open_workflow(template, window, cx);
                        })
                        .err()
                        .map(|error| {
                            (
                                SharedString::from(format!(
                                    "Saved workflow but failed to open it: {error:#}"
                                )),
                                true,
                            )
                        });
                }
                Err(error) => {
                    panel.status_message = Some((
                        SharedString::from(format!("Failed to save workflow: {error:#}")),
                        true,
                    ));
                }
            },
        );
    }

    fn delete_saved_workflow(&mut self, workflow_id: Uuid, cx: &mut Context<Self>) {
        let directory = self.workflows_dir.clone();
        self.persistence.submit(
            cx,
            move || delete_workflow(&directory, workflow_id),
            move |panel, result, _| {
                if let Err(error) = result {
                    panel.status_message = Some((
                        SharedString::from(format!("Failed to delete workflow: {error:#}")),
                        true,
                    ));
                } else {
                    panel.status_message = None;
                    panel.workflows.retain(|document| {
                    !matches!(document, Document::Legacy(graph) if graph.id == workflow_id)
                });
                }
            },
        );
    }

    pub fn open_workflow(&mut self, workflow: WorkflowGraph, window: &mut Window, cx: &mut App) {
        let cwd = workflow
            .cwd
            .as_deref()
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| self.current_cwd(cx))
            .unwrap_or_else(|| PathBuf::from("."));
        let workflows_dir = self.workflows_dir.clone();

        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            if let Err(error) = workspace.update(cx, |workspace, cx| {
                let view = cx.new(|cx| WorkflowView::new(workflow, workflows_dir, cwd, window, cx));
                workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
            }) {
                log::warn!("failed to open WorkflowView in workspace: {error:#}");
            }
        });
    }

    fn current_cwd(&self, cx: &App) -> Option<PathBuf> {
        self.workspace
            .read_with(cx, |workspace, cx| resolve_workspace_cwd(workspace, cx))
            .ok()
    }
}

fn resolve_workspace_cwd(workspace: &Workspace, cx: &App) -> PathBuf {
    workspace
        .project()
        .read(cx)
        .visible_worktrees(cx)
        .next()
        .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
}

impl Focusable for WorkflowPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for WorkflowPanel {}

impl Panel for WorkflowPanel {
    fn persistent_name() -> &'static str {
        "AI Workflows"
    }

    fn panel_key() -> &'static str {
        WORKFLOW_PANEL_KEY
    }

    fn position(&self, _window: &Window, _cx: &App) -> DockPosition {
        self.position
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Left | DockPosition::Right)
    }

    fn set_position(
        &mut self,
        position: DockPosition,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.position = position;
        cx.notify();
    }

    fn default_size(&self, _window: &Window, _cx: &App) -> Pixels {
        px(280.0)
    }

    fn icon(&self, _window: &Window, _cx: &App) -> Option<IconName> {
        Some(IconName::ListTree)
    }

    fn icon_tooltip(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
        Some("AI Workflows (Harness & Context Graph)")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        12
    }
}

impl Render for WorkflowPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border_color = cx.theme().colors().border;
        let panel_bg = cx.theme().colors().panel_background;

        let workflow_items: Vec<AnyElement> = self
            .workflows
            .iter()
            .enumerate()
            .map(|(index, document)| {
                let workflow = match document {
                    Document::Legacy(workflow) => workflow,
                    Document::V2(_) | Document::Unsupported { .. } => {
                        let badge = match document {
                            Document::Unsupported { version, .. } => {
                                format!("Unsupported v{version}")
                            }
                            _ => "V2 · Read only".to_owned(),
                        };
                        return ListItem::new(SharedString::from(format!("wf-readonly-{index}")))
                            .spacing(ListItemSpacing::Dense)
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .child(
                                        Typography::new(badge)
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted),
                                    )
                                    .child(
                                        Typography::new(document.name().to_owned())
                                            .size(LabelSize::Small)
                                            .single_line()
                                            .truncate(),
                                    ),
                            )
                            .into_any_element();
                    }
                };
                let workflow_id = workflow.id;
                let workflow_for_open = workflow.clone();
                let topology = workflow.analyze_topology().kind;
                let badge = match topology {
                    TopologyKind::Dag => "DAG",
                    TopologyKind::CyclicLoop => "LOOP",
                };
                let badge_color = match topology {
                    TopologyKind::Dag => Color::Accent,
                    TopologyKind::CyclicLoop => Color::Warning,
                };

                ListItem::new(SharedString::from(format!("wf-item-{workflow_id}")))
                    .spacing(ListItemSpacing::Dense)
                    .start_slot(
                        Icon::new(IconName::ListTree)
                            .size(IconSize::Small)
                            .color(badge_color),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .overflow_hidden()
                            .child(
                                Typography::new(badge)
                                    .size(LabelSize::XSmall)
                                    .color(badge_color),
                            )
                            .child(
                                Typography::new(workflow.name.clone())
                                    .size(LabelSize::Small)
                                    .single_line()
                                    .truncate(),
                            ),
                    )
                    .end_slot(
                        IconButton::new(
                            SharedString::from(format!("wf-delete-{workflow_id}")),
                            IconName::Trash,
                        )
                        .icon_size(IconSize::XSmall)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.delete_saved_workflow(workflow_id, cx);
                        })),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_workflow(workflow_for_open.clone(), window, cx);
                    }))
                    .into_any_element()
            })
            .collect();

        v_flex()
            .key_context("AiWorkflowPanel")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(panel_bg)
            .child(
                h_flex()
                    .w_full()
                    .px_2()
                    .py_1p5()
                    .justify_between()
                    .items_center()
                    .border_b_1()
                    .border_color(border_color)
                    .child(Typography::new("AI Workflows").size(LabelSize::Small))
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                IconButton::new("wf-refresh", IconName::RotateCw)
                                    .icon_size(IconSize::XSmall)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh(cx);
                                    })),
                            )
                            .child(
                                IconButton::new("wf-new-loop", IconName::Plus)
                                    .icon_size(IconSize::Small)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.create_from_template(
                                            WorkflowGraph::template_agents_skill_loop(),
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .p_2()
                    .gap_1()
                    .border_b_1()
                    .border_color(border_color)
                    .child(
                        Button::new("wf-tpl-loop", "+ AGENTS/Skill Loop")
                            .style(ButtonStyle::Subtle)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.create_from_template(
                                    WorkflowGraph::template_agents_skill_loop(),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("wf-tpl-db", "+ DB -> AI")
                            .style(ButtonStyle::Subtle)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.create_from_template(
                                    WorkflowGraph::template_db_to_ai_graph(),
                                    window,
                                    cx,
                                );
                            })),
                    ),
            )
            .when_some(self.status_message.clone(), |element, (message, is_error)| {
                element.child(
                    div()
                        .px_2()
                        .py_1()
                        .border_b_1()
                        .border_color(border_color)
                        .child(
                            Typography::new(message)
                                .size(LabelSize::XSmall)
                                .color(if is_error { Color::Error } else { Color::Muted }),
                        ),
                )
            })
            .child(
                v_flex()
                    .id("wf-list-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(workflow_items.is_empty(), |element| {
                        element.p_3().child(
                            Typography::new("Create a workflow from a template above to visualize AGENTS.md, Skills, Harness steps, and Loops.")
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                    })
                    .children(workflow_items),
            )
            .when(!self.discovered_context_files.is_empty(), |element| {
                element.child(
                    v_flex()
                        .p_2()
                        .gap_1()
                        .border_t_1()
                        .border_color(border_color)
                        .child(
                            Typography::new("Detected Context / Skills")
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                        .children(
                            self.discovered_context_files
                                .iter()
                                .take(6)
                                .map(|path| {
                                    Typography::new(path.clone())
                                        .size(LabelSize::XSmall)
                                        .color(Color::Accent)
                                        .single_line()
                                        .truncate()
                                }),
                        ),
                )
            })
    }
}
