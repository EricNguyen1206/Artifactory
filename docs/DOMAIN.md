# Wu terms and business invariants

| Term | Meaning |
| --- | --- |
| Workspace | The editor context that owns panes, panels and registered actions. |
| Harness | An adapter that accepts turn requests and returns agent events. |
| Turn | One interaction with a harness using the settings for that request. |
| Workflow | A saved graph of nodes and edges that the workflow runner executes. |
| Loop gate | A condition node that limits how often execution can continue through its true branch. |

## Invariants

- **Workflow identity.** Saving a workflow with the same UUID updates the same JSON file in its workflow directory. Renaming the workflow alone preserves identity. See [save_workflow](../components/pages/ai_workflow/src/graph.rs).
- **Loop limit.** A gate continues only while its condition matches and its own true count is below `max_iterations`. A false condition or exhausted budget selects the false branch only. A zero limit never continues. See [ConditionLoop execution](../components/pages/ai_workflow/src/runner.rs).
