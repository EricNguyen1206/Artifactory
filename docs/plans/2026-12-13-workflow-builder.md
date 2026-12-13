# Workflow Builder Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Install a visual workflow editor in Wu and run recoverable AI workflows for both YouTube production and fullstack development.

**Architecture:** One GPUI renderer consumes a declarative extension package. The same Rust coordinator runs locally or on a server and dispatches work to authorized workers. Bun loads only for nodes that require it.

**Tech Stack:** Rust 1.97.1, GPUI, Tokio, serde, SQLite via SQLx, rustls, Bun, ComfyUI, FFmpeg, Docker and Floci.

**Spec:** docs/specs/2026-12-13-workflow-builder-design.md

## Global Constraints

- User approved the [design](../specs/2026-12-13-workflow-builder-design.md) and [V9 prototype](../specs/2026-12-13-workflow-builder.html) on 2026-12-13 at 915e99d. Follow docs/DESIGN.md for new screens outside that review.
- Preserve legacy serial semantics, UUID paths and bounded loops. Keep the existing editor useful without Builder, Bun or n8n.
- Separate personal and company profiles. Keep raw secrets out of packages, graphs, events, logs, exports and artifact metadata. Never upload project files without authorization.
- Start on macOS with Linux remote workers. Require working isolation for untrusted tasks. No live publish, real AWS deployment or production mutation during verification.
- GPUI owns only UI state. Use foreground subscriptions and retained tasks, background I/O, GPUI test timers and visible errors. Never put a GPUI entity into the daemon.
- Keep this one resume point for the shared contracts. Tasks 1–10 deliver the installable local slice, 11–13 extend execution, 14–17 exercise integrations, 18–20 cover performance, branding and release evidence. The icon task can ship independently.

## Review Focus

1. A newer graph beside a legacy one must not disappear or lose fields on save (1).
2. A late worker response after cancellation must never re-enable a downstream write (4).
3. A lost submit response must never cause a duplicate run on another coordinator (5, 12).
4. A template edit must never mutate a running instance or leak a company value to Personal (8).
5. An unreachable emulator must never cause SDK fallback to real AWS (16).

## Ownership and execution conventions

Create crates/workflow_core for data, validation and scheduling and crates/workflow_runtime for the daemon and workers. Each has Cargo.toml with an explicit library path under src named after its package. Add membership, workspace dependencies and Cargo.lock in the task introducing each crate. Declare modules from the owning library root. Keep legacy UI in components/pages/ai_workflow. Reuse crates/agent_harness. The GPUI-dependent db_client stays in Wu behind a scoped local bridge.

In task paths below, C, R and U expand to crates/workflow_core/src, crates/workflow_runtime/src and components/pages/ai_workflow/src. A plus marks a new file. Tests live in the first file unless otherwise specified. New interfaces use anyhow::Result, UUID identities and immutable serialized DTOs. Use typed errors for decisions such as conflict, denied, retryable and uncertain. Test fixtures named below are assertion pseudocode and local test helpers to build in the indicated test module. Use temporary roots, fake clocks, fake transports and captured calls. Each named test is a filter. Confirm at least one matching test actually ran. For a new crate, register the smallest compiling test target before the red check.

At each commit stage only the task files and necessary module, dependency and lockfile edits by explicit path. Run git diff --cached --check and commit by path with the title shown. Preserve unrelated staged changes. Record observed counts and gaps beside each task before checking it off.

---

### Task 1. Protect legacy graphs and introduce V2

**Files:** `U/graph.rs`, `+C/workflow_core.rs`, `U/panel.rs`, `components/pages/ai_workflow/Cargo.toml`

**Interfaces:** Consume load_workflows and save_workflow. Add `read_document(bytes: &[u8]) -> Result<Document>` with Legacy, V2 and Unsupported variants. Add `upgrade(path: &Path, profile: Uuid) -> Result<GraphV2>`.

- [x] Add failing `workflow_versions` assertions → `save(rename(v1)).uuid == original.uuid; restored_bytes == original_bytes; save(future).is_err(); count(list_mixed()) == 3`.
- [x] Run `rtk cargo test --locked -p ai_workflow workflow_versions`. Confirm failure on the missing behavior.
- [x] Move reusable graph records out of GPUI with re-exports. Define CoordinatorRef as Local or Server with a profile-scoped server UUID. Give GraphV2 version 2, UUID, profile, workspace and coordinator references, revision, typed nodes, bindings, ports and edges. Keep legacy decoding separate. Preview upgrades, back up and atomically replace only on confirmation. Simulate write failure. Show V2 read-only in fallback and never overwrite unknown versions.
- [x] Repeat `rtk cargo test --locked -p ai_workflow workflow_versions`. Require PASS.
- [x] Commit `Protect legacy graphs and introduce V2`.

Evidence — 10 focused and 17 package tests passed on macOS. Two rounds reviewed. Native notification and Windows checks pending.

### Task 2. Validate typed workflow connections

