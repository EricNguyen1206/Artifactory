pub mod connection;
pub mod driver;
pub mod drivers;
pub mod export;
pub mod history;
pub mod panel;
pub mod query_view;

use gpui::{App, actions};
use workspace::Workspace;

pub use crate::panel::DbPanel;
pub use crate::query_view::QueryView;

actions!(
    db_client,
    [
        /// Toggle focus on the database client panel.
        ToggleFocus,
        /// Open a new database query tab for the first active connection.
        NewQuery,
        /// Open the new database connection form in the database panel.
        NewConnection,
        /// Execute the current query in the active database query tab.
        RunQuery,
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace
            .register_action(|workspace, _: &ToggleFocus, window, cx| {
                workspace.toggle_panel_focus::<DbPanel>(window, cx);
            })
            .register_action(|workspace, _: &NewQuery, window, cx| {
                if let Some(panel) = workspace.panel::<DbPanel>(cx) {
                    panel.update(cx, |panel, cx| {
                        panel.open_query_for_first_active(window, cx);
                    });
                }
            })
            .register_action(|workspace, _: &NewConnection, window, cx| {
                workspace.focus_panel::<DbPanel>(window, cx);
                if let Some(panel) = workspace.panel::<DbPanel>(cx) {
                    panel.update(cx, |panel, cx| {
                        panel.open_new_connection_form(window, cx);
                    });
                }
            });
    })
    .detach();
}
