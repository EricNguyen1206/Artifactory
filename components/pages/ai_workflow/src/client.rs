use anyhow::{Context, Result};
use uuid::Uuid;
pub use workflow_runtime::{Coordinator, CoordinatorError, Launch};

/// Call from Wu's Tokio executor. Keep the returned client scoped to the active profile.
pub async fn connect_local(profile: Uuid) -> Result<Coordinator> {
    let helper = std::env::current_exe()
        .context("Cannot locate Wu executable")?
        .with_file_name("wu-workflow");
    let state = paths::state_dir();
    tokio::fs::create_dir_all(state)
        .await
        .context("Cannot create workflow state directory")?;
    Coordinator::launch(&state.join("workflows"), profile, &helper).await
}

/// Retain this task until launch finishes. Use the returned client to replay the run.
pub fn launch_local(
    profile: Uuid,
    request: Launch,
    window: &gpui::Window,
    cx: &gpui::App,
) -> gpui::Task<Option<(Coordinator, Uuid)>> {
    if profile.is_nil() || request.revision.profile != profile {
        return present_launch(
            gpui::Task::ready(Err(CoordinatorError::Denied.into())),
            window,
            cx,
        );
    }
    let task = gpui_tokio::Tokio::spawn_result(cx, async move {
        let client = connect_local(profile).await?;
        let run = client.submit(request).await?;
        Ok((client, run))
    });
    present_launch(task, window, cx)
}

fn present_launch(
    task: gpui::Task<Result<(Coordinator, Uuid)>>,
    window: &gpui::Window,
    cx: &gpui::App,
) -> gpui::Task<Option<(Coordinator, Uuid)>> {
    use workspace::notifications::DetachAndPromptErr;
    task.prompt_err("Could not launch workflow", window, cx, |_, _, _| None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    async fn local_reconnect_profile_switch_blocks_launch_before_starting_helper(
        cx: &mut gpui::TestAppContext,
    ) {
        let request = Launch {
            key: Uuid::new_v4(),
            revision: workflow_core::WorkflowGraph::template_agents_skill_loop()
                .to_v2(Uuid::new_v4())
                .expect("graph"),
            owner: workflow_core::CoordinatorRef::Local,
            package_digest: "a".repeat(64),
        };
        let window = cx.add_empty_window();
        let task = window.update(|window, cx| launch_local(Uuid::new_v4(), request, window, cx));
        window.run_until_parked();
        let (_, detail) = window.pending_prompt().expect("visible profile mismatch");
        assert!(detail.contains("profile"));
        window.simulate_prompt_answer("OK");
        assert!(task.await.is_none());
    }

    #[gpui::test]
    async fn local_reconnect_helper_errors_are_visible(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(gpui_tokio::init);
        let root = tempfile::tempdir().expect("test directory");
        for helper in ["/nonexistent/wu-workflow", "/bin/echo"] {
            let path = root.path().join("workflows");
            let failure = cx
                .update(|cx| {
                    gpui_tokio::Tokio::spawn_result(cx, async move {
                        let client = Coordinator::launch(
                            &path,
                            Uuid::new_v4(),
                            std::path::Path::new(helper),
                        )
                        .await?;
                        Ok((client, Uuid::new_v4()))
                    })
                })
                .await;
            assert!(failure.is_err());
            let window = cx.add_empty_window();
            let task =
                window.update(|window, cx| present_launch(gpui::Task::ready(failure), window, cx));
            window.run_until_parked();
            let (title, detail) = window.pending_prompt().expect("visible workflow failure");
            assert!(title.contains("workflow"));
            assert!(detail.contains("wu-workflow"));
            window.simulate_prompt_answer("OK");
            assert!(task.await.is_none());
        }
    }
}