**Files:** `+C/validation.rs`

**Interfaces:** Consume GraphV2. Add `validate(graph: &GraphV2, catalog: &Catalog) -> Result<ExecutionPlan>` and `try_connect(graph: &mut GraphV2, edge: Edge, catalog: &Catalog) -> Result<()>`.

- [x] Add failing `validate_connections` assertions → `valid(flow, data, asynchronous, bidi); reject(duplicate, incompatible, free_cycle, missing_input, ambiguous_initiator); original == after_failed_edit`.
- [x] Run `rtk cargo test --locked -p workflow_core validate_connections`. Confirm failure on the missing behavior.
- [x] Resolve versioned node schemas and required inputs. Distinguish static context from producer dependencies. Compile bounded Bidi as one exchange. Allow cycles only through explicit loop gates. Validate a candidate before replacing the graph. Report node, port and corrective action.
- [x] Repeat `rtk cargo test --locked -p workflow_core validate_connections`. Require PASS.
- [x] Commit `Validate typed workflow connections`.

Evidence — 5 core and 17 ai_workflow tests passed. Reviewed, mirrored exchange ambiguity tracked.

### Task 3. Schedule parallel work deterministically

**Files:** `+C/scheduler.rs`, `U/runner.rs`

**Interfaces:** Consume ExecutionPlan. Add `Scheduler::advance(&mut self, event: RunEvent, capacity: usize) -> Result<Vec<Command>>`. Commands include Dispatch, AwaitApproval, Cancel and Finish.

- [x] Add failing `schedule_branches` assertions → `dispatches_at_capacity(2) == 2; joins_after_taken_inputs == 1; true_counts([0, 3]) == [0, 3]; async_failure_fails_parent; bidi_stops_at_cap`.
- [x] Run `rtk cargo test --locked -p workflow_core schedule_branches`. Confirm failure on the missing behavior.
- [x] Define RunEvent and Command in C/scheduler.rs. Use ready counts per node and nested iteration. Skip untaken branches, block missing data, track async children and bound exchanges by turns and timeout. Cover manual start, pause, rejection, nested loop reset and true-limit exit. Retain run_workflow for v1.
- [x] Repeat `rtk cargo test --locked -p workflow_core schedule_branches`. Require PASS.
- [x] Commit `Schedule parallel work deterministically`.

Evidence — 14 scheduler, 19 core total and 17 legacy passed. Two fix reviews.

### Task 4. Persist attempts and reconcile recovery

**Files:** `+R/store.rs`, `+R/workflow_runtime.rs`

**Interfaces:** Consume RunEvent and Command. Add `Store::apply(&self, run: Uuid, expected_sequence: u64, event: RunEvent) -> Result<Vec<Command>>` and `Store::recover(&self) -> Result<Vec<Uuid>>`, both async.

- [x] Add failing `recover_attempts` assertions → `replay_after(2) == [3, 4]; accepted_late_completions == 0; replayed_writes == 0; recovered_ready_tasks == 1`.
- [x] Run `rtk cargo test --locked -p workflow_runtime recover_attempts`. Confirm failure on the missing behavior.
- [x] Enable SQLx SQLite in the runtime. Transactionally store snapshots, ordered events, iteration, lease, attempt and pending dispatch. Fence stale attempts. Reopen after simulated crashes before and after dispatch. Bound idempotent retries and mark ambiguous writes for reconciliation.
- [x] Repeat `rtk cargo test --locked -p workflow_runtime recover_attempts`. Require PASS.
- [x] Commit `Persist attempts and reconcile recovery`.

Evidence — 6 runtime and 19 core passed. Scope grants and secret filtering belong to the coordinator and worker.

### Task 5. Launch and reconnect to the local daemon

**Files:** `+R/coordinator.rs`, `script/bundle-mac`, `script/bundle-linux`, `+R/bin/wu-workflow.rs`, `+U/client.rs`, `components/pages/ai_workflow/Cargo.toml`

**Interfaces:** Consume Store and CoordinatorRef. Define Launch with key, revision, owner and package digest. Add async `Coordinator::submit(&self, request: Launch) -> Result<Uuid>` and `events(&self, run: Uuid, after: u64) -> Result<Vec<RunEvent>>`.

- [x] Add failing `local_reconnect` assertions → `launch_twice_with_same_key_returns_one_run; conflicting_digest_is_rejected; events_after_reconnect_are_ordered; unauthenticated_clients_denied`.
- [x] Run `rtk cargo test --locked -p workflow_runtime local_reconnect`. Confirm failure on the missing behavior.
- [x] Use versioned, length-limited messages on a user-only authenticated Unix socket. Package the signed helper alongside Wu and resolve it relative to the bundle. Start a single daemon outside window lifetime. Verify the packaged binary reports the expected protocol version and surface missing or incompatible helpers in Wu. Persist the launch key before submission. Reconnect with backoff and replay after the last applied event. Test closing the client, suspending dispatch and restarting the process.
- [x] Repeat `rtk cargo test --locked -p workflow_runtime local_reconnect`. Require PASS.
- [x] Commit `Launch and reconnect to the local daemon`.

