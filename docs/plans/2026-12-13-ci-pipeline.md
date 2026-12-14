# Wu CI Pipeline Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver validated Linux x86_64 and Apple Silicon downloads on every eligible dev push and measure time saved without reducing coverage.

**Architecture:** Share one Linux validation workflow across targeted dev pushes, full nightly runs and full release checks. After PASS, two independent platform jobs run concurrently and report to an always-run summary. Reuse Linux packaging across dev, manual and tag runs and share a single guarded publisher.

**Tech Stack:** GitHub Actions, Python 3.10+ standard library, Git, pinned Rust, Bash, rust-cache, macos-15 and ubuntu-24.04.

**Spec:** docs/specs/2026-12-13-ci-pipeline-design.md

## Global Constraints

- Only source edits, lightweight static reading, YAML structure and gh inspection locally. Every command under RED, GREEN, smoke or benchmark below runs exclusively on GitHub Actions. No local builds, tests, app launches or Docker.
- Obtain implementation approval first. Obtain explicit remote authorization before pushing or dispatching. No automatic merge, release, tag creation, migration sign-off or archival. Exclude both Wu archive trees throughout.
- Preserve CLI modes, locked checks, ./script/clippy, test coverage, channel differences, PR read-only access, dispatch controls and the dev exclusions docs/** and .agents/**. PASS 0, FAIL 1, PARTIAL 2. Only PASS permits delivery.
- Keep reports and plans outside the checkout. Never expose signing credentials to PRs or dev. Preserve stable optimizations. Use 14-day dev retention. Never transfer target directories between jobs.

## Review Focus

1. A force push with an existing non-ancestor SHA requires full verification (T1).
2. A component that is also mandatory must run once, including under workspace expansion (T1).
3. A truncated test stream or missing result must block delivery without hiding an earlier failure (T2).
4. A platform rerun must retain the other successful artifact and attribute evidence to the correct attempt (T4, T6).
5. A manual tag publication concurrent with a tag push must preserve unrelated assets and notes (T5).

---

## File map and verification cycle

Modify script/verify for selection, execution and reports, docs/scan_ui.py for progress, docs/test_scope.py, docs/test_report.py and docs/test_workflow.py for regressions. Modify .github/workflows/{build-linux,ui-contract,release}.yml for orchestration. Create .github/workflows/{validate,linux-artifact,publish-release}.yml only for jobs shared across entry points. Add script/ci-linux-deps for the shared apt list including rsync and script/ci-smoke for isolated platform probes. Reuse script/bundle-mac with opt-in Cargo timing reports. Update docs/README.md once behavior is observed.

Use the PR UI contract job for Python fixtures. First add a named CI test step running `python3 -m unittest -v docs.test_scope docs.test_report docs.test_workflow` with the existing scanner dependencies, keeping catalog coverage. Replace this temporary wiring with T3. Run the named modules for each RED and GREEN revision on an authorized CI branch. Where live dev routing cannot be exercised on a PR, use an isolated CI fixture with the same job definitions and no publishing rights. Never broaden production triggers for a test. Record run URLs, SHAs and counts beside each task. Each commit below includes only that task's files and is separate from push authorization.

## Dev recovery for run 49138934542 (2026-12-14)

Resume here before the remaining pipeline rollout. [Job 151159090176, step 7](https://github.com/EricNguyen1206/Artifactory/actions/runs/49138934542/job/151159090176#step:7:1) failed on `0d7a5a24463e14dcf5b8ca8e33b62584b4e965b7` against `dd39ad879979d9c137e161bc693b89f9d3760412`. Root Cargo files widened targeted verification to the workspace. Of 183 isolated package test commands, 107 passed, four failed compilation, eight reported 13 failing tests and 64 returned SKIP. Clippy failed separately. All 89 Python harness tests passed, including the intentional 0.5 s timeout fixture. The dedicated regression, release build and archive steps never ran.

Use the Global Constraints above. No local builds or heavy tests. Run shell examples below on Actions with the pinned compiler. For local inspection prefix commands with `rtk`. Use a fresh implementer and a different reviewer per group. Before seeing the proposed patch, have the reviewer record a reproduction and expected outcome from the original log. The integrator owns workflow files, Cargo.lock and combined evidence. Keep each group in a separate commit. For each row record the failing and passing SHA, job link, counts, ignored cases and verdict. A zero-match filter is inconclusive.

### R1 — Establish a repeatable Linux check

- [ ] Capture package names, first diagnostic, counts and failing command from the original job. Compare the failed SHA to the previous base on an Ubuntu 24.04 runner. Keep the same checkout depth, dependency setup and Cargo flags for reproduction. Record runner and cache state. Do not assume every failure was introduced by this push.
- [ ] Use a disposable, read-only Actions job on the authorized CI branch for the focused commands below. The existing `.github/workflows/ci-pipeline-check.yml` covers only a subset. Add regression assertions in `docs/test_workflow.py` for the Linux setup and WASI isolation before changing `.github/workflows/build-linux.yml`. Run `python3 -m unittest -v docs.test_workflow` before and after. Keep production triggers and manual skip policy unchanged.

### R2 — Repair runner dependencies and linker scope

- [ ] Reproduce the three missing-tool errors. Install `ffmpeg` in the shared Linux setup used by both checks. Verify `ffmpeg -version`, `ffprobe -version`, lavfi and libx264 availability. Run `cargo test --locked -p ai_workflow workflow_journeys::youtube` and `cargo test --locked -p workflow_runtime --test media comfy_recovery`. Require both lost-response recovery and parallel render tests to execute. Repeat each whole package separately, including later integration binaries.
- [ ] Reproduce both atlas failures. Add `mesa-vulkan-drivers` and verify a software Vulkan adapter can be requested with `cargo test --locked -p gpui_wgpu --lib wgpu_atlas::tests`. Require both allocation and removed-texture checks to pass. Preserve the real adapter path.
- [ ] Reproduce `wasm-component-ld` rejecting `-f` in the nested extension build. Replace global mold flags with `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS` retaining the repository's mangling and Tokio flags. Apply the same scope in `.github/workflows/ci-pipeline-check.yml` when reproducing the extension build. Inspect `.cargo/config.toml` and `crates/extension/src/extension_builder.rs`. Verify the native link uses mold and `wasm32-wasip2` receives no mold flag. Run `cargo test --locked -p extension_host --lib test_extension_store_with_test_extension` with an uncached extension.

### R3 — Make each Cargo package independently testable

For each row, reproduce with `cargo test --locked -p "$package"` in a separate invocation. Apply the smallest dev-dependency change and rerun the identical command. Check `cargo tree -e features -p "$package"` for accidental production dependencies. Update the lockfile only when required and review any delta.

- [ ] `crates/clock/Cargo.toml` — provide workspace `parking_lot` for the test clock.
- [ ] `components/pages/component_preview/Cargo.toml` — enable `db/test-support` for `open_test_db`.
- [ ] `crates/fuzzy/Cargo.toml` — enable `path/test-support` for relative path fixtures.
- [ ] `crates/language_extension/Cargo.toml` — enable `util/test-support` for marked text ranges.
- [ ] `crates/gpui_macros/Cargo.toml` — keep inspector and add test support on the GPUI dev dependency. Run `cargo test --locked -p gpui_macros --doc property_test` and require two successful doctests. Add `crates/gpui_macros/tests/property_test.rs` for the generated test wrappers. Run `cargo test --locked -p gpui_macros --test property_test` with a deliberately false property in a disposable CI fixture, then with the valid property. Require an observed failure followed by a nonzero pass count. Investigate remaining strategy diagnostics in `crates/gpui_macros/src/gpui_macros.rs` before changing examples.

### R4 — Correct the three debugger fixtures

- [ ] Run the three named filters individually with `cargo test --locked -p debugger_ui --lib "$filter"`. Inspect `assets/settings/default.json` and `components/pages/debugger_ui/src/tests/`. Preserve user defaults.
- [ ] In `persistence.rs` explicitly arrange the starting dock in `test_invert_axis_on_panel_position_change`. Verify a real horizontal-to-vertical axis change and restored layout.
- [ ] In `new_process_modal.rs` align both reads in `test_save_debug_scenario_to_file` with the canonical Wu path from the save implementation. Assert a new file under `.wu`, update it, and separately test legacy `.zed` lookup.
- [ ] In `console.rs` compare narrow and wide layouts for `test_escape_code_processing`. Wrapping is a hypothesis. If confirmed, fix the test viewport and assert ANSI ranges across wrapped and unwrapped lines. Otherwise isolate the parser or display mapping before editing production code. Keep the original text and style assertions.
- [ ] Rerun all three filters, then the complete `debugger_ui` package.

### R5 — Restore asset and locale checks

- [ ] Reproduce `cargo test --locked -p icons --lib test_no_dangling_icons`. Compare all SVG stems with `IconName` in `crates/icons/src/icons.rs`. Verify the existing `assets/icons/wu_mark.svg` consumer in `components/pages/agent_chat/src/chat_style.rs` and register `WuMark` if confirmed. Require both directions of `cargo test --locked -p icons --lib` to pass.
- [ ] Run `cargo test --locked -p i18n --lib simplified_chinese_strings_are_complete_and_consistent`. Add a component-only key regression for `source_keys` in `crates/i18n/src/i18n.rs`. Scan both crates and components with existing exclusions. Recompute the difference before changing translations. Verify the install/update folder commands and local extension error in `assets/locales/zh-CN/strings/extensions_ui.json`. Preserve placeholders and reject a synthetic stale key. Run the entire i18n suite.

### R6 — Address Clippy and validate credential lookup behavior

- [ ] Reproduce `./script/clippy -p agent_harness`. In `crates/agent_harness/src/usage.rs`, compute the macOS service name from the borrowed config directory before consuming the option for the fallback path. Remove the redundant clone. Preserve Keychain precedence and default versus custom paths.
- [ ] Run `cargo test --locked -p agent_harness` with disposable credentials, Linux package Clippy and a macOS compile of the conditional path. Rerun `./script/clippy` for the workspace. Triage each additional diagnostic to a clean exit without suppressing warnings.

### R7 — Resolve incomplete coverage before declaring success

- [ ] Reconstruct the 64 SKIP results by package and target. Confirm 63 reported no tests and `settings_macros` reported only an ignored example. In `crates/settings_macros/src/settings_macros.rs` exercise the derive with a runnable example supplying the expected local MergeFrom trait. Verify `cargo test --locked -p settings_macros --doc` records a real pass.
- [ ] For each remaining package inspect Cargo targets, platform gating and features. Restore missing test features or add meaningful assertions for required targets. Prefer portable tests of real platform-independent behavior. A linked native run alone cannot clear a Linux SKIP. Check the crate-level gates on `gpui_windows` and `gpui_macos` first. If no portable contract exists, leave the package blocking until a separate reviewed platform policy exists. That policy must use the same explicit package/target mapping in CLI scope and ci-plan, require same-SHA native evidence, and test wrong-platform, stale, absent and successful evidence through ci-phase and ci-summary. Keep every unresolved package PARTIAL. Any proposal to classify a target as inapplicable requires independent evidence and policy review first. Never infer N/A from a zero count or silently exclude a package.
- [ ] Add cases in `docs/test_report.py` and `docs/test_scope.py` for empty, ignored-only, filtered-only, truncated, missing, failed and passing results. Verify `script/verify` CLI and phased reporting agree on required results. Run `python3 -m unittest -v docs.test_report docs.test_scope docs.test_workflow`. A mixed failure plus empty suite must return 1, a required empty suite alone 2, complete passing evidence 0.

### R8 — Independent acceptance and delivery

- [ ] A fresh reviewer compares the full change with the original failure inventory, including all 12 packages, Clippy and all 64 coverage decisions. Require a failing negative case per fix group. Reject weakened assertions, hidden test skips, feature unification, swallowed failures and unrelated UI changes. Return important findings to the author and re-review the fix.
- [ ] Use separate read-only Linux validation jobs outside the 40-minute regression job. The original run lasted 92m16s. Keep the approved 90-minute validation budget, measure each stage and use the existing T2–T3 timeout and reporting rules. Timeouts block delivery. Reuse identical checks only for the same SHA, command, environment and base.
- [ ] On Actions set `BASE` to the verified merge base with the integration target before push. Run `./script/verify targeted --base dd39ad879979d9c137e161bc693b89f9d3760412` for the original scope, then targeted against the actual integration fork and `./script/verify full --base "$BASE"` for workspace impact. Record exact selected packages, omissions, exit codes and summaries. Require each gate to PASS. Run the dedicated `cargo test -p db_client -p ai_workflow` and `cargo build --release -p wu` as in the current job.
- [ ] After explicit push authorization verify the actual dev SHA, successful job, uploaded Linux archive and extracted CLI startup. The current archive copies only `wu-editor`. Verify the companion `wu-workflow` from `script/bundle-linux` and plugin availability separately before claiming a usable Builder. Keep the Apple Silicon DMG under the existing platform delivery tasks. Neither a manually skipped test nor a green focused job closes the incident.

Planning review on 2026-12-14 — three independent source and log investigations, followed by a separate review against the same job. R3 now verifies generated property tests, R7 addresses platform-specific coverage and R8 separates the workspace budget. No implementation or CI rerun is recorded by this review.

### Recovery implementation record · 2026-12-14

The baseline is the failed job linked above. GitHub still reported dev at `0d7a5a24` during implementation. All entries below are local source changes on `ci/wu-pipeline`. No passing SHA, rerun URL, post-fix counts or artifact exists yet. Leave the acceptance boxes open until the corresponding checks run.

| Scope | Commits | Evidence and checks still needed |
| --- | --- | --- |
| R1–R2 | `ea02205e`, `75e46355`, `a93e5567` | Shared Ubuntu prerequisites and native linker scope address YouTube, two ComfyUI cases, two atlas tests and the nested WASI build. Reproduce on the base and failed revisions, then verify all six cases. |
| R3 | `0ca51484` | Isolated test dependencies for clock, component_preview, fuzzy and language_extension plus gpui_macros. Verify compilation, both examples and the negative and restored property cases. |
| R4–R6 | `47a2d6b9`, `d2e07c71`, `c5e7218e` | Three debugger fixtures, icon registration, Chinese catalog coverage and the credential path borrow. Require all five named runtime passes, Clippy and macOS evidence. |
| R7 verification | `bc0e1ecf`, `1cf13075`, `f4c1a53d` | Replaced the ignored settings example and covered missing, incomplete, mixed and contradictory summaries. All 270 baseline Rust result lines used the measured, filtered and timing suffixes. Confirm CLI and phased exit codes on Actions. |
| R7 remaining 63 packages | `67e48f0b` (6), `8c4b2f7e` (16), `522fa90d` (18), `daa4091a` (4), `a93825ba` (10), `5a36baad` (9) | Added or exposed portable regression cases. Retain native suites. A portable check cannot verify a native GPU, shell or browser. All 64 original SKIPs still need nonzero package results on Linux. |
| R8 | `f60a6aa9`, `ff3afcab` | Read-only branch jobs require 11 named runtime passes, two doctests, isolated package checks, the negative property and macOS credentials. A separate phased job uses the original base with stage limits and a summary. A 90-minute timeout can interrupt reporting. The exact CLI gates, integration base, dedicated tests, release build and artifact smoke checks remain outstanding. |

Independent static review identified prohibited blocking process calls, a child filter that could run zero tests, incomplete Cargo suffixes and aggregate checks that could miss named regressions. Follow-up commits `d67219b2`, `9845564` and `1361686` use the workspace asynchronous process API and check the child pass count. The verifier and workflow corrections are listed above. No exclusions or pass thresholds were relaxed. Remote execution requires the separate authorization in Global Constraints.

### Task 0 — Recover from the six-hour timeout

**Files:** crates/auto_update/Cargo.toml, crates/auto_update/src/auto_update.rs and only the files in the pinned formatter diff from job 150692726365.

- [x] Identify the RED evidence in run 48993349903. Formatting exited 1 and test_auto_update_downloads hung after a missing lock directory. The mock also expected an obsolete endpoint and schema.
- [x] Match each logged hunk against dd39ad87, normalize duplicate paths, preserve the masked MongoDB fixture and commit formatting separately (f879bc66).
- [x] Initialize test storage and lock parent, mock the current GitHub tag and assets, install the fake destination before resuming download and bound both state waits to 30 seconds (0f3d67f5).
- [ ] Track activity_indicator and assets separately. Both had test targets but ran zero tests in job 150692726365. Preserve PARTIAL for required suites with zero passing tests. Report coverage gaps before claiming a green full run.
- [ ] On Actions only, use a clean cache directory with rsync installed. Run cargo fmt --all -- --check and cargo test --locked -p auto_update. Require exit 0, observed download and restart assertions, and no lock errors. Verify a broken mock fails promptly in a disposable CI fixture.
- [ ] In T2 add a hanging fake Cargo child and a failed fmt fixture. Expect immediate failure with phase, package and elapsed time, no remaining child or later command, and an always-run summary. Limit each test package to 20 minutes in CI. Preserve local CLI aggregation.
- [ ] In T3 set validation to 90 minutes with 3/15/30 minutes for fmt/check/Clippy. In T4 set dev Linux and Mac build budgets to 45/60 minutes. Keep cleanup and reporting outside step timeouts. Record full workspace and warm push evidence before tuning budgets.

### Task 1 — Plan scope once and partition tests

**Files:** script/verify, docs/test_scope.py, docs/test_report.py, .github/workflows/ui-contract.yml.

**Interfaces:** `ci_plan(before: str, *, full: bool = False) -> dict`, `load_plan(path: Path) -> dict`, `phase_commands(plan: dict, phase: str) -> list[list[str]]`. Add `./script/verify ci-plan` reading BEFORE, accepting --full for nightly and tags, and writing RUNNER_TEMP/wu-plan.json. Keep existing commands intact.

- [x] Add test_forced_full for a valid unchanged base. Assert explicit full takes precedence, schedules workspace checks and every mandatory package once, and reports the selection reason. Keep the ordinary empty dev diff PARTIAL.
- [x] Add test_ci_base using the Git fixture from docs/test_workflow.py. Assert a valid ancestor selects targeted and empty, all-zero, malformed, missing and divergent before values select full with a recorded reason.
- [ ] Add test_plan_integrity and test_partition. Reject invalid JSON, wrong HEAD and unknown phases. Assert nested components, direct consumers, workspace triggers, harness-only changes, source-only scanner, unknown paths, empty diff and no-test targets match existing decisions. Count db_client and ai_workflow exactly once even as component owners.
- [ ] RED on Actions with docs.test_scope and docs.test_report must show missing plan behavior.
- [x] Extract shared command construction from verify, rust_checks and harness_checks. Persist SHA, revision, mode, reason, sorted Scope fields, component names from member manifests under components/, test-target flags and active phases. Preserve exclusions and CLI dry-run output. Add all modified and new workflow paths and script/ci-smoke to harness_path.
- [x] Emit boolean outputs for diff, scanner, catalog, workflow, harness, fmt, check, clippy, affected, components, db_client and ai_workflow. Reserve mandatory names first, partition remaining testable members by manifest location. Preserve individual locked test commands. Preserve full workspace check flags. Validate scope before adding mandatory tests so empty targeted work remains PARTIAL.
- [ ] GREEN on Actions must pass both modules and docs.test_workflow. Commit `Plan Wu verification phases from one scope`.

### Task 2 — Make execution observable and preserve failures

**Files:** script/verify, docs/scan_ui.py, docs/test_report.py.

**Interfaces:** `./script/verify ci-phase NAME` loads T1's plan. `./script/verify ci-summary` reads RUNNER_TEMP/wu-results.jsonl and step outcomes supplied through environment variables. `./script/verify ci-final` reads only explicit job results, status flags and download URLs. All summaries append to GITHUB_STEP_SUMMARY.

- [ ] Add test_phase_failure, test_incomplete_evidence and test_summary_escaping using the existing fake Cargo fixture. Assert wu_shell exit 17 yields FAIL 1, balanced groups and an error annotation. Assert missing tools, truncated or zero-pass suites and missing required records give PARTIAL 2. FAIL outranks PARTIAL. Cover ANSI, ignored tests, multiple suites, Markdown delimiters and workflow-command escapes.
- [ ] RED on Actions with docs.test_report must fail on absent phase and summary interfaces.
- [x] Extend run_check with an optional record sink. Stream output and append phase, package, status, exit code, elapsed milliseconds and observed passed/failed/ignored counts per finished command. Use null for unknown counts. Record interrupted work as incomplete. Keep current CLI behavior and handle scanner exit 2. Close groups in finally. For workspace diagnostics use confirmed package names or workspace with a log link.
- [x] Add progress markers around existing inventory, ownership, Storybook and token checks in docs/scan_ui.py. Execute the scanner once. Preserve generation and exit behavior.
- [x] Render Stage | Status | Duration | Details with SHA, run attempt, links and reasons. Compare required planned checks with completed records. Distinguish skipped downstream work, intentional omissions and incomplete results. A required missing record fails the gate. Preserve the initial failure if summary generation fails.
- [ ] GREEN on Actions must pass docs.test_report and docs.test_catalog. Commit `Report measured verification outcomes by phase`.

Local evidence for T1 and T2 uses a restricted PATH with Python, temporary Git repositories and mock Cargo only. The new tests first reproduced missing interfaces, incomplete summaries and failure precedence errors. The CI-only verification tasks remain open. Integration of ci-plan, ci-phase, ci-summary and ci-final into production jobs belongs to T3–T5.

### Task 3 — Wire validation and PR steps

**Files:** .github/workflows/build-linux.yml, .github/workflows/validate.yml, .github/workflows/ui-contract.yml, docs/test_workflow.py, script/verify.

**Interfaces:** `validate` exposes status and a job link. Dev builds require `needs.validate.result == 'success'` and status PASS. Manual builds use their separate event branch. Preserve manual and tag Linux functionality during extraction.

- [ ] Cover nightly in test_nightly_is_validation_only. Check the cron, isolated concurrency, schedule-only full mode, no artifact build, no publication, and an always-run summary on failure. Confirm dev and manual routes still match the event table.
- [ ] Replace brittle shell slicing in test_matrix with event fixtures and step assertions. Add test_validation_order and test_pr_read_only for fetch-depth 0, before propagation, ignored paths, cancellation groups, step conditions, credentials, pins and every selected Python module exactly once.
- [ ] RED on Actions with docs.test_workflow must show missing named steps.
- [ ] Extract .github/workflows/validate.yml with workflow_call inputs full (required boolean) and before (optional string). Export status and job URL. Call it from build-linux.yml with full false and event.before on dev push. Schedule the same entry at `17 19 * * *` UTC with full true and independent concurrency. Guard both platform jobs against schedule, including after PASS. Pass the event SHA to checkout. Keep write access and secrets out of validation.
- [ ] In validate install pinned Rust before planning. Run ci-plan, diff, selected scanner dependencies via GITHUB_PATH, scanner, catalog, workflow and remaining harness modules. Install Linux packages before compilation. Restore registry and target dependencies via Swatinem/rust-cache@v2. Keep the existing Linux flags local to Linux jobs.
- [ ] Wire each Rust phase from T1 as a named step using success and its plan flag. Add always-run test totals and ci-summary. Propagate nonzero results without continue-on-error. Provide inline fallback reporting on checkout failure.
- [ ] Keep all PRs on Python 3.12, pinned tree-sitter versions, rustup and read-only checkout. Name scanner, catalog and workflow regression steps separately. Include T1/T2 regressions in a separate named step. Cancel stale runs by PR number.
- [ ] GREEN on Actions must pass docs.test_workflow, docs.test_scope and docs.test_report. Inject the T2 failure in a disposable CI fixture. Confirm skipped builds and failing summary. Commit `Expose validation and UI contract steps in Actions`.

### Task 4 — Build and smoke-test both downloads

**Apple Silicon progress, 2026-12-15.** The dev entry gates parallel Linux and macOS jobs on validation. The CI branch also exercises the same read-only `.github/workflows/build-macos.yml` before promotion. The first cold build timed out compiling the separately distributed server. `WU_DMG_ONLY=1` now limits dev packaging to the app and disk image. Stable releases still build the server and symbols.

- [x] [Apple Silicon job 151925964864](https://github.com/EricNguyen1206/Artifactory/actions/runs/49354955659/job/151925964864) on `a4c17b78` verified the mounted DMG, bundle ID, arm64 editor, CLI and workflow helper, strict signature, editor help and SHA-256. The ad-hoc signed DMG has no Apple notarization. The host GUI and interactive migration remain unverified.
- [ ] Verify the complete branch run and resulting dev downloads. The first successful DMG job shared a run with Linux test failures during coordinator startup. Test fixtures now wait for a Ping/Ready exchange before submitting work.

**Files:** .github/workflows/build-linux.yml, .github/workflows/linux-artifact.yml, script/ci-linux-deps, script/ci-smoke, script/bundle-mac, script/verify, docs/test_workflow.py.

**Interfaces:** linux-artifact.yml accepts required workflow_call boolean `run_unit_tests` and returns `artifact_url` and `status`. The macOS job exposes the same outputs. `script/ci-smoke linux ARCHIVE` and `script/ci-smoke macos DMG` exit 0/1/2.

- [ ] Add test_platform_gates, test_dispatch_skip and test_smoke_cleanup. Assert failed or partial validation skips both builds, dev passes false for supplemental tests, dispatch defaults true unless skip_tests, Mac runs only for dev, and cleanup runs on timeout, bad signature and mount failure. Assert one failed platform retains the successful sibling URL.
- [ ] RED on Actions with docs.test_workflow must show missing platform contracts.
- [ ] Move Linux packaging into the reusable job. Keep ubuntu-24.04, existing packages, toolchain, mold and release overrides. Reuse the exact apt install list in both Linux jobs via a single script/ci-linux-deps, classified as harness input in script/verify. Run supplemental db_client and ai_workflow only when requested. Build release Wu, check ELF x86_64 and unresolved libraries, package wu-editor as artifactory-linux-x86_64.tar.gz.
- [ ] Start macos-15 alongside Linux after PASS. Install lld and pinned Rust. Require dev channel. Run script/bundle-mac aarch64-apple-darwin with no signing secrets. Verify target/aarch64-apple-darwin/release/Wu-aarch64.dmg, read-only mount, Wu Dev.app, me.farshed.Wu-Dev, arm64 and strict signature verification.
- [ ] In script/ci-smoke use isolated temporary data and a uniquely named text file. Require --help usage in 30 seconds and a matching visible window in 60 seconds. Use Xvfb, software graphics and xdotool on Linux and the macOS window list on Mac. Treat unavailable display access as PARTIAL. Terminate only spawned processes and detach owned mounts in finally. Test extracted or mounted binaries.
- [ ] Use separate rust-cache keys per role, OS, target, toolchain, lockfile and flags. Log free space and restore timing. Never cache dist or DMGs. Generate and verify SHA-256 sidecars. Upload one archive plus checksum per platform with missing files fatal and retention 14 days. Keep artifact name artifactory-linux-x86_64 and use wu-dev-macos-aarch64 for Mac. Handle same-attempt retries without overwriting sibling artifacts.
- [ ] Collect Cargo --timings on existing Linux release and macOS Wu compilation invocations without recompiling. Keep timestamped target/cargo-timings/*.html reports in separate per-platform diagnostic artifacts when available, including on failure. Exclude reports from releases. Compare individual crate durations, overlapping work and dependencies on the critical path separately from elapsed test commands. Confirm report names and contents on Actions.
- [ ] Add always-run summaries and a read-only final job with direct needs on all jobs. Pass only allowlisted fields to ci-final. Use Actions job timing metadata when available, otherwise unknown. Show successful links even on sibling failure. Require both dev artifacts for PASS.
- [ ] GREEN on Actions requires docs.test_workflow, real smoke logs and checksum evidence for both outputs. Commit `Build Linux and Apple Silicon downloads in parallel`.

### Task 5 — Serialize publication and preserve stable bundles

**Files:** .github/workflows/build-linux.yml, .github/workflows/release.yml, .github/workflows/publish-release.yml, docs/test_workflow.py.

**Interfaces:** publish-release.yml accepts workflow_call input `linux_only: boolean`. Only this publisher receives contents: write. Use concurrency group `publish-${{ github.ref }}` with cancellation disabled. Require v* tag ref and matching crates/wu/Cargo.toml version in both paths.

- [ ] Add test_release_routes and test_publish_collision with mocked release commands. Cover version and changelog mismatch, manual branch, manual tag with and without existing release, skipped platform, failed bundle, concurrent publication and disallowed assets.
- [ ] RED on Actions must show duplicate tag owners and missing guards.
- [ ] Move push tag ownership exclusively to release.yml. After prepare call validate.yml with full true on tag push. Require success and explicit PASS for all tag bundles, including linux-artifact.yml with run_unit_tests false. Preserve the manual selectors when tag validation is skipped by design. Test skipped, failed, partial and passing dependencies separately. Keep manual release platform selectors build-only. Preserve stable signing, notarization, translations and symbols. Restore appropriate Rust caches on stable runners without changing their profiles.
- [ ] Call publish-release.yml after all required tag jobs succeed. Preserve release body generation for full publication. Download only expected platform assets, remote servers and checksums. Exclude dSYM, plans and reports. Preserve Linux-only manual tag create/update without rewriting notes or deleting other files. Limit elevated caller permissions to publisher call sites. Use read-only final summaries on both routes.
- [ ] GREEN on Actions requires all routing fixtures with no live writes. Record real tag evidence only when separately authorized. Commit `Unify guarded release publication`.

### Task 6 — Verify coverage and measure the critical path

**Files:** docs/README.md, docs/plans/2026-12-13-ci-pipeline.md, docs/test_workflow.py, script/verify, .github/workflows/build-linux.yml and .github/workflows/linux-artifact.yml.

**Interfaces:** record run URL, attempt, SHA, runner, workload, cache state, queue, time to first failure, time to both downloads, total runner minutes, disk and count evidence. Use existing compare mode with host, profile, workload, units and samples.

- [ ] Add test_rerun_summary for successful prior-attempt Linux and retried Mac. RED on Actions must detect attribution to the wrong attempt or missing links. Export artifact ID and producing attempt alongside each URL, pass them to ci-final and require GREEN.
- [ ] On authorized CI run all docs/test_*.py modules and the final targeted verifier against the actual integration base. Reuse matching phased evidence where available. Check nightly-only validation, tag SHA selection, blocked release on PARTIAL, full fallback, workflow-only, mixed, components, ignored push, mandatory tests, manual skip and tag fixtures. Compare selected commands and omissions with the original verifier. Record actual counts and gaps.
- [ ] Exercise a failing test, missing report and single-platform retry on CI. Confirm no publication, accurate annotations, readable summaries and no rebuild of a successful sibling. Confirm a real green dev push and a read-only PR.
- [ ] Compare at least three matched samples per revision, workload and cache state with `./script/verify compare before.json after.json` on Actions. Separate cold migration, warm small edits and tags. Review cache save/restore cost, duplicate dependency builds and peak disk. Report unknowns and avoid speedup claims without comparable evidence.
- [ ] Update docs/README.md for observed behavior only. Review the scoped diff, record outstanding risks and keep unchecked items active. Commit `Document verified Wu CI behavior and measurements`. Leave T11/T12 and all archival decisions separate.
