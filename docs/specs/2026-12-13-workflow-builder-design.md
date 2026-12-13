# Workflow Builder for Wu

Design for review · 2026-12-13 · [Interactive prototype](2026-12-13-workflow-builder.html)

## Intent and decisions

An individual author should be able to build, supervise and repair long-running YouTube production and company fullstack workflows inside Artifactory. Both domains are release criteria. Keep work and personal data separate. A large graph must remain navigable during execution. Runs can outlive the window and use local, remote GPU or AWS capacity.

The user chose an installable Builder over a host-owned engine, distributed execution, per-node adaptive control, Rust core, native GPUI, Bun extensions and optional external n8n. Each workflow may select a local or always-on coordinator. ComfyUI is the first media integration. Company development uses Floci in Docker to emulate AWS before deployment to real AWS. The user requested the mint Command icon for Wu. Concrete boundaries, defaults, budgets and sequencing below are proposals for review. UI approval remains pending.

## Approaches

| Approach | Benefit | Cost and decision |
| --- | --- | --- |
| Extend Wu with a native visual builder | Reuses agent, workspace and database integration. Keeps the runtime independent of the canvas. | Chosen. Requires a plugin contribution API, parallel scheduling and new connectors. |
| Run n8n externally as the primary engine | Quick access to integrations | Adds an external operational dependency and a second source of execution state. Keep as an optional connector. |
| Port n8n to Bun and Rust | Potential compatibility with existing nodes | Maintaining Node.js behavior, expression semantics and the editor contract across updates adds substantial work and distribution constraints. Rejected. |