Evidence — 56 tests passed including 12 IPC and helper tests. Ad hoc macOS helper verified. Full packaging and Linux pending.

### Task 6. Run authorized native steps

**Files:** `+R/worker.rs`, `+R/artifacts.rs`, `U/runner.rs`, `+U/local_services.rs`

**Interfaces:** Consume Command::Dispatch. Use agent_harness::CancellationToken. Define Job with immutable inputs, grant, attempt and deadlines, ArtifactRef with scoped locator, hash, size and media type and async `Worker::execute(&self, job: Job, cancel: CancellationToken) -> Result<Vec<ArtifactRef>>`.

- [x] Add failing `worker_scope` assertions → `sibling_profile_read_denied; secret_absent_from_events; checksum_mismatch_rejected; revoked_grant_cancels; context_and_skill_reach_fake_harness`.
- [x] Run `rtk cargo test --locked -p workflow_runtime worker_scope`. Confirm failure on the missing behavior.
- [x] Extract context, harness, model and skill behavior from execute_node using agent_harness. Stream files and redact events. Bind grants to profile, path, tool and endpoint. Use disposable worktrees and show diffs before applying. Bridge saved DB queries via db_client only with a connected authorized host. Report missing host as waiting. Test symlink escape, quota and disconnect.
- [x] Repeat `rtk cargo test --locked -p workflow_runtime worker_scope`. Require PASS.
- [x] Commit `Run authorized native steps`.

Evidence — 74 workflow and 60 Claude tests passed. OpenCode timeout reproduced on baseline. Trusted native execution limited to configured macOS Claude. Manual approval wiring in task 10.

### Task 7. Install and roll back Builder contributions

**Files:** `crates/extension_host/src/extension_store_test.rs`, `crates/extension/src/extension_manifest.rs`, `crates/extension_host/src/extension_host.rs`, `components/pages/extensions_ui/src/extensions_ui.rs`, `+extensions/workflow-builder/extension.toml`, `+extensions/workflow-builder/workflow.json`

**Interfaces:** Consume ExtensionManifest and ExtensionStore. Add WorkflowContribution with api_version, entry and capabilities and ExtensionStore::workflow_contribution(&self) -> Option<WorkflowContribution>.

- [x] Add failing `workflow_package` assertions → `failed_upgrade_keeps_old_digest; pinned_run_survives_disable; new_launch_denied; uninstall_preserves_graph; legacy_manifests_parse`.
- [x] Run `rtk cargo test --locked -p extension_host workflow_package`. Confirm failure on the missing behavior.
- [x] Use host API version 1. Validate package paths, schemas, command bindings and capabilities before atomic activation. Support local install, enable, disable, update and removal. Retain referenced digests until runs finish. Do not load native plugin code.
- [x] Repeat `rtk cargo test --locked -p extension_host workflow_package`. Require PASS.
- [x] Commit `Install and roll back Builder contributions`.

Evidence — 9 package cases and 54 host tests passed after delayed-update fix. Native install smoke pending.

### Task 8. Bind one editor and reusable templates

**Files:** `U/panel.rs`, `U/ai_workflow.rs`, `+U/templates.rs`, `crates/wu/src/main.rs`, `crates/wu/src/wu.rs`, `crates/wu/Cargo.toml`, `extensions/workflow-builder/workflow.json`

**Interfaces:** Consume workflow_contribution and Document. Add WorkflowPanel::set_builder_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) and `TemplateStore::instantiate(&self, id: Uuid, version: u32) -> Result<NodeV2>`.

- [x] Add failing `builder_activation` assertions → `workspace_action_count == 1; fallback_keeps_unsaved_document; duplicate_template_rejected; copied_prompt_unchanged; exported_secrets == 0; personal_templates_exclude_company`.
- [x] Run `rtk cargo test --locked -p ai_workflow builder_activation`. Confirm failure on the missing behavior.
- [x] Register once at workspace creation and observe host changes. Require explicit legacy profile assignment. Implement actor, utility and domain palette entries from the spec. Save from scratch or selection with named ports, worker, mode, prompt, icon and color. Validate import, sanitize export, pin instances and preview upgrades. Preserve unresolved node configuration.
- [x] Repeat `rtk cargo test --locked -p ai_workflow builder_activation`. Require PASS.
- [x] Commit `Bind one editor and reusable templates`.

Evidence — 18 focused and 94 combined UI/host tests passed with workspace/test-support. Explicit unlock and interrupted assignment regression covered.

### Task 9. Execute a packaged Bun node in isolation

**Files:** `+R/bun.rs`, `R/worker.rs`, `+extensions/workflow-builder/normalize.ts`

**Interfaces:** Consume Job and ArtifactRef. Add async `run_bun(job: Job, cancel: CancellationToken) -> Result<Vec<ArtifactRef>>`.

