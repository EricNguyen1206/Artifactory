pub mod canvas_view;
#[cfg(unix)]
pub mod client;
pub mod graph;
#[cfg(unix)]
pub mod local_services;
pub mod panel;
pub mod runner;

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
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace
            .register_action(|workspace, _: &ToggleFocus, window, cx| {
                workspace.toggle_panel_focus::<WorkflowPanel>(window, cx);
            })
            .register_action(|workspace, _: &NewWorkflow, window, cx| {
                workspace.focus_panel::<WorkflowPanel>(window, cx);
                if let Some(panel) = workspace.panel::<WorkflowPanel>(cx) {
                    panel.update(cx, |panel, cx| {
                        panel.create_from_template(
                            WorkflowGraph::template_agents_skill_loop(),
                            window,
                            cx,
                        );
                    });
                }
            });
    })
    .detach();
}
