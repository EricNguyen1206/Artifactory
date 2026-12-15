# Wu GPUI Native C Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Migrate verified Wu behaviors incrementally while preserving a working Rust implementation for every entry.

**Architecture:** An opt-in TypeScript executable owns GPUI Native windows. A Rust supervisor retains a single service owner and can launch the Rust rescue UI. Durable state remains in Rust.

**Tech Stack:** Rust GPUI, React, TypeScript, GPUI Native, Bun with optional AOT.

**Spec:** docs/specs/2026-12-15-gpui-native-c-design.md

## Global Constraints

- Work on rewrite/gpui-native-c independently against 15de3701. As of 2026-12-16 heavy builds are authorized on CI only. Keep local checks lightweight. Stop at the branch push without waiting for CI.
- Read docs/README.md first. Follow docs/DOMAIN.md. No irreversible schemas, parallel writers, secret snapshots or mixed GPUI versions in one window.
- Default to Rust. Keep the baseline executable independently runnable and never remove it. No launch, installation or migration during review. Review docs/DESIGN.md and docs/storybook.html and obtain UI approval before native UI edits.
- Use disposable profiles and synthetic data. A failed integration gate blocks expansion. Record evidence and keep unverified features on Rust.

## Review Focus

1. Unknown features and missing capabilities open Rust safely (1, 5).
2. Late events from another workspace or generation are rejected (2).
3. A dead shell cannot orphan an active job (3).
4. A stale acknowledgement cannot revoke a live window (4).
5. Interrupted edits and uncertain submissions preserve drafts and prevent duplicate writes (6).

---

## Implementation checkpoint

Tasks 1–2 have a static inventory and an About-only v1 channel. Runtime discovery, including unresolved handler bindings, remains pending. Tasks 3–4 are isolated probes. Normal startup still uses Rust. Do not promote on probe success alone.

The macOS arm64 and Linux x64 GNU development probe loads the pinned native addon. A private, short-lived service locks the checkout probe directory. It validates the acknowledgement after process exit and immediately retires the synthetic lease. Live authority, service extraction, shared jobs, terminals, native controls and Rust recovery remain open. Run native provisioning on CI only.

- [x] Check the TypeScript channel under Node with five valid variants and fifteen rejected frames. Review the probe source and format new Rust modules.
- [x] Review [About prototype](../specs/2026-12-15-gpui-native-c.html) before editing native UI.
- [ ] On CI only, use a trusted checkout with Bun 1.4.5. From `ui/gpui-native` run `bun run provision` once, then `bun install --frozen-lockfile --ignore-scripts`. From the repository root run `CARGO_BUILD_JOBS=1 cargo run --locked -p wu --bin wu -- --gpui-native-c-probe`. Expect a successful exit with Rust retaining every window. Check disabled, stale and unavailable peer behavior separately.

## 2026-12-16 CI handoff

- [x] Upgrade Darwin arm64 Bun to 1.4.5 and install the frozen shell dependencies with lifecycle scripts disabled. Include the runtime dependencies eventsource-parser and zod for the extracted adapter.
- [x] Exercise the standalone entry. Startup stops before opening a window because grampus has no Wu addon. Keep the native build off this Mac.
- [x] Run 13 Bun tests including TSX invalidation and syntax error recovery. Node runs the 12 portable tests. The Python harness passed 96 tests and the scanner. Check the new workflow with actionlint 1.7.12.
- [x] Run `bun --no-install --no-env-file src/smoke.ts --memory-only` in a temporary shell copy with the pinned React and runtime sources transpiled to JS. About mounted with the expected headline, version, commit, OK and Copy callbacks. Rendering again without a commit removed that field. This uses the memory renderer only.
- [x] Configure [.github/workflows/gpui-native-c.yml](../../.github/workflows/gpui-native-c.yml) for pushes to rewrite/gpui-native-c. Build in isolation, test the extracted adapters, addon identity, Kit registration and framed acknowledgement on both targets, then run the focused Wu and coordinator tests, Wu debug build and probe on Linux.
- [ ] Check CI results in a later session. From a trusted matching run use the gpui-native-darwin-arm64 artifact. In ui/gpui-native with no existing .upstream directory, extract addon.tar.gz there and run `bun install --frozen-lockfile --ignore-scripts`, `bun --no-install --no-env-file src/smoke.ts` and `bun run dev`. Keep existing caches intact. Verify real rendering, keyboard and recovery before expanding.