- [x] Add failing `bun_isolation` assertions → `native_graph_starts_without_bun; normalized_output_matches_schema; timeout_kills_child; unscoped_access_denied; missing_isolation_blocks_start`.
- [x] Run `rtk cargo test --locked -p workflow_runtime bun_isolation`. Confirm failure on the missing behavior.
- [x] Use a pinned Bun image in an isolated managed container on supported hosts. Mount only declared inputs read-only and a private output directory. Disable ambient network, credentials and Docker socket. Limit CPU, memory, time and bytes. Validate one JSON request and response. Include a real local sandbox smoke run alongside fake launcher tests.
- [x] Repeat `rtk cargo test --locked -p workflow_runtime bun_isolation`. Require PASS.
- [x] Commit `Execute a packaged Bun node in isolation`.

Evidence — 59 core/runtime tests with two real Docker smoke tests passed. Bun runs embedded normalize.ts only.

### Task 10. Edit the approved graph on the native canvas

**Files:** `U/canvas_view.rs`, `U/panel.rs`, `U/client.rs`

**Interfaces:** Consume try_connect, TemplateStore::instantiate and Coordinator::submit. Add `WorkflowView::apply_edit(&mut self, edit: GraphEdit, cx: &mut Context<Self>) -> Result<()>` and Viewport::screen_to_world(&self, point: Point<Pixels>) -> Point<Pixels>.

- [x] Add failing `builder_canvas` assertions → `failed_rewire_keeps_original; undo_delete_restores_ports; keyboard_and_drag_create_equal_graphs; reopening_preserves_positions; launch_uses_one_revision`.
- [x] Run `rtk cargo test --locked -p ai_workflow builder_canvas`. Confirm failure on the missing behavior.
- [x] Implement V9 shapes, typed handles, curved arrows, labeled branches, wire toolbar, selection and focus. Support Escape, keyboard movement, undo and accessible worker settings. Connect Run and Stop to the daemon client. Verify install → create → save → reopen → run agent and Bun → disable → reopen fallback using a disposable profile.
- [x] Repeat `rtk cargo test --locked -p ai_workflow builder_canvas`. Require PASS.
- [x] Commit `Edit the approved graph on the native canvas`.

Evidence — e67f70d5 and 982904fe. Native macOS dev launch confirmed Single agent and Node Palette. GPUI simulated port drag, keyboard, undo, toolbar, compatible conversions and position after drop. Real extension host install, save, reopen, daemon IPC, disposable Claude service, real Docker Bun, disable and read-only reopen. 110 tests passed with Docker enabled on rerun after one Bun timeout fixture error. No live provider or Keychain access. Manual installer picker opened and canceled, app preview used a seeded profile.

### Task 11. Navigate and monitor large graphs

**Files:** `U/canvas_view.rs`, `+U/minimap.rs`

**Interfaces:** Consume Viewport and RunEvent. Add Minimap::visible_rect(&self, viewport: &Viewport) -> Bounds<Pixels> and WorkflowView::apply_events(&mut self, events: &[RunEvent], cx: &mut Context<Self>).

- [x] Add failing `viewport_roundtrip` assertions → `world_error_px < 1.0; active_markers_match_after_pan; idle_animation_count == 0; reduced_motion_has_static_status`.
- [x] Run `rtk cargo test --locked -p ai_workflow viewport_roundtrip`. Confirm failure on the missing behavior.
- [x] Share transforms for fit, zoom, pan, click, drag, arrows and minimap resize. Freeze bounds during minimap drag. Batch ordered deltas, cull offscreen nodes and animate only active paths in transfer direction. Test empty bounds, resize and two-way edges. Compare Fullstack, YouTube and 60-node samples to V9.
- [x] Repeat `rtk cargo test --locked -p ai_workflow viewport_roundtrip`. Require PASS.
- [x] Commit `Navigate and monitor large graphs`.

Evidence — 57c556f4 and f3230d82. Four viewport tests passed. Native GPUI rendered 10, 10 and 60 markers matching V9 samples. Checked drag, resize, culling, static reduced motion, bounded-loop exit, lost response recovery and Docker Bun. 114 tests passed including opt-in integrations. Full application dev build at 57c556f4 passed. Profiling remains in task 18. Known zoom floor after Fit below 8% pending review.

### Task 12. Place jobs on local and always-on coordinators

**Files:** `+R/remote.rs`, `R/coordinator.rs`, `R/bin/wu-workflow.rs`, `U/client.rs`, `U/panel.rs`

**Interfaces:** Consume CoordinatorRef, Launch, Worker and Store. Add `select_worker(job: &Job, candidates: &[WorkerOffer]) -> Result<Option<Uuid>>` and async `preflight(launch: &Launch) -> Result<TransferPreview>`.

