# Wu architecture

## Find the owner

| Behavior | Starting point |
| --- | --- |
| Application startup | [wu](../crates/wu/src/main.rs) |
| About, quick actions, URL entry and startup prompts | [wu_shell](../components/pages/wu_shell/src/wu_shell.rs) |
| Windows, panes and workspace actions | [workspace](../components/pages/workspace/src/workspace.rs) |
| Editing and selection | [editor](../components/pages/editor/src/editor.rs) |
| Agent conversation UI and model selection | [agent_chat](../components/pages/agent_chat/src/model_picker.rs) |
| Codex process and protocol integration | [agent_harness](../crates/agent_harness/src/codex.rs) |
| Builder package installation and validation | [Extensions](../components/pages/extensions_ui/src/extensions_ui.rs), [extension host](../crates/extension_host/src/extension_host.rs) and the [package](../extensions/workflow-builder/extension.toml) |
| Builder graph, validation and scheduling | [workflow_core](../crates/workflow_core/src/workflow_core.rs) |
| Coordinator, run history and workers | [workflow_runtime](../crates/workflow_runtime/src/workflow_runtime.rs) |
| Workflow UI and local database access | [ai_workflow](../components/pages/ai_workflow/src/ai_workflow.rs) and [db_client](../components/pages/db_client/src/db_client.rs) |

## Runtime boundaries

- [Startup](../crates/wu/src/main.rs) initializes theme settings, the editor, workspace and feature modules. Find the registration site before adding another window or workspace handler.
- [Workflow actions](../components/pages/ai_workflow/src/ai_workflow.rs) register on new workspaces. Follow a new workflow from the workspace action through the panel to a graph template. For legacy workflows the [graph](../components/pages/ai_workflow/src/graph.rs) owns topology and persistence. The [runner](../components/pages/ai_workflow/src/runner.rs) evaluates nodes and selects outgoing branches.
- The [Builder panel](../components/pages/ai_workflow/src/panel/builder.rs) renders the installed declarations and owns editor state. [Threads](../components/pages/ai_workflow/src/threads.rs) uses Agent Chat’s node conversation view. Keep GPUI entities and [local services](../components/pages/ai_workflow/src/local_services.rs) in Wu. Trace a run from the [client](../components/pages/ai_workflow/src/client.rs) to the [coordinator](../crates/workflow_runtime/src/coordinator.rs) and its [durable store](../crates/workflow_runtime/src/store.rs).
- [Agent sessions](../components/pages/agent_chat/src/session.rs) use the shared [harness API](../crates/agent_harness/src/agent_harness.rs). For a model or reasoning change, trace picker selection through turn settings and the provider request. Check events on the return path and reopen the chat to verify restored state.

## Reuse

Check [UI primitives](../components/ui.rs) and [theme](../components/theme) for presentation, [GPUI helpers](../crates/gpui_util) for framework integration and [utilities](../crates/util) for general helpers. Check callers with `cargo tree -i <package>` before changing a shared contract. Keep this map under 200 lines.