## C development phases

- [x] Phase 1. Review the branch against 15de3701. The [pinned core](https://raw.githubusercontent.com/countradooku/gpui-native/e70735599b5368313f214249ed531ea7623a1fba/packages/core/package.json) lists both targets. The [adapter](https://raw.githubusercontent.com/countradooku/gpui-native/e70735599b5368313f214249ed531ea7623a1fba/packages/react/package.json) accepts React 19.2.8 and pins reconciler 0.33.0. The GPUI revision matches the core manifest. At initial review local Bun was 1.4.0, below the 1.4.5 pin. No addon or dependency installation was present in grampus.
- [x] Phase 2 source. Select the addon by target, validate its bytes and registry source against the pinned revisions, and keep the interactive pipe open to detect owner loss. Preserve Linux parent-death signaling. Refuse old or mismatched cache markers without deleting directories.
- [ ] Phase 2 runtime. Verify both platforms with the Task 5 checklist. Kill Wu with About open and confirm no child survives. Kill the child and confirm Rust recovers once. Check cold and cached provisioning separately.
- [x] Phase 3 source. Use one Cargo job during local provisioning. After authorized provisioning, `bun install --frozen-lockfile --ignore-scripts` and `bun run dev` in `ui/gpui-native` use a synthetic About view. Copy logs intent only. The dev entry does not start Wu, provision, or call Cargo. Use `CARGO_BUILD_JOBS=1` for local Rust commands. Leave CI and release profiles unchanged.
- [x] Phase 4 source. Watch About.tsx in standalone mode only. Replace that component on the existing root, restore keyboard focus, and retry the previous component on synchronous mount failure. Abort the preview if restoration fails. Changes to the window host require restarting dev.
- [ ] Phase 3–4 measurements. Verify Bun cache invalidation, syntax-error recovery, focus and unchanged window identity over repeated saves. Check for zero Cargo invocations. Measure cached startup to first paint under 2 s, edit to visible frame under 300 ms, scrolling at 60 FPS on a representative surface and idle process-tree memory under 200 MB if feasible. Follow Task 8. No timings recorded yet.
- [ ] Phase 5. Obtain prototype approval and pass live mixed rendering and recovery before adding shared controls, titlebar, sidebar, tabs, workspace, command palette, Settings, Agent Chat or Workflow Builder.

Keep one React root per window and use the registered Kit control in the verified addon. Defer a separate controls crate until a Wu-specific control needs one. The probe and About use separate, short-lived channels. Neither owns real jobs. The empty feature registry and test-only parity, recovery and promotion functions provide no live routing or write safety. Existing coordinator callers ignore the reservation distinction. Keep all writes and pending drafts in Rust. Avoid another service or routing layer until a live handoff is proven.

### Verification in grampus on Darwin arm64

- [x] Count 2,484 unique inventory IDs and 49 page entries. All current page directories have a row. Runtime binding coverage is still open.
- [x] Run `node --test ui/gpui-native/src/*.test.mjs` with Node 22.23.5. All 12 passed, including simulated binary changes, split frames, EOF, duplicate input, reload failure and retry. A plain JS cache invalidation check on Bun 1.4.0 returned the edited value. Neither exercise loads the native addon.
- [x] Run `PATH="$PWD/.venv/bin:$PATH" ./script/verify harness`. All 95 Python tests passed. Scanner counted 795 entries and zero unclassified after refreshing the AboutWindow line reference. Rustfmt passed for about.rs and supervisor.rs.
- [x] Preview `./script/verify targeted --base 15de3701 --dry-run`. The harness selects Node tests, workflow_runtime, wu, wu_shell and direct consumer ai_workflow. A TS-only fixture skips Cargo locally. Node checks require a runtime with built-in TypeScript stripping.
- [ ] After build approval, set `export CARGO_BUILD_JOBS=1` in the local terminal before running Rust checks. The shared Cargo default remains four. Run targeted verification and the final checks below. No build, app launch, rendering, keyboard, clipboard, recovery or performance result is claimed here.

## File ownership

Create the following Rust modules under crates/wu/src, each with inline tests. Register them in crates/wu/src/main.rs. Expose shared interfaces as pub(crate). Define Route with Debug, PartialEq and Eq. Import Route from crate::registry wherever used. Keep test helpers under cfg(test). New TypeScript files live under ui/gpui-native. Existing domain modules remain the Rust owners. Paths in each task form its commit scope.

### Task 1: Inventory and default routing

**Files:** Create and test `crates/wu/src/registry.rs`. Wire through `crates/wu/src/main.rs`. Related paths: crates/wu/src/main.rs docs/gpui-native/coverage.tsv.

**Interfaces:**
- Consumes: `dev 15de3701 and components/pages`
- Produces: `fn route(feature: &str, enabled: bool, compatible: bool) -> Route`

- [x] Register the module and add this inline test with the required imports and fixtures.

```rust
#[test]
fn gpui_c_registry() {
    assert_eq!(route("unknown", true, true), Route::Rust);
    assert_eq!(route("about", false, true), Route::Rust);
    assert_eq!(route("about", true, false), Route::Rust);
}
```

- [ ] Run `cargo test --locked -p wu --bin wu gpui_c_registry`. Confirm failure for the missing interface or assertion, excluding unrelated toolchain errors.
- [ ] Implement the declared interface in `crates/wu/src/registry.rs`. Register the module from main.rs. Enumerate each page, command including dynamic registrations, extension entry and window using source plus observed dev sessions. Give each behavior a stable ID, owner, target, fixture, baseline steps and outcome, required capabilities, contract version, Rust entry, rollback and evidence. Cross-check every page directory and every registration against a row. Keep missing rows blocked. Define Route::{Rust, Experimental}. Require explicit per-ID opt-in and compatibility. Preserve a Rust-only startup path without JS.
- [ ] Run `cargo test --locked -p wu --bin wu gpui_c_registry` again. Require the named test to pass and record the integration observations in docs/gpui-native/coverage.tsv.
- [x] Review the scoped diff and commit with `git add -- crates/wu/src/registry.rs crates/wu/src/main.rs docs/gpui-native/coverage.tsv` and `git commit -m "Implement Inventory and default routing" -- crates/wu/src/registry.rs crates/wu/src/main.rs docs/gpui-native/coverage.tsv`.

### Task 2: Versioned local channel

**Files:** Create and test `crates/wu/src/channel.rs`. Wire through `crates/wu/src/main.rs`. Related paths: ui/gpui-native/src/channel.ts.

**Interfaces:**
- Consumes: `route(feature: &str, enabled: bool, compatible: bool) -> Route`
- Produces: `fn validate(frame: &[u8], scope: (u64,u64,u64)) -> anyhow::Result<()>`

- [x] Register the module and add this inline test with the required imports and fixtures.

```rust
#[test]
fn gpui_c_channel() {
    assert!(validate(b"{", (1,2,3)).is_err());
    assert!(validate(&frame(1,2,3), (2,2,3)).is_err());
    assert!(validate(&frame(1,2,3), (1,3,3)).is_err());
    assert!(validate(&frame(1,2,3), (1,2,4)).is_err());
}
```

- [ ] Run `cargo test --locked -p wu --bin wu gpui_c_channel`. Confirm failure for the missing interface or assertion, excluding unrelated toolchain errors.
- [ ] Implement the declared interface in `crates/wu/src/channel.rs`. Define Envelope as a tagged union of hello, mutation, command, ack and failure with version, workspace, generation, revision and a variant-specific payload. Define frame(workspace: u64, generation: u64, revision: u64) -> Vec<u8> as a valid v1 test fixture. Use inherited private pipes, length-prefixed JSON, a proposed 1 MiB cap before allocation and 2 s handshake timeout. Mirror the schema with decode(bytes: Uint8Array): Envelope. Deny unknown variants, credentials and raw handles. Rust validates workspace, generation, revision and permissions before dispatch. Reject invalid frames atomically and show a scoped recovery reason. Test success plus wrong version, oversized length and unavailable peer.
- [ ] Run `cargo test --locked -p wu --bin wu gpui_c_channel` again. Require the named test to pass and record the integration observations in docs/gpui-native/coverage.tsv.
- [x] Review the scoped diff and commit with `git add -- crates/wu/src/channel.rs crates/wu/src/main.rs ui/gpui-native/src/channel.ts docs/gpui-native/coverage.tsv` and `git commit -m "Implement Versioned local channel" -- crates/wu/src/channel.rs crates/wu/src/main.rs ui/gpui-native/src/channel.ts docs/gpui-native/coverage.tsv`.

### Task 3: Supervisor and persistent service

**Files:** Create and test `crates/wu/src/supervisor.rs`. Wire through `crates/wu/src/main.rs`. Related paths: crates/wu/src/main.rs ui/gpui-native/src/shell.tsx ui/gpui-native/package.json ui/gpui-native/bun.lock.

**Interfaces:**
- Consumes: `validate(frame: &[u8], scope: (u64,u64,u64)) -> anyhow::Result<()>`
- Produces: `fn restart(shell_failed: bool, service_alive: bool) -> Route`

- [x] Register the module and add this inline test with the required imports and fixtures.

```rust
#[test]
fn gpui_c_supervisor() {
    assert_eq!(restart(true,true), Route::Rust);
    assert_eq!(restart(false,false), Route::Rust);
}
```

- [ ] Run `cargo test --locked -p wu --bin wu gpui_c_supervisor`. Confirm failure for the missing interface or assertion, excluding unrelated toolchain errors.
- [ ] Implement the declared interface in `crates/wu/src/supervisor.rs`. Add opt-in supervisor and private service modes before Wu starts GPUI. Launch a separate TypeScript executable via startShell(): Promise<void> with GPUI Native owning windows. Pin tested React, addon, core, Bun and GPUI revisions. Keep exactly one service holding workspace lock, terminals, jobs and store handles. Kill the shell during a synthetic job and assert the same service PID, lock and job survive, Rust rescue attaches once and TS remains stopped. On service loss block writes pending reconciliation.
- [ ] Run `cargo test --locked -p wu --bin wu gpui_c_supervisor` again. Require the named test to pass and record the integration observations in docs/gpui-native/coverage.tsv.
- [ ] Review the scoped diff and commit with `git add -- crates/wu/src/supervisor.rs crates/wu/src/main.rs ui/gpui-native/src/shell.tsx ui/gpui-native/package.json ui/gpui-native/bun.lock docs/gpui-native/coverage.tsv` and `git commit -m "Implement Supervisor and persistent service" -- crates/wu/src/supervisor.rs crates/wu/src/main.rs ui/gpui-native/src/shell.tsx ui/gpui-native/package.json ui/gpui-native/bun.lock docs/gpui-native/coverage.tsv`.

### Task 4: Window authority and mixed addon

**Files:** Create and test `crates/wu/src/authority.rs`. Wire through `crates/wu/src/main.rs`. Related paths: crates/wu/src/main.rs ui/gpui-native/src/shell.tsx ui/gpui-native/about_registry.rs.

**Interfaces:**
- Consumes: `restart(shell_failed: bool, service_alive: bool) -> Route`
- Produces: `fn transfer(current: u64, checkpoint: u64, ack: Option<u64>) -> Option<u64>`

- [x] Register the module and add this inline test with the required imports and fixtures.

```rust
#[test]
fn gpui_c_authority() {
    assert_eq!(transfer(3,9,None),None);
    assert_eq!(transfer(3,9,Some(8)),None);
    assert_eq!(transfer(3,9,Some(9)),Some(4));
}
```

- [ ] Run `cargo test --locked -p wu --bin wu gpui_c_authority`. Confirm failure for the missing interface or assertion, excluding unrelated toolchain errors.
- [ ] Implement the declared interface in `crates/wu/src/authority.rs`. Compare and swap the current window generation in the service after validating the replacement and matching checkpoint. Reject overflow and duplicate acks. Preserve the old owner on failure. Verify the registered Rust Kit button inside the same renderer build. Only add a custom control if Kit cannot provide parity. Never pass entities over IPC. For unsupported screens attach a Rust window to the same service. Verify a second window and terminal stay active. If attachment is unavailable choose Wu at startup. Reserve whole-workspace takeover for read-only trials or explicit recovery.
- [ ] Run `cargo test --locked -p wu --bin wu gpui_c_authority` again. Require the named test to pass and record the integration observations in docs/gpui-native/coverage.tsv.
- [ ] Review the scoped diff and commit with `git add -- crates/wu/src/authority.rs crates/wu/src/main.rs ui/gpui-native/src/shell.tsx ui/gpui-native/about_registry.rs docs/gpui-native/coverage.tsv` and `git commit -m "Implement Window authority and mixed addon" -- crates/wu/src/authority.rs crates/wu/src/main.rs ui/gpui-native/src/shell.tsx ui/gpui-native/about_registry.rs docs/gpui-native/coverage.tsv`.

### Task 5: Read-only About pilot

Prototype approved for About only. Opt-in implementation added. Native compatibility remains unverified. Keep expansion blocked until mixed rendering, recovery and parity are demonstrated.

After build authorization, use the current trusted worktree. The addon must include `ui/gpui-native/about_registry.rs`. Preserve existing upstream work directories.

On macOS arm64 and Linux x64 GNU the TypeScript child owns only the About window. The pinned native Kit supplies the Rust buttons. Wu authorizes clipboard content, retains all workspace state and falls back to its original dialog on failure. Test a missing Copy control with a disposable build where only the kit-button factory registration is skipped. A failed launch disables the experimental path for that session.

- [ ] With build authorization and the prerequisites above, run `CARGO_BUILD_JOBS=1 WU_GPUI_NATIVE_C_ABOUT=1 cargo run --locked -p wu --bin wu` from a trusted development checkout with an isolated profile. Open About twice. Confirm one dialog, correct icon and release details, tab order, Enter, Escape, exact copied text with and without commit metadata, and return of focus. Verify that the worker or child really ran before recording parity.
- [ ] Repeat without the flag, with the runtime missing, with the control missing and with a killed child. Verify Rust-only startup, a clear recovery notice on failure, working Copy, no stale actions and no orphan processes. Record platform and evidence separately.

**Files:** Create and test `crates/wu/src/about.rs`. Wire through `crates/wu/src/main.rs`. Related paths: components/pages/wu_shell/src/about_window.rs ui/gpui-native/src/About.tsx.

**Interfaces:**
- Consumes: `route(feature: &str, enabled: bool, compatible: bool) -> Route`
- Produces: `fn about_route(ready: bool, mixed: bool) -> Route`

- [x] Register the module and add this inline test with the required imports and fixtures.

```rust
#[test]
fn gpui_c_about() {
    assert_eq!(about_route(true,false),Route::Rust);
    assert_eq!(about_route(true,true),Route::Experimental);
}
```

- [ ] Run `cargo test --locked -p wu --bin wu gpui_c_about`. Confirm failure for the missing interface or assertion, excluding unrelated toolchain errors.
- [ ] Implement the declared interface in `crates/wu/src/about.rs`. Wire only the opt-in About action. Render About(props: {version:string, commit?:string, iconId:string}): React.JSX.Element and the Rust copy control in one window. Compare channel, debug suffix, icon, version, optional commit, exact clipboard text, Tab order, keyboard close, reopen and focus return with dev. Remove the control registration and confirm the full Rust About opens with a visible explanation. Stop if mixed rendering fails.
- [ ] Run `cargo test --locked -p wu --bin wu gpui_c_about` again. Require the named test to pass and record the integration observations in docs/gpui-native/coverage.tsv.
- [x] Review the scoped diff and commit with `git add -- crates/wu/src/about.rs crates/wu/src/main.rs components/pages/wu_shell/src/about_window.rs ui/gpui-native/src/About.tsx docs/gpui-native/coverage.tsv` and `git commit -m "Implement Read-only About pilot" -- crates/wu/src/about.rs crates/wu/src/main.rs components/pages/wu_shell/src/about_window.rs ui/gpui-native/src/About.tsx docs/gpui-native/coverage.tsv`.

### Task 6: Draft recovery and single submission

The shared pin helper distinguishes a new reservation from a matching existing pin. Recorded proves neither completed execution nor durability after a sync failure. The legacy submission paths are unchanged. The new submission policy is test-only. No draft recovery or write route is enabled.

- [x] Add interrupted submission, duplicate reservation and cancellation cases in workflow_runtime.
- [ ] After build authorization run `cargo test --locked -p workflow_runtime --lib gpui_c_recovery` and require both coordinator tests to pass on Unix.

**Files:** Create and test `crates/wu/src/recovery.rs`. Wire through `crates/wu/src/main.rs`. Related paths: crates/wu/src/main.rs crates/workflow_runtime/src/coordinator.rs.

**Interfaces:**
- Consumes: `validate(frame: &[u8], scope: (u64,u64,u64)) -> anyhow::Result<()>`
- Produces: `fn may_submit(recorded: bool, cancelled: bool, durable: bool) -> bool`

- [x] Register the module and add this inline test with the required imports and fixtures.

```rust
#[test]
fn gpui_c_recovery() {
    assert!(!may_submit(true,false,true));
    assert!(!may_submit(false,true,true));
    assert!(!may_submit(false,false,false));
    assert!(may_submit(false,false,true));
}
```

- [ ] Run `cargo test --locked -p wu --bin wu gpui_c_recovery`. Confirm failure for the missing interface or assertion, excluding unrelated toolchain errors.
- [ ] Implement the declared interface in `crates/wu/src/recovery.rs`. Keep data, sessions and permissions in Rust. Atomically reserve scoped operation IDs before effects. Journal revisions durably before acknowledging or showing committed edits. Keep pending text, IME and unsaved input in Rust. Reconcile uncertain runs with the original coordinator, show pending and disable repeat submission if offline. Inject failures before journal, after journal, after effect and before reply. Reopen and assert original selection, scroll, focus, draft, one effect at most, no late writes after cancellation and no leaked secrets. Keep writes disabled until these pass.
- [ ] Run `cargo test --locked -p wu --bin wu gpui_c_recovery` again. Require the named test to pass and record the integration observations in docs/gpui-native/coverage.tsv.
- [ ] Review the scoped diff and commit with `git add -- crates/wu/src/recovery.rs crates/wu/src/main.rs crates/workflow_runtime/src/coordinator.rs docs/gpui-native/coverage.tsv` and `git commit -m "Implement Draft recovery and single submission" -- crates/wu/src/recovery.rs crates/wu/src/main.rs crates/workflow_runtime/src/coordinator.rs docs/gpui-native/coverage.tsv`.

### Task 7: Per-feature parity and rollback

No screen is registered for TypeScript dispatch. Keep one mount registry per workspace and reject replayed generation tokens before calling mount. Guard asynchronous side effects at commit time.

- [x] Run `node --experimental-strip-types ui/gpui-native/src/features.test.mjs` under Node 22.23.5. Six fixture tests pass. This excludes TypeScript type checking and native UI.

**Files:** Create and test `crates/wu/src/parity.rs`. Wire through `crates/wu/src/main.rs`. Related paths: docs/gpui-native/coverage.tsv ui/gpui-native/src/features.ts.

**Interfaces:**
- Consumes: `route(feature: &str, enabled: bool, compatible: bool) -> Route`
- Produces: `fn fallback(component_available: bool, compatible: bool) -> &'static str`

- [x] Register the module and add this inline test with the required imports and fixtures.

```rust
#[test]
fn gpui_c_parity() {
    assert_eq!(fallback(true,true),"control");
    assert_eq!(fallback(false,true),"screen");
    assert_eq!(fallback(true,false),"screen");
}
```

- [ ] Run `cargo test --locked -p wu --bin wu gpui_c_parity`. Confirm failure for the missing interface or assertion, excluding unrelated toolchain errors.
- [ ] Implement the declared interface in `crates/wu/src/parity.rs`. Register per-ID mounts in features.ts through mount(id: string, generation: number): () => void. Select a registered Rust control first, then a Rust screen. Dispose stale callbacks on unmount. Execute the independent slices below one behavior at a time. Keep unsupported rows explicitly Rust-owned and exercise fallback with the adapter removed.
- [ ] Run `cargo test --locked -p wu --bin wu gpui_c_parity` again. Require the named test to pass and record the integration observations in docs/gpui-native/coverage.tsv.

For each slice below use the existing Rust owner as the entry point, create the corresponding TSX file with export default function Screen(): React.JSX.Element, and register its mount. Put the per-slice tests in crates/wu/src/parity.rs. Use the same task filter for every slice. Stage and commit each changed owner, TSX, parity.rs, features.ts and coverage row together, separately from the shared routing commit. Split each inventory row into a separate red test, migration, green test and scoped commit. For retained Rust rows test dispatch with no JS.

- [ ] **preferences and navigation** — components/pages/settings_ui/src/settings_ui.rs and ui/gpui-native/src/settings_ui.tsx. Add inline test gpui_c_parity_settings_ui asserting disabled routing returns Route::Rust and enabled compatible routing returns Route::Experimental only for migrated IDs. Run the task filter before and after wiring. On dev, opt-in and rollback, change theme, switch panes, restart and verify the persisted choice and keyboard focus.
- [ ] **project, search and previews** — components/pages/project_panel/src/project_panel.rs and ui/gpui-native/src/project_panel.tsx. Add inline test gpui_c_parity_project_panel asserting disabled routing returns Route::Rust and enabled compatible routing returns Route::Experimental only for migrated IDs. Run the task filter before and after wiring. On dev, opt-in and rollback, open two roots, search, preview and reopen the same path without leaking selection.
- [ ] **Git** — components/pages/git_ui/src/git_ui.rs and ui/gpui-native/src/git_ui.tsx. Add inline test gpui_c_parity_git_ui asserting disabled routing returns Route::Rust and enabled compatible routing returns Route::Experimental only for migrated IDs. Run the task filter before and after wiring. On dev, opt-in and rollback, stage one hunk in a disposable repository, disconnect and verify exact index contents after recovery.
- [ ] **agent chat** — components/pages/agent_chat/src/agent_chat.rs and ui/gpui-native/src/agent_chat.tsx. Add inline test gpui_c_parity_agent_chat asserting disabled routing returns Route::Rust and enabled compatible routing returns Route::Experimental only for migrated IDs. Run the task filter before and after wiring. On dev, opt-in and rollback, stream, cancel, reconnect and restore model, transcript and unsent draft without a second turn.
- [ ] **workflow** — components/pages/ai_workflow/src/ai_workflow.rs and ui/gpui-native/src/ai_workflow.tsx. Add inline test gpui_c_parity_ai_workflow asserting disabled routing returns Route::Rust and enabled compatible routing returns Route::Experimental only for migrated IDs. Run the task filter before and after wiring. On dev, opt-in and rollback, rename without changing UUID, keep legacy editing and preview before upgrade, switch profiles without draft leakage, pin the run snapshot and exercise false and exhausted loop branches.
- [ ] **database** — components/pages/db_client/src/db_client.rs and ui/gpui-native/src/db_client.tsx. Add inline test gpui_c_parity_db_client asserting disabled routing returns Route::Rust and enabled compatible routing returns Route::Experimental only for migrated IDs. Run the task filter before and after wiring. On dev, opt-in and rollback, cancel a sandbox transaction and verify no duplicate writes or credentials in UI snapshots.
- [ ] **extensions and remaining integrations** — components/pages/extensions_ui/src/extensions_ui.rs and ui/gpui-native/src/extensions_ui.tsx. Add inline test gpui_c_parity_extensions_ui asserting disabled routing returns Route::Rust and enabled compatible routing returns Route::Experimental only for migrated IDs. Run the task filter before and after wiring. On dev, opt-in and rollback, verify extension actions, update cancellation, remote reconnect, diagnostics navigation, debugger resume and language actions with the inventory owners. Keep terminal sessions, editor IME, shortcuts and screen reader labels intact.
- [ ] Review the scoped diff and commit with `git add -- crates/wu/src/parity.rs crates/wu/src/main.rs docs/gpui-native/coverage.tsv ui/gpui-native/src/features.ts` and `git commit -m "Implement Per-feature parity and rollback" -- crates/wu/src/parity.rs crates/wu/src/main.rs docs/gpui-native/coverage.tsv ui/gpui-native/src/features.ts`.

### Task 8: Promotion evidence

The Rust audit is test-only. About has zero of 18 evidence records at the implementation checkpoint. For each reviewed result append a semicolon-delimited entry to the evidence cell in docs/gpui-native/coverage.tsv using `promotion-v1|target|requirement|reference`. Use a unique pair per target (Linux, macOS, Windows) and requirement (parity, accessibility, injected-failure-rollback, startup-without-bun, performance, review). Preserve evidence when regenerating the baseline. A reviewer must inspect the linked results, critical defects, draft loss and duplicate effects. A reference alone cannot enable the feature.

**Files:** Create and test `crates/wu/src/promotion.rs`. Wire through `crates/wu/src/main.rs`. Related paths: docs/gpui-native/coverage.tsv.

**Interfaces:**
- Consumes: `route(feature: &str, enabled: bool, compatible: bool) -> Route`
- Produces: `fn eligible(missing: usize, critical: usize, lost: usize, duplicate: usize, rollback: bool, reviewed: bool) -> bool`

- [x] Register the module and add this inline test with the required imports and fixtures.

```rust
#[test]
fn gpui_c_promotion() {
    assert!(eligible(0,0,0,0,true,true));
    for i in 0..4 {
        let mut v = [0; 4];
        v[i] = 1;
        assert!(!eligible(v[0],v[1],v[2],v[3],true,true));
    }
    assert!(!eligible(0,0,0,0,false,true));
    assert!(!eligible(0,0,0,0,true,false));
}
```

- [ ] Run `cargo test --locked -p wu --bin wu gpui_c_promotion`. Confirm failure for the missing interface or assertion, excluding unrelated toolchain errors.
- [ ] Implement the declared interface in `crates/wu/src/promotion.rs`. Require complete evidence on every supported target, including fallback and accessibility. Keep default Rust even when eligible until explicit rollout approval. Alternate at least five runs per variant against dev 15de3701 on identical machines and fixtures. Record clean and incremental build time, edit-to-visible latency, first paint, process-tree memory, input P95 and frame P99 following docs/memory-benchmark.md. Report raw samples, regressions and acceptance decisions per target. Roll back via the feature flag and verify startup without Bun.
- [ ] Run `cargo test --locked -p wu --bin wu gpui_c_promotion` again. Require the named test to pass and record the integration observations in docs/gpui-native/coverage.tsv.
- [ ] Review the scoped diff and commit with `git add -- crates/wu/src/promotion.rs crates/wu/src/main.rs docs/gpui-native/coverage.tsv` and `git commit -m "Implement Promotion evidence" -- crates/wu/src/promotion.rs crates/wu/src/main.rs docs/gpui-native/coverage.tsv`.

## Final verification

- [ ] Run `git diff --check 15de3701` and review tracked and new files.
- [ ] After build authorization run `./script/verify full --base 15de3701`. Require PASS (0) and all parity evidence before finishing. Keep the plan active on partial or failing results.