- [x] Add failing `coordinator_ownership` assertions → `runs_after_lost_ack == 1; fallback_launch_count == 0; offline_remote_progresses; laptop_only_waits; denied_snapshot_bytes == 0`.
- [x] Run `rtk cargo test --locked -p workflow_runtime coordinator_ownership`. Confirm failure on the missing behavior.
- [x] Use the same binary in local, server and outbound worker roles. Authenticate with mutually verified TLS, enroll per profile and advertise tools, CPU, RAM, GPU and storage. Reserve capacity before issuing a lease. Present exact snapshot files before authorized transfer. Pin owner and key across reconnect. Use two independent stores and disconnect one client during a server run. Test stale credentials, quota exhaustion and unapproved placement.
- [x] Repeat `rtk cargo test --locked -p workflow_runtime coordinator_ownership`. Require PASS.
- [x] Commit `Place jobs on local and always-on coordinators`.

Evidence — 190b0b0c and 1eca8d3a. 125 tests passed including Docker and 11 focused ownership cases. Separate mTLS loopback smoke ran real server and worker binaries after client disconnect. Verified lost acknowledgement, changed saved owner, post-commit denial, capacity and queue progress. Use matching binaries and manually provisioned enrollment. Remote scope covers context files, conditions and isolated Bun. No live server, GPU, Linux or entire app restart validation.

### Task 13. Supervise approvals and focused repairs

**Files:** `C/scheduler.rs`, `R/store.rs`, `+U/threads.rs`, `U/canvas_view.rs`, `components/pages/agent_chat/src/session.rs`

**Interfaces:** Consume ExecutionPlan and RunEvent. Add `authorize(grant: &Approval, request: &WriteIntent) -> Result<()>` and `repair_scope(plan: &ExecutionPlan, changed: &[Uuid]) -> Result<Vec<Uuid>>`.

- [x] Add failing `approval_revision` assertions → `changed_target_denied; changed_digest_requires_tests; revoked_approval_denied; unaffected_artifacts_reused; old_revision_unchanged`.
- [x] Run `rtk cargo test --locked -p workflow_core approval_revision`. Confirm failure on the missing behavior.
- [x] Define Approval and WriteIntent in C/scheduler.rs. Bind approval to profile, revision, attempt, target and digest. Persist decisions and prevent double consumption. Fork at a checkpoint, preview transitive invalidation and require confirmation. Implement Threads, per-node conversation, manual start, pause, rejection, cancellation and previews for media, logs and diffs. Test a repair suggestion without auto-applying it. Add ai_workflow GPUI test threads_repair for reconnect, waiting and retry.
- [x] Repeat `rtk cargo test --locked -p workflow_core approval_revision`. Require PASS and run `rtk cargo test --locked -p ai_workflow threads_repair`.
- [x] Commit `Supervise approvals and focused repairs`.

Evidence — bf75f0c8, ebd11a8f, 94f590a8. 285 passed after first fixes including agent chat. 132 passed after scheduler regression fix including both Threads tests, Docker, lease expiry and forked repair. Confirmed canceled prerequisites block repair and unrelated branches remain excluded. Earlier Bun timeout fixture intermittently failed. Session history, terminal local repair checkpoints and text/image previews only. Previous forks stored as skipped cannot reconstruct exclusion.

### Task 14. Bound external integrations

**Files:** `+R/adapters.rs`, `R/worker.rs`, `U/templates.rs`

**Interfaces:** Consume Job and ArtifactRef. Define async `invoke_adapter(job: Job, cancel: CancellationToken) -> Result<Vec<ArtifactRef>>`.

- [x] Add failing `adapter_contract` assertions → `n8n_unavailable_native_ok; webhook_timeout_visible; bad_auth_redacted; undeclared_tool_denied; oversized_response_rejected`.
- [x] Run `rtk cargo test --locked -p workflow_runtime adapter_contract`. Confirm failure on the missing behavior.
- [x] Register typed HTTP, n8n webhook, MCP, CLI, Python, URL and S3 adapters. Reuse credential references, scoped execution, cancellation and output limits. Resolve bucket, document, task, thread, prior result and iteration bindings with provenance. Verify against loopback doubles, including redirects outside scope.
- [x] Repeat `rtk cargo test --locked -p workflow_runtime adapter_contract`. Require PASS.
- [x] Commit `Bound external integrations`.

Evidence — cef3eb7a, 069a53d1, 9b7850ae. 150 passed with Docker after lifecycle and signed URL fixes. 63 runtime and helper cases passed after escaped MCP echoes fix including 16 adapter cases. Local doubles only. macOS Keychain references, presigned GET, trusted tools. Older placeholder bucket nodes require re-adding.

### Task 15. Produce a reviewable ComfyUI video

**Files:** `+crates/workflow_runtime/tests/media.rs`, `+R/media.rs`, `R/adapters.rs`, `extensions/workflow-builder/workflow.json`

**Interfaces:** Consume invoke_adapter and authorize. Add async `render_media(job: Job, cancel: CancellationToken) -> Result<Vec<ArtifactRef>>`.

