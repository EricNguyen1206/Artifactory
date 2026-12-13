# Wu terms and business invariants

| Term | Meaning |
| --- | --- |
| Workspace | The editor context that owns panes, panels and registered actions. |
| Harness | An adapter that accepts turn requests and returns agent events. |
| Turn | One interaction with a harness using the settings for that request. |
| Workflow | A saved graph of nodes and edges that the workflow runner executes. |
| Builder profile | A Personal or Company boundary for project assignments and workflow data. |
| Run | One execution pinned to a graph snapshot, profile, workspace and coordinator. |
| Loop gate | A condition node that limits how often execution can continue through its true branch. |

## Invariants

- **Workflow identity.** Saving a workflow with the same UUID updates the same JSON file in its workflow directory. Renaming the workflow alone preserves identity. See [save_workflow](../components/pages/ai_workflow/src/graph.rs).
- **Assignment.** Legacy workflows stay available in the original editor. Preview an upgrade before creating a Builder copy. A local project binds to one profile. Opening another project must not carry drafts or template values across that boundary. See [template storage](../components/pages/ai_workflow/src/templates.rs).
- **Run identity.** Resolve an uncertain submission with its original coordinator before trying another. Editing a template cannot change an existing run. Cancellation prevents late results from authorizing further writes. See [run storage](../crates/workflow_runtime/src/store.rs).
- **Loop limit.** A gate continues only while its condition matches and its own true count is below `max_iterations`. A false condition or exhausted budget selects the false branch only. A zero limit never continues. See [ConditionLoop execution](../components/pages/ai_workflow/src/runner.rs).
