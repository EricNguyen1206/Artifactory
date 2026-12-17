# n8n-compatible workflow rewrite

Design for review · 2026-12-16 · Prototype: `docs/specs/2026-12-16-n8n-workflow.html` (approved)

Replaces [Workflow Builder for Wu](2026-12-13-workflow-builder-design.md) and its plan. The earlier design's installable-Builder, coordinator, worker-isolation and profile decisions still hold; the graph format, item model, node catalog and canvas are replaced here.

## Intent and why

Rewrite Wu's workflow feature as an n8n-style automation tool. Today's Builder already has a typed graph, a deterministic scheduler, a durable coordinator, worker isolation and a GPUI canvas, but the canvas misses its frame target (Task 18 measured p95 32 ms against 16.7 ms at 500 nodes/750 edges/20 active transfers), the node catalog is a ~40-entry static palette with one port kind, and there is no n8n compatibility. The user wants the interaction layout cloned from n8n with Wu's theme, the workflow data model, item/expression semantics and community node execution of n8n, and better performance. Level of clone chosen by the user: read/write n8n workflow JSON and run n8n community nodes through a shimmed `n8n-workflow` API in Wu's existing Bun sandbox.

## Goals, non-goals, anti-goals

Goals:
- An n8n-style UI with the same layout, panels and editing interactions as n8n, rendered with Wu theme, typography and density.
- Workflows store and round-trip n8n workflow JSON (`nodes`, `connections`, `settings`, plus unknown fields preserved) while Wu metadata lives in a Wu namespace.
- Nodes consume and produce n8n items (`[{ json, binary? }]`) and evaluate `{{ }}` expressions with the common n8n helpers.
- Common n8n core nodes run natively in Rust; selected n8n community nodes installed per profile run unmodified (subject to the shimmed API) inside the Docker-isolated Bun sandbox with brokered network and credentials.
- Canvas holds p95 ≤ 16.7 ms at 60 Hz for 500 nodes/750 edges/20 active transfers, with zero idle redraws; engine event flow stays off the render path.

Non-goals:
- Bundling, copying or vendoring n8n code (`n8n-workflow`, `n8n-nodes-base`) or full n8n parity. n8n's Sustainable Use License is incompatible with this GPL repository; the shim is written independently from public API documentation.
- n8n queue mode, scaling, multi-user editing, RBAC/SSO, cloud features.
- Guaranteeing every community node runs; coverage is the shimmed API subset plus tested fixtures.
- Automatic trigger activation: no resident cron, no inbound webhook listener, no active/inactive workflow state. Schedule and Webhook nodes take their input at launch.
- Executing nodes that need raw secrets inside the sandbox (client-side signing, computed auth); these are rejected with an actionable error unless a native adapter implements them.

Anti-goals (failure even if it works):
- Losing unknown fields or node parameters when importing/exporting or upgrading existing workflows.
- Network or credentials reachable directly from sandboxed node code.
- Re-running completed side effects during recovery, or relaxing existing profile isolation.

## Constraints

- Keep crate ownership: `workflow_core` (model, validation, scheduling), `workflow_runtime` (coordinator, store, workers, broker, sandbox), `components/pages/ai_workflow` (GPUI UI, in-process only). Keep the installable Builder extension contract (`extensions/workflow-builder`) and extension/command ownership unchanged.
- Preserve Wu invariants in `docs/DOMAIN.md`: workflow identity, profile assignment, run identity and loop limits. Personal and Company profiles stay partitioned; secrets remain in host secret storage, never in graphs, logs, exports, sandbox files or artifact metadata.
- Existing legacy UUID workflows, V2 graphs, the legacy editor fallback, approvals, reconciliations and coordinator ownership survive. Unknown newer schemas are never overwritten.
- Native UI work needs an approved interactive prototype first (`docs/DESIGN.md#review-before-implementation`); UI uses Wu's `ui` and `theme` tokens, not n8n colors/fonts.
- Bun runs only through the pinned image and verified isolation in `crates/workflow_runtime/src/bun.rs`; untrusted code never executes on an unisolated worker.
- Host builds on macOS; Linux remote workers. When Docker/Bun isolation is unavailable, viewing/editing still works and community/Code nodes are blocked with a reason.

## Decisions taken during review