- [x] Add failing `comfy_recovery` assertions → `submit_count == 1; recovered_prompt_id == original; unrelated_interrupts == 0; missing_model_blocks_submit; unapproved_uploads == 0`.
- [x] Run `rtk cargo test --locked -p workflow_runtime comfy_recovery`. Confirm failure on the missing behavior.
- [x] Import API JSON by digest, validate node IDs, models and mappings, bind prompt, seed and source. Persist POST /prompt ID, consume /ws and reconcile /history/{prompt_id}. Reconcile uncertain submission before retry. Use scoped cancel only. Exercise parallel visuals, voice and music with local fixtures, FFmpeg and a stub YouTube endpoint. Check playable MP4, duration and preview rejection.
- [ ] Record a separate configured ComfyUI image/video smoke run without installing arbitrary nodes.
- [x] Repeat `rtk cargo test --locked -p workflow_runtime comfy_recovery`. Require PASS.
- [x] Commit `Produce a reviewable ComfyUI video`.

Evidence — 3cf5fc0c, 35380a33 and cffd7f79. 162 local tests, 48 concurrent render checks, then 74 runtime tests including 11 recovery tests. Actual FFmpeg and FFprobe, 1 second 320×180 H.264/AAC. Seven-node recipe uses supplied WAV files. Local doubles for ComfyUI and upload. Configured image/video smoke remains unavailable without a server and model mapping.

### Task 16. Isolate Docker development from AWS release

**Files:** `+crates/workflow_runtime/tests/floci.rs`, `+R/aws.rs`, `R/adapters.rs`, `extensions/workflow-builder/workflow.json`, `+crates/workflow_runtime/tests/fixtures/compose.yaml`

**Interfaces:** Consume Job, authorize and ArtifactRef. Add async `prepare_dev(job: &Job) -> Result<DevEnvironment>` and async `deploy(job: Job, approval: Approval) -> Result<DeploymentReceipt>`.

- [x] Add failing `floci_boundary` assertions → `emulator_down_blocks_tests; real_aws_calls == 0; unsupported_service_fails_closed; wrong_account_denied; borrowed_stack_survives; changed_commit_denied`.
- [x] Run `rtk cargo test --locked -p workflow_runtime floci_boundary`. Confirm failure on the missing behavior.
- [x] Use an isolated network, pinned image and unique Compose project or attach to an authorized instance. Probe required operations with synthetic credentials at the configured endpoint. Block public AWS egress, host profiles and metadata. Run parallel frontend/backend and Floci setup, join tests and bind results to the commit and digest. Preview the separate project deploy command with account, region, environment and changes. Verify target identity and remove emulator overrides. Route verification to a fake deploy adapter only. Clean up owned resources on cancel.
- [x] Repeat `rtk cargo test --locked -p workflow_runtime floci_boundary`. Require PASS.
- [x] Commit `Isolate Docker development from AWS release`.

Evidence — 90945400 and 16552488. 171 workflow tests then 83 runtime tests including nine Floci checks. Real pinned Docker Floci and isolated Bun with a self-contained wu.feature.ts bundle. S3 ListBuckets only. Verified cleanup while Docker responsive. Simulated deploy only, no public AWS calls. Linux and physical UI outstanding.

### Task 17. Exercise both end-to-end workflows

**Files:** `+crates/workflow_runtime/tests/workflow_journeys.rs`, `U/threads.rs`, `extensions/workflow-builder/workflow.json`

**Interfaces:** Consume the installed manifest fixtures, Coordinator::submit and events. Produce reusable test fixtures for the two complete templates.

- [x] Add failing `workflow_journeys` assertions → `youtube_repair_reuses_audio; fullstack_rejection_skips_deploy; server_restart_replays_once; pending_approval_survives; external_writes == 0`.
- [x] Run `rtk cargo test --locked -p workflow_runtime workflow_journeys`. Confirm failure on the missing behavior.
- [x] Run a real test daemon with temporary stores, isolated workers and stub providers. Disconnect after fan-out and recover during approval. Assert one branch retry, canceled children and correct artifact digests. Repeat the two journeys in Wu with local and server placement. Record simulated versus real provider coverage separately.
- [x] Repeat `rtk cargo test --locked -p workflow_runtime workflow_journeys`. Require PASS.
- [x] Commit `Exercise both end-to-end workflows`.

Evidence — 4469d680, 2c0b5e80, a2da9eec. 183 passed on repeat after intermittent Bun test failure. Actual GPUI local and enrolled resident mTLS server recipes on macOS, Docker Floci, FFmpeg, restart, cancellation and tampered video. Disposable providers and simulated release. Linux ARM64 offline runtime compilation passed. Live Linux Secret Service and full Linux execution unverified. Outbound workers limited to files, conditions and Bun. Repairs local.

### Task 18. Measure and tune native rendering

**Files:** `+U/performance.rs`, `U/canvas_view.rs`, `U/minimap.rs`

**Interfaces:** Consume Viewport and apply_events. Add a test-only fixture and record frame intervals from a visible native run, separate from deterministic GPUI tests.

