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