- Triggers do not fire on their own. A workflow runs only when the user presses Run/Test or a caller submits a launch. Schedule and Webhook are native nodes that receive their input at launch; activation, resident cron, inbound HTTP surfaces and automatic executions are out of scope for this design.
- One attempt per node, carrying all of its items. The scheduler, joins, loop gates and async/bidi edges keep their current per-node meaning; a node branches per item internally.
- Native core nodes run in the coordinator process through pure item transforms in `workflow_core`, not over worker IPC.
- Export to plain n8n JSON succeeds only when the graph uses no Wu-only edge (async, bidi, typed data) and no Wu-only node type; otherwise it fails and lists what blocks it. Version 2 files stay readable and runnable in their own format and are never converted implicitly.
- `onError` (stop, continue, error output), `retryOnFail`, `alwaysOutputData` and workflow static data are in scope. Static data is durable, per workflow, partitioned by profile and holds no secrets.
- `typeVersion` support is a declared per-node range. An imported node outside the range stays unresolved with its parameters intact and blocks only its downstream branches.
- Credential definitions come from a schema declared by the node package or the host. The broker resolves only allowlisted kinds (header, bearer, basic, query) and the credential form is generated from that schema.
- The 16.7 ms gate is measured on a release build on the recorded reference desktop. The instrumented harness number stays recorded for comparison with the previous 32 ms result.
- Community node packages install manually from a local directory with a manifest and content digest. There is no npm registry client in this design.

## Approaches

| Approach | Benefit | Cost and decision |
| --- | --- | --- |
| Clone model, native engine (original 2026-12-13 design) | Simple Rust engine; typed ports | No n8n format, expression or community node compatibility; canvas perf still missed. Superseded. |
| Independently written n8n API shim + broker in existing Bun sandbox (chosen by user) | Keeps Rust engine and isolation; n8n JSON, items, expressions and common community nodes work; secrets never enter sandbox | Shim covers a documented subset; signs/raw-secret nodes need native adapters; more runtime components (broker, expression evaluator, package loader). |
| Embed real n8n engine as sidecar | Highest compatibility | Heavy second runtime and state owner, breaks performance and isolation goals, licensing risk from bundling n8n. Rejected. |

## Design

### UI

Clone n8n's layout and interactions with Wu styling: top bar (workflow name, save, run/test, editor/executions switch), left add-node palette with search, center canvas with n8n-style nodes/wires and zoom/fit/minimap controls, right node detail panel with Parameters/Input/Output tabs and Settings, execution list/log view with per-node input/output inspection, credentials/settings views, import/export. Keyboard use, focus, cancellation, failure and reduced-motion states follow Wu conventions. A GPUI interactive prototype is built first and must be approved before native edits. The canvas is rewritten for the frame budget; node cards and wires are cached/retained and rendered without per-frame text shaping; run events are coalesced and applied off the render loop. Keep Wu's workspace command ownership (`ai_workflow::ToggleFocus`, `NewWorkflow`, `RunWorkflow`) and the fallback legacy editor.

### Graph and file format

Canonical persisted format is n8n-compatible workflow JSON plus a Wu namespace (`wu`: profile, workspace, coordinator, typed ports/bindings, policy, node revision pins). Import from n8n JSON maps nodes/connections/settings; unsupported node types stay as unresolved nodes with parameters and position intact and block launch of affected branches. Export strips Wu metadata and credentials. Existing legacy and V2 files remain readable; V2 upgrades to the new format only after a validation preview and backup, atomically, preserving node settings and positions. The runtime model carries node parameters, multiple numbered outputs, items and credentials; the existing typed ports/bindings are kept for native Wu nodes and scheduling validation.

### Items and expressions

Items are arrays of `{ json, binary? }`; nodes return items per output index and Wu records paired-item versus all-items behavior. Expression strings `{{ ... }}` are parsed and compiled once per node revision. Simple path/parameter lookups have a fast Rust path; general JavaScript-like expressions (n8n helpers such as `$json`, `$node[...]`, `$items()`, `$parameter`, `$now`, `$today`, `$random`, `$execution`, `$workflow`) evaluate in the isolated Bun worker with a fixed time/memory quota, no network, no filesystem. Credentials and environment access are not expression-visible. Errors identify node, parameter and expression. The supported syntax and helpers are documented and tested.

### Core nodes, community nodes and credentials