- [x] Add failing `workflow_frame_budget` assertions → `fixture_counts == (500, 750, 20); idle_redraws == 0; offscreen_cards_not_materialized; status_updates_coalesced`.
- [x] Run `rtk cargo test --locked -p ai_workflow workflow_frame_budget`. Confirm failure on the missing behavior.
- [x] Replay 30 seconds of pan and zoom on a recorded 60 Hz reference desktop. Report p95 against 16.7 ms, input latency, peak memory and idle CPU. Compare 60 and 500 nodes. Check both density extremes, enlarged text and reduced motion. Keep the measurement record in this plan.
- [x] Repeat `rtk cargo test --locked -p ai_workflow workflow_frame_budget`. Require PASS.
- [x] Commit `Measure and tune native rendering`.

Evidence — b9957adc. Two focused tests passed. Package tests 69 passed and 3 ignored. Measured on M1 16 GiB.

Working tree identical to b9957adc, package opt-level 2 with GPUI dev, Metal at nominal 60 Hz. See t18-opt-{60,500,reduced}.log and corresponding .log-window observations. Driver t18-run-final.sh and those logs are local evidence beside the brief. Overhead includes the instrumented wrapper and test-support. Timings are one run per configuration.

| Nodes / edges / active | Density, 18 px | Motion | Seconds | Measured paints | p95 paint interval | p95 wheel to paint | Peak RSS | Idle CPU |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 500 / 750 / 20 | Compact | On | 30.003 | 1,187 | 32.011 ms | 27.517 ms | 147.66 MiB | 0.0% |
| 60 / 90 / 20 | Compact | On | 30.000 | 1,670 | 23.149 ms | 20.163 ms | 133.55 MiB | 0.0% |
| 500 / 750 / 20 | Comfortable | Reduced | 30.020 | 1,220 | 30.767 ms | 26.539 ms | 145.52 MiB | 0.16% |

All three processes exited 0 and each recorded zero inactive GPUI frame callbacks. CoreGraphics verified an onscreen window for each process. The proposed 16.7 ms p95 paint interval was missed in all three runs. At the same density, the larger case added 8.862 ms p95 interval and 14.11 MiB peak RSS. These observations cannot establish shipping performance or isolate the effect of reduced motion from density. The native window was exercised through replay including enlarged text. No manual pixel or typography audit, physical mouse-to-display latency, release build, or monitor of real running external tasks. The previous Task 11 native tests also passed for reduced-motion packet suppression, minimap navigation and keyboard use.

### Task 19. Apply Wu branding across app surfaces

**Files:** `+script/verify-workflow-icon`, `+assets/images/wu_app.svg`, `assets/images/wu_icon.png`, `crates/wu/resources/app-icon.png`, `crates/wu/resources/app-icon@2x.png`, `crates/wu/resources/app-icon-dev.png`, `crates/wu/resources/app-icon-dev@2x.png`, `crates/wu/resources/windows/app-icon.ico`, `crates/wu/resources/windows/app-icon-dev.ico`

**Interfaces:** Consume the V9 mark. Produce the same asset paths used by crates/wu/Cargo.toml, crates/wu/build.rs, Welcome and onboarding.

- [x] Add failing `icon_assets` assertions → `all_variants_match_mint_command; png_sizes == [512, 1024]; ico_contains_small_and_large; document_icon_unchanged`.
- [x] Run `rtk python3 script/verify-workflow-icon`. Confirm failure on the missing behavior.
- [x] Use the approved #7de1c5 rounded square and #11332e glyph. Preserve transparent corners, ICO sizes and the Wu name. Check rendered icons at 16, 32, 48 and 112 px. Preserve Document.icns and file association assets.
- [ ] Verify installed dev and release packaging on macOS, Windows and Linux.
- [x] Repeat `rtk python3 script/verify-workflow-icon`. Require PASS.
- [x] Commit `Apply Wu branding across app surfaces`.

Evidence — ede13a6c. Four icon assertions passed including 6 ICO sizes, 512/1024 PNGs and Document.icns checksum. Inspected 16/32/48/112 px. Static packaging references on all three platforms. Installed binaries unverified.

### Task 20. Verify the integrated branch

**Files:** `docs/plans/2026-12-13-workflow-builder.md`, `docs/ARCHITECTURE.md`, `docs/DOMAIN.md`, `docs/DESIGN.md`, `docs/storybook.html`.

**Interfaces:** Use the repository verification commands in docs/README.md. Preserve existing CI work on ci/wu-pipeline.

