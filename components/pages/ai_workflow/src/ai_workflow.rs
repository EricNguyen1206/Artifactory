pub mod canvas_view;
#[cfg(unix)]
pub mod client;
pub mod graph;
#[cfg(unix)]
pub mod local_services;
pub mod minimap;
pub mod panel;
pub mod runner;
pub mod templates;

use gpui::{App, actions};
use workspace::Workspace;

pub use crate::canvas_view::WorkflowView;
pub use crate::graph::WorkflowGraph;
pub use crate::panel::WorkflowPanel;

actions!(
    ai_workflow,
    [
        /// Toggle focus on the AI workflows panel.
        ToggleFocus,
        /// Create and open a new AGENTS.md + Skill review loop workflow.
        NewWorkflow,
        /// Run the active AI workflow graph.
        RunWorkflow,
        /// Open or close the add-node palette in the workflow shell.
        TogglePalette,
        /// Switch the workflow shell between the Editor and Executions tabs.
        ToggleExecutions,
    ]
);

struct WorkflowActions {
    _registration: gpui::Subscription,
}
impl gpui::Global for WorkflowActions {}

pub fn init(cx: &mut App) -> bool {
    if cx.has_global::<WorkflowActions>() {
        return false;
    }
    let subscription = cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace
            .register_action(|workspace, _: &ToggleFocus, window, cx| {
                workspace.toggle_panel_focus::<WorkflowPanel>(window, cx);
            })
            .register_action(|workspace, _: &TogglePalette, window, cx| {
                workspace.focus_panel::<WorkflowPanel>(window, cx);
                if let Some(panel) = workspace.panel::<WorkflowPanel>(cx) {
                    panel.update(cx, |panel, cx| {
                        panel
                            .shell()
                            .update(cx, |shell, cx| shell.toggle_palette(cx));
                    });
                }
            })
            .register_action(|workspace, _: &ToggleExecutions, window, cx| {
                workspace.focus_panel::<WorkflowPanel>(window, cx);
                if let Some(panel) = workspace.panel::<WorkflowPanel>(cx) {
                    panel.update(cx, |panel, cx| {
                        panel
                            .shell()
                            .update(cx, |shell, cx| shell.toggle_executions(cx));
                    });
                }
            })
            .register_action(|workspace, _: &NewWorkflow, window, cx| {
                workspace.focus_panel::<WorkflowPanel>(window, cx);
                if let Some(panel) = workspace.panel::<WorkflowPanel>(cx) {
                    panel.update(cx, |panel, cx| {
                        panel.new_workflow(window, cx);
                    });
                }
            });
    });
    panel::n8n::bind_keys(cx);
    cx.set_global(WorkflowActions {
        _registration: subscription,
    });
    true
}
