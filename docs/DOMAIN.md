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
| Item | One `{ json, binary? }` record. A node receives all its items in one attempt and returns items per output. See [items](../crates/workflow_core/src/items.rs). |
| Expression | A `{{ }}` string in a node parameter. Simple paths resolve natively. Anything else needs the Bun sandbox. See [expression](../crates/workflow_core/src/expression.rs). |
| Node version | The n8n `typeVersion` of a node. Each catalog type declares the major versions it accepts. See [validation](../crates/workflow_core/src/validation.rs). |
| Community package | A node package installed from a local directory into one profile and pinned by content digest. See [community](../crates/workflow_runtime/src/community.rs). |
| Credential type | A schema of fields and an injection rule (header, bearer, basic or query). Values live in host secret storage. See [credentials](../crates/workflow_runtime/src/credentials.rs). |
| Linked credential | A credential that points at an API key Claude Code, Codex or opencode already holds. Wu stores only a per-profile consent flag and reads the key from the other tool at request time. The key is bound to its provider's host (api.anthropic.com or api.openai.com): the profile allowlist never widens it, and a provider with no known host (opencode) cannot send it. Consent is per tool, not per provider. The Claude Code "API key" entry may come from Wu's own `ANTHROPIC_API_KEY` environment variable. Subscription logins are never exposed. See [linked](../crates/workflow_runtime/src/linked.rs) and [api_keys](../crates/agent_harness/src/api_keys.rs). |
| Endpoint allowlist | The exact scheme, host and port pairs a request may reach: the profile's allowlist file plus the allowed domains of the credential the request uses. Empty means refused. See [broker](../crates/workflow_runtime/src/broker.rs) and [allowlist](../crates/workflow_runtime/src/allowlist.rs). |
| Static data | Durable JSON of at most 1 MiB for one workflow in one profile. It rejects secret-like keys. See [static data](../crates/workflow_runtime/src/static_data.rs). |
| Unresolved node | An imported node whose type or version the catalog does not resolve. It keeps every parameter and position. |
| Blocked node | An unresolved node, or a Split in Batches node on a cycle (loops over batches are not supported yet), which never runs, and its downstream branches. The scheduler excludes them and the run finishes Blocked. See [validation](../crates/workflow_core/src/validation.rs) and [scheduler](../crates/workflow_core/src/scheduler.rs). |
| Error output | The `error` port of a node with `onError` set to error output. A failed attempt routes there instead of failing the run. |

## Invariants

- **Workflow identity.** Saving a workflow with the same UUID updates the same JSON file in its workflow directory. Renaming the workflow alone preserves identity. See [save_workflow](../components/pages/ai_workflow/src/graph.rs).
- **Assignment.** Legacy workflows stay available in the original editor. Preview an upgrade before creating a Builder copy. A local project binds to one profile. Opening another project must not carry drafts or template values across that boundary. See [template storage](../components/pages/ai_workflow/src/templates.rs).
- **Run identity.** Resolve an uncertain submission with its original coordinator before trying another. Editing a template cannot change an existing run. Cancellation prevents late results from authorizing further writes. See [run storage](../crates/workflow_runtime/src/store.rs).
- **Loop limit.** A gate continues only while its condition matches and its own true count is below `max_iterations`. A false condition or exhausted budget selects the false branch only. A zero limit never continues. See [ConditionLoop execution](../components/pages/ai_workflow/src/runner.rs).
- **Node outcomes.** A trigger with no input emits one item. `continueRegularOutput` puts the error item on `out`; `continueErrorOutput` uses the `error` port, which is the main slot after a known type’s regular outputs in an n8n file. A node with `disabled: true` passes its input through without running. See [nodes](../crates/workflow_core/src/nodes.rs) and [n8n](../crates/workflow_core/src/n8n.rs).
- **Unknown n8n data.** Import and export keep every key Wu does not model, and export fails rather than writing a Wu-only node or edge. See [n8n](../crates/workflow_core/src/n8n.rs).
- **Secrets.** Secrets never enter graphs, logs, exports, sandbox files or expression scope. Sandboxed nodes reach the network only through the broker. See [broker](../crates/workflow_runtime/src/broker.rs).