A built-in-only page misses independent installation. Giving the plugin ownership of execution duplicates host services and couples run recovery to plugin availability. Use [RNDTBL](https://rndtbl.io/how-to) for actor and context behavior, [n8n](https://docs.n8n.io/workflows/components/connections/) for interaction conventions and [flowchart symbols](https://www.lucidchart.com/pages/flowchart-symbols-meaning-explained) for recognizable shapes. Implement independently. Exclude full n8n compatibility, bundled n8n code, public voting, multi-user editing and unrestricted self-modifying graphs. Silent deployment, shared secrets across workspaces and re-running successful side effects on recovery are failures.

## Installation and ownership

- Today crates/wu/src/main.rs initializes ai_workflow and crates/wu/src/wu.rs loads its panel. Keep the existing entry points and basic editor when Builder is absent. One action owner selects the installed view. Preserve open documents and avoid registering duplicate shortcuts. Follow [Wu ownership](../ARCHITECTURE.md).
- Extend the existing extension manager with a versioned workflow contribution. A locally installable package declares its ID, version, compatible host API, required capabilities, panel and command bindings, palette schemas, templates and optional Bun workers. The host ships a GPUI renderer for this contribution type. The installed package supplies the Builder configuration and behavior within that contract. New native primitives require a host update. No loading third-party native libraries. Reject incompatible packages before activation and retain the previous version on failed update.
- Enable, disable, update and remove from Extensions. A disabled package cannot start new work. Pin the graph and package versions for active runs until completion or explicit cancellation. Preserve graphs, templates and history after removal. Missing types render as unresolved nodes with configuration intact and block affected launches. Revoking a grant stops affected work and prompts for reconciliation.
- Extract UI-independent execution from components/pages/ai_workflow/src/runner.rs behind a versioned coordinator protocol. The plugin submits validated graph snapshots and subscribes to events. Use existing agent_harness adapters, model settings and permission modes, agent_chat session conventions, skill discovery, db_client connection references and workspace paths. No GPUI entity handles in workers. Host UI changes run on the foreground thread.

## Authoring and monitoring

- Workspace tab with collapsible Node Palette, My Nodes and domain templates. Drag or keyboard-add, move, select, connect and delete. Provide keyboard equivalents, focus indication, Escape to cancel and undo for destructive graph edits. Use the Wu theme, existing controls and density settings.
- Read left to right. Start is a pill, tasks rounded rectangles and decisions diamonds with labeled Yes/No ports. Use curved directional wires, separate side data ports, generous hit areas and an on-wire editor for Flow, Data, Async, Bidi, reverse and delete. Block incompatible direction, duplicate wires, invalid types and unbounded cycles with a reason. Keep the old connection on failed edits.
- Pan and zoom, fit, and a resizable, collapsible minimap showing the whole graph and visible rectangle. Click to center, drag the rectangle or use arrows. Animate only active connections in transfer direction, both directions during exchange. Show active, waiting, failed, canceled and completed states with text or icons as well as color. Mirror activity on the minimap. Respect reduced motion.
- Actor presets cover planning, architecture, coding, editing, review, critique, moderation, decisions, deployment and custom roles. Per actor configure harness, model, reasoning, prompt, tool access and inputs. Utilities include context bucket, document, URL, S3 references, routing, loop, decision, skill, database and human approval. Bind task, thread summary, upstream outputs and current iteration explicitly. Show provenance and missing bindings.
- Custom Node saves a named reusable template from scratch or an instance. Choose icon, color, trigger/action/decision, typed input/output schema, prompt or implementation reference, worker and execution policy. Reject duplicate names and invalid schemas. Version workspace templates. Copy settings into instances, offer explicit upgrades, keep pinned runs immutable. Allow export/import after removing credentials. A reusable agent template is the first implementation. Bun modules add executable behavior through the same contract.
- Settings manage workers, grants and providers. Threads shows run history, live logs, per-node chat, approvals and artifact previews including media, code diff and terminal output. Focused repair forks a revision from a checkpoint. Select an output, edit a prompt or accept an AI-suggested change, preview the downstream invalidation set and confirm. Reuse unaffected artifacts. AI suggestions never silently rewrite a run.

## Graph and execution contracts

Preserve [workflow identity and loop limits](../DOMAIN.md). Existing unversioned UUID JSON files in ai_workflows load as v1 with current branch selection and serial behavior. Preserve saved node settings and positions. Upgrade explicitly after a validation preview and backup, writing atomically to the same UUID path. Keep a restore path. Reject unknown newer schemas without overwriting. The existing loader and fallback editor must recognize v2 and prevent lossy writes.

V2 stores graph version, workspace reference, stable node and edge IDs, typed ports, node type and version, configuration, position, bindings, worker constraints and policy. Keep secrets and run state out of graph JSON. A launch validates all required inputs, grants, available providers and reachable exits, then records an immutable revision.

| Edge | Execution rule |
| --- | --- |
| Flow | Fan out concurrently up to capacity. A join waits for all taken predecessors in its iteration. Mark unselected paths skipped so joins never wait for them. |
| Data | Bind output by port and revision. Static context is immediately available. A required unresolved value blocks readiness. Reject a missing producer or circular dependency. |
| Async | Enqueue a tracked child and let the parent continue. Surface failures in Threads. Final run status includes child failures. Cancel propagates to children. |
| Bidi | A bounded request/reply exchange with an explicit initiator, timeout and turn cap. Return one result to the caller. Never treat it as two ordinary flow edges. |

Only explicit loop gates admit flow cycles. Track counters per gate and enclosing iteration. Support counted, conditional and step-through loops. Persist launch, node, iteration, attempt and output identifiers. Node states progress from pending to ready, optionally waiting, running and succeeded, failed, skipped or canceled. Pausing prevents new dispatch and lets noninterruptible work checkpoint. Cancel stops pending dispatch, signals running tasks, confirms termination or reports an unknown outcome. Manual nodes require a start action. Automatic nodes run when ready. Approval nodes wait for an explicit decision. A run override may increase supervision. Publication, deployment and other privileged writes always require a scoped approval tied to the exact revision, target and artifact. Rejection selects the negative branch or stops the run.

Persist events with monotonic sequence numbers, checkpoints, leases and artifact references in the selected coordinator's transactional store. Reconnect by replay after the last seen event. On restart recover ready tasks and reconcile in-flight leases. Retry transient idempotent failures with bounded backoff. For ambiguous writes request reconciliation before retry. Redact credentials in logs and surface worker failures with the affected node and recovery actions.

## Coordinator selection

Persist a coordinator reference per workflow. Pin one owner and a unique launch key before dispatch. The same Rust service runs locally or on a user-managed server. Changing the selection applies to future launches. Never auto-launch a second copy after a lost acknowledgment.

- Local is the proposed default. Closing Wu leaves the daemon running. Laptop sleep pauses dispatch. Resume by reconciling leased work before issuing new attempts.
- Always-on uses an authenticated server endpoint. Before launch confirm the profile, allowed workers, pinned source snapshot, artifact storage, provider reachability and scoped secret references there. Show the exact files that would leave the device. Require permission for transfer. Keep laptop-only dependencies visible and flag them before dispatch. Independent branches can continue offline. Steps needing the laptop or approval wait until available. Reconnect to the original run without moving ownership. Server unavailability blocks launch with a retry option.

Coordinator placement, worker placement and deployment target are independent. A server can run an entire development workflow against its own Floci instance without access to a real AWS account.

## Domain adapters

### YouTube and ComfyUI

Use a user-configured local or remote [ComfyUI server](https://docs.comfy.org/development/comfyui-server/comms_routes). Import an API-format workflow as a versioned asset within a Wu node. Map named inputs such as prompt, seed and source media to node IDs and fields. Map selected output IDs to typed artifacts. Validate required models and installed node types before submission. Missing capabilities block the affected node with actionable details. Do not install arbitrary custom nodes.

Submit to `POST /prompt`, retain the returned prompt ID and server identity, track progress via `/ws` and reconcile via `/history/{prompt_id}` after reconnect. Resolve outputs through the provider or scoped worker storage. Never cancel unrelated queue entries. When scoped cancellation cannot be confirmed, show the outstanding remote job and suppress its downstream work. Record the exact asset revision and seed for reruns. Support image and video output first. Voice and music accept supplied files or compatible configured workflows. No fixed paid provider is assumed. Review the FFmpeg preview before a dedicated YouTube upload adapter uses its scoped grant.

### Fullstack development and AWS

The dev template runs the frontend and backend against [Floci](https://github.com/floci-io/floci) in Docker. Attach to a configured instance or launch a pinned image in a disposable per-run Docker network. Prefer a project Compose service name inside containers. A host worker may use the configured loopback endpoint, normally `http://localhost:4566`. Inject only test credentials and explicit local endpoints. Isolate dev workers from real AWS endpoints, instance metadata, the user's AWS profiles and production credentials. Check readiness and required service operations before tests. If a service is unsupported or Floci is down, stop with a diagnostic. Clean up only resources created by the run.

Bind the successful dev test report to the commit and artifact digest. A separate AWS deployment node uses the project's configured deployment command or pipeline through a scoped adapter. Leave the infrastructure tool configurable. Require a fresh target preview including account, region, environment, change set and digest. Require explicit approval for this exact target before granting real credentials. Clear emulator overrides in the deployment environment, verify target identity and reject stale approvals. A changed artifact requires fresh tests. Emulator success alone cannot establish AWS parity.

## Workers and integrations

The daemon uses authenticated local IPC. Remote workers connect outbound with authenticated encrypted transport and advertise CPU, RAM, GPU, tools and locality. The scheduler respects per-worker and per-workspace concurrency and placement limits. Keep queued work visible when capacity is exhausted. Never move a job to an unapproved worker. Use managed-by-user hosts initially, including an existing AWS machine. Automatic cloud provisioning is deferred.

Pass large artifacts by content hash, metadata and scoped location. Stream only required files, verify checksums, reuse valid outputs and isolate caches by workspace. Keep credentials in host secret storage. Grant only specific filesystem roots, endpoints, tools and credential references. Execute Bun JS/TS in isolated worker processes with time, memory and output limits. Deny untrusted execution on platforms lacking isolation. Python, CLI, FFmpeg, HTTP and MCP use explicit adapters and the same policy. Bun is optional for native graphs. External n8n uses a configured authenticated webhook with a typed payload, timeout and response mapping. Do not require n8n to run local graphs.

## Proposed operating defaults for review

- Use an explicit personal or company profile above workspace scope. Bind a project root to a profile and pin both IDs to every run. Partition graphs, templates, artifact stores, approvals, credentials, worker registrations and history by profile. Keep unassigned legacy graphs accessible in the original editor. Require an explicit assignment before opening one in Builder. No automatic copying into either profile.
- A workspace grant permits editing a disposable worktree and running local checks there. Show a diff before applying changes to the main checkout. Route publishes, pushes, deployments and external mutations through approved host adapters. Isolate general-purpose workers from write credentials and unrestricted network access. Deny a task that requires unavailable enforcement.
- Start with a macOS authoring host and Linux remote workers, including AWS. Enable Bun execution only on verified isolated workers, including a local managed sandbox. Other targets retain viewing and editing until their isolation checks pass. Keep icon packaging cross-platform.

## Delivery boundaries and acceptance

1. Installable vertical slice. Install a local package, open a legacy graph, edit a v2 copy, save and reopen, run a native agent and a custom Bun node locally, disable and re-enable without loss. Exercise incompatible updates, missing nodes, canceled edits and credential redaction.
2. Durable orchestration. Demonstrate a fan-out/join, skipped branch, zero and bounded loops, async failure, Bidi timeout, manual start and approval. Disconnect the UI, restart the daemon, recover the run and repair one branch without repeating completed writes.
3. Both domain workflows. Run an approved brief through script, parallel ComfyUI visuals, voice and music, FFmpeg render, preview and a simulated YouTube upload gate. Exercise missing models, reconnect without duplicate submission and cancellation on a shared server. Run a feature through frontend, backend and Docker/Floci setup, integration tests, review, rejection and repair. Test a stopped emulator, unsupported service, changed digest and wrong account. Verify zero real AWS calls from dev and use a stub for approved deployment. No live publishing or production changes during verification.
4. Distributed and external execution. Verify local, remote GPU and AWS placement, a disconnected worker, quota exhaustion, denied access, checksum mismatch and an optional n8n call with success, timeout and authentication failure. Confirm local execution with n8n unavailable. Disconnect the laptop during a server run. Verify remote progress, blocked local dependencies, pending approvals and exact replay after reconnect. Repeat locally with suspend and resume. Confirm that changing coordinators never duplicates a run.
5. UX and performance. Exercise both templates and 60 nodes, then benchmark 500 nodes and 750 edges with 20 active transfers. Proposed target on a recorded reference desktop at 60 Hz is p95 frame time at most 16.7 ms during 30 seconds of panning and zooming. Measure input latency, memory and idle CPU separately. Cull offscreen content, batch events and avoid idle animation. Verify keyboard, density extremes, enlarged text, reduced motion and failure recovery. Browser simulation is separate from native evidence.
6. Wu icon. Apply the mint rounded square and dark Command glyph from the prototype to dev and release app assets, Windows ICO, macOS and Linux bundles, Welcome and onboarding. Retain the name Wu, unrelated file associations and document icons. Review small and large sizes on each target.

The prototype demonstrates canvas interaction, simulated state and local browser templates. It does not execute arbitrary graphs or validate infrastructure. Review later detailed screens before their native implementation. The builder may choose crate boundaries, IPC encoding, storage library, drawing algorithms and test harnesses within these contracts. Follow [repository verification](../README.md#definition-of-done).