- [x] Update only lasting ownership, domain and interaction changes. Link shared controls and domain screens to Storybook. Record browser, native and packaging evidence separately.
- [x] Run `rtk cargo metadata --locked --offline --no-deps --format-version 1`. Confirm both new crates and the default Wu member.
- [ ] For each touched Rust package run `rtk cargo fmt -p "$package" -- --check`, `rtk cargo check --locked -p "$package"`, `rtk cargo test --locked -p "$package"` and `rtk ./script/clippy -p "$package"`. Record passed, failed and skipped counts and direct consumer coverage.
- [ ] Launch `rtk cargo run --locked -p wu --bin wu`. Repeat installation, recovery, approval, keyboard, cancellation, profile switching, domain previews and icon checks against the approved prototype on a disposable profile.
- [x] Reconfirm integration target dev. At planning time `rtk git merge-base dev HEAD` returned `dd39ad879979d9c137e161bc693b89f9d3760412`. Set BASE to the confirmed fork. Review `rtk git diff --check "$BASE" -- . ":(exclude)docs/plans/archived" ":(exclude)docs/specs/archived"`, staged, unstaged and new files excluding both archived directories.
- [ ] Run `rtk ./script/verify targeted --base "$BASE"`. Inspect omissions and run `rtk ./script/verify full --base "$BASE"` for workspace-wide changes. Record exit codes and unresolved gaps below.
- [x] Commit `Document and verify Workflow Builder` by path. Keep this plan active on FAIL, PARTIAL or missing evidence. Follow the repository finish step only when the Definition of Done is satisfied. Never auto-publish or integrate.

#### Verification on 2026-12-14

Integration target `dev` confirmed at the planned fork. The branch includes earlier CI changes. The Builder diff from 915e99db covers ten packages including Wu resources. Reviewed the branch scope and staged, unstaged and untracked paths with both archive exclusions. The two untracked local-build-budget documents remain outside this work. Offline metadata exited 0 with 183 members, including workflow_core and workflow_runtime, and only wu as default.

**Browser and documentation.** The harness passed 89 tests with none ignored. The UI scanner found 795 entries in 301 files, 158 stories and zero unclassified entries. Chrome passed file and loopback HTTP previews at 375 and 1280 px. Checked six gallery links at both widths plus simulated extension and template choices, Run, Stop and disabled approval. Checked relative guide links. Browser controls do not execute workflows.

**Native.** On macOS at 513f4bb2 the daemon and Wu built with the system linker and runtime shaders for Wu. Launched the debug binary directly with a disposable profile seeded with Builder 1.0.0 (digest `197949c560469dc2bd8eb763f26b75239f946f432be15b2c4183d620511d7aac`). Observed Personal assignment, a seven-node YouTube graph, parallel media branches, minimap and Home fit at 91%. Relaunch retained Personal. Fullstack showed five nodes at 135% fit. E selected a wire with six toolbar options, Escape dismissed it and Save showed V2 · Fullstack. Installation through Extensions, recovery, approval, cancellation, switching profiles, artifact previews and icon appearance still need a full manual walkthrough. Earlier GPUI and runtime tests are separate evidence. No live providers. Task 18 missed the proposed frame target.

**Packaging.** Four static icon tests passed using Python with Pillow. Installed development and release bundles remain unverified on all three platforms. The configured ComfyUI smoke check in Task 15 also remains open.

**Partial verification.** Stopped remaining builds and tests at the user’s request. All ten Builder packages passed formatting. Before final test-only lint edits, workflow_core passed 23, agent_harness passed 385 with 7 ignored and agent_chat passed 154. Two workflow_runtime attempts failed the Bun timeout fixture (48 passed, 1 failed, 2 ignored before stopping). Serial retry passed 82 with 8 ignored. After 8c67e970 five focused executions passed. The Clippy wrapper passed for workflow_core and workflow_runtime after 82980e7’s fixture changes. No full test rerun after those edits. Default ai_workflow tests failed to build because xcrun could not find metal. Extension testing was interrupted. No test counts for extension_host, extension_cli, extensions_ui or wu. Per-package checks, remaining Clippy and complete direct consumer verification were skipped. Direct consumers of workflow_core are extension_host, ai_workflow and workflow_runtime. The UI also consumes workflow_runtime and feeds wu.

Both verification modes selected all 183 packages. Branch whitespace and workspace formatting passed. Targeted workspace check exited 101 on the missing Metal compiler. Targeted verification was interrupted after that failure and full verification during workspace check. Retries stopped on request, with no final verifier verdict. The scope tool separately flagged .gitignore, two icon assets, three extension files, two bundling scripts and the icon checker. Those files require asset, package and installation evidence outside Rust package selection. Keep the plan active.

## Evidence index

| Design acceptance | Tasks | Evidence to record during execution |
| --- | --- | --- |
| Installation and fallback | 1, 6–10 | Package version, migration and rollback results |
| Durable execution | 2–6, 13 | Restart, replay and repair counts |
| Both domains | 15–17 | Fixture digests, failure paths and external service coverage |
| Distributed and external | 5, 12, 14, 17 | Worker hosts, disconnections and grant decisions |
| UX and performance | 10–11, 18 | Native timings, accessibility and visual comparison |
| Wu icon | 19 | Platform, channel, size and packaging results |
| Final verification | 20 | Branch base, package scope, commands, counts and exit codes |