Core node set ships native in Rust, prioritising: Manual and Schedule triggers, Webhook (payload supplied at launch; no inbound listener), No Op, Set, IF, Switch, Merge, Split in Batches, Code (Bun sandbox), HTTP Request (brokered), Sticky Note, Execute Workflow, plus Wu's existing agent/DB/media/ComfyUI/AWS nodes. Community node packages are installed per profile like extensions: package name, version, digest, required API capabilities; pinned per run; disable/remove keeps data and marks affected nodes unresolved. They execute in the existing Bun Docker sandbox via an independently written `n8n-workflow` shim (execute/trigger context, `getInputData`, `getNodeParameter`, `getCredentials`, `helpers.httpRequest`, `returnJsonArray`, item helpers). `getCredentials` yields scoped reference tokens only. Outbound HTTP from node helpers is forwarded over the worker↔coordinator channel to a host broker that resolves the credential, enforces the profile scope and endpoint allowlist, applies timeout/size limits, and prevents redirects to unapproved hosts. Direct network, ambient filesystem and environment access stay denied. Nodes using unavailable API fail validation with a named missing capability and are not run.

### Performance

Acceptance gate: p95 frame time ≤ 16.7 ms at 60 Hz for 500 nodes/750 edges/20 active transfers on the recorded reference desktop, both density extremes, reduced motion, zero idle redraws. Profile first, then keep the smallest change that holds the budget (retained/cached drawing, coalesced ordered event batches, offscreen culling, bounded undo snapshots). Engine gate (proposal): scheduling tick p95 ≤ 5 ms for a 1,000-node graph and applying a 1,000-event replay batch to the UI costs ≤ 2 ms. Benchmarks remain separate from CI hardware unless the reference runner is fixed; record raw runs in the plan.

### Preserved concerns and migration

Profiles, coordinator pinning, recovery/reconciliation, approvals, run isolation and existing domain integrations behave as before. The unfinished active plan `docs/plans/2026-12-13-workflow-builder.md` is superseded: its completed tasks remain done; its open packaging/verification items move to the new plan's Definition of Done; the ComfyUI smoke evidence remains an explicit gap until run again. No automatic copying between profiles or formats.

## Delivery boundaries and acceptance

1. Model and compatibility: import/export fixtures round-trip n8n JSON with unknown fields preserved; unsupported nodes stay unresolved and block only their branches; legacy/V2 upgrade preview, backup, atomic write and rollback pass.
2. Items and expressions: item arrays/multiple outputs; documented expression helpers; errors name node, parameter, expression; quota/cancel behavior tested.
3. Runtime: native core-node subset runs through existing scheduler/coordinator; Bun Code node and representative community-node fixtures (transform-only and HTTP+credential) run in Docker sandbox; direct network denied; broker injects credentials without exposing them; cancellation/timeout kills the container; recovery never repeats completed writes.
4. UI: approved prototype matches n8n layout in Wu theme; editor, NDV tabs, run/test, executions/log view, credentials/settings, import/export, keyboard/focus/cancellation/error states verified natively at both density extremes and enlarged text.
5. Performance: raw benchmark runs meet both gates with commands, hardware and counts recorded; regressions have a checked assertion or documented manual procedure.
6. Verification: `./script/verify targeted --base "$BASE"` passes for touched packages; native walkthrough recorded; remaining gaps listed.

## What's left to the builder

Crate-internal module layout, the shim's exact covered API list derived from the selected fixture packages, broker transport encoding, package installation mechanics inside the existing extension system, profile directory layout, evaluation cache implementation and profiling-driven canvas optimisations. Named fixture community-node packages must be chosen before Task 1 of the community runtime; recommendations in the plan, final list recorded there.

## Delivered and open

Status on branch `rewrite/n8n-workflow` against the acceptance criteria above. Counts and exit codes are in the review handoff, not here.

Implemented: n8n file import and export with unknown keys preserved (bounded: connection indexes up to 255, files up to 8 MiB); items, expressions and the native core nodes, with triggers that emit one seed item; the schema-aware catalog with `typeVersion` ranges, error outputs and blocked nodes; per-port routing with continue-on-fail (Continue emits the error item on `out`, an imported `continueErrorOutput` branch maps to the `error` port), retry, disabled-node pass-through and mixed success and error output; the credential store, broker, static data and local community package install; the Bun shim host with Code nodes, and an HTTP Request node that reads the n8n v3 and v4 parameters; the n8n-layout shell, node details view, executions view, import and export and legacy upgrade with backup; the canvas additions with a frame-budget test; linked credentials that reuse the API keys of Claude Code, Codex and opencode after a per-profile consent, and the endpoint allowlist; the shipped Workflow Builder package declares `api_version = 2`, so the n8n shell is the default and the legacy editor remains the fallback for `api_version = 1` packages.

Open:

- Linked credentials expose API keys only. OAuth subscription logins (Claude Code, Codex ChatGPT) are not exposed to HTTP nodes and list as "no API key". Claude Code keys held only in the macOS Keychain are not read. A linked key is bound to its provider host and never sent elsewhere, even to a host in the profile allowlist; opencode providers have no known host, so their keys cannot be sent by HTTP nodes yet. The Claude Code "API key" entry may come from Wu's own `ANTHROPIC_API_KEY` environment variable. The consent is per profile and tool (not per provider), kept in `<runtime root>/linked_consent/<profile>.json`, and there is no UI to revoke it.
- No UI edits the endpoint allowlist or a credential's allowed domains. A request is allowed when its endpoint (exact scheme, host and port) is in the profile allowlist file `<runtime root>/allowlist/<profile>.json` or in the allowed domains of the credential it uses; with neither it fails closed. Edit the file, or call `workflow_runtime::allowlist::save`.
- The credential form renders from the schema, but no entry or save editor exists. The prototype shows one.
- Node details inputs, outputs and per-node steps have no artifact-backed source. Run history is in memory only.
- Split in Batches loop state is not implemented. A Split in Batches node on a cycle is blocked with "loops over batches are not supported yet", and its branches are blocked with it.
- Two producers wired into one non-merge input keep the last writer instead of merging.
- The Webhook trigger has no payload field at launch, so it runs with an empty item.
- Workflow static data is never read or written by nodes.
- Cross-node expression references (`$node[...]`, `$('Name')`) see an empty scope.
- HTTP Request refuses `multipart-form-data` and binary bodies, and reads none of the v1 and v2 `*Ui` parameters. A disabled community or Code node still needs its package and Docker to be dispatched.
- Workflows imported before this branch stored no workspace and cannot be launched until imported again.
- The palette Add node action is a status-message stub: graph editing and Fit view are not wired in the shell.
- The canvas is not embedded in the Editor tab. The Editor tab shows a node-button list and an Open canvas action. Wiring and moving nodes on an n8n file use the legacy builder canvas, whose save refuses n8n files. The "rewritten canvas" is additions to the existing builder canvas.
- Upgrading a legacy file to n8n cannot be reversed from the UI: `restore_legacy` is unavailable and the backup is restored by hand.
- Prototype elements missing from the native UI: the editable workflow name, the Save button, the Credentials dialog, display options, an always-visible palette with add, zoom, Fit and the minimap inside the Editor tab, the Cancel state and the four-pane execution view.
- Retained card, wire and text caches are not built, so the spec sentence "no per-frame text shaping" is unmet. The frame budget held in the `release-fast` test window only. The real `--release` build and the 30 second replay on the reference desktop are unmeasured.
- Bun and Docker behavior on the pinned image is unverified: real sandbox tests, a multi-MB Code result, a community fixture with one brokered call, timeout, cancel mid-run and a package that tries `fetch`, `import()` or `process.env`.
- There is no workflow list in the n8n layout: the switcher was removed because the prototype has none, so the shell opens only the first visible workflow of the library until a proper list exists.
- `./script/verify targeted --base 2269240f` exits 1 (FAIL) in the final run. Every failure is environmental. Clippy is not installed, so no `./script/clippy` phase passed. `wu` tests cannot link (missing xcb, fontconfig and xkbcommon). The `extension_host` and `extensions_ui` tests fail on one wasm32-wasip2 case each. `ai_workflow` fails only `youtube` and `workflow_runtime` fails only its five FFmpeg tests, also at the fork base. Formatting, `git diff --check`, `scan_ui.py --check`, the harness unit tests and the scope report pass. The Rust test totals are in the review handoff.
- Carried from the superseded plan: the ComfyUI image and video smoke run and installed packaging on macOS, Windows and Linux. The native walkthrough was not run.

Manual verification still required in Wu on a desktop: import a real n8n workflow; an unresolved node and a blocked branch; edit parameters and reopen; run; an error output; the executions view; the credential form; a linked credential and its Allow Wu to read it button; import and export; upgrade a v1 workflow with its backup; cancel a running Code node; reduced motion; both density extremes; enlarged text.

## Prototype

[Interactive prototype](2026-12-16-n8n-workflow.html): approved by the user on 2026-12-16, no changes requested. Not yet exercised in a browser; native UI tasks compare against it.
