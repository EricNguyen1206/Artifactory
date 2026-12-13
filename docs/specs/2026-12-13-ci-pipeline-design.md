# Wu CI and release design

Approved for implementation, including Phase 0 and two-tier CI, 2026-12-13. Remote writes and integration require separate authorization.

## Intent and evidence

Every eligible dev push should deliver a Linux x86_64 archive and an Apple Silicon DMG for the same commit after successful validation. Developers should see the first failure, affected package, elapsed time and remaining work directly in Actions. Measure time to both usable downloads, time to first failure and total runner minutes separately.

[Run 48693442667](https://github.com/EricNguyen1206/Artifactory/actions/runs/48693442667) took 34m15s before the new verification step, including 24m56s building Wu. [Run 48993349903](https://github.com/EricNguyen1206/Artifactory/actions/runs/48993349903) spent over 141 minutes inside verification alone. The migration changed workspace manifests and the lockfile, which widens targeted checks. Neither sample establishes a warm-cache baseline for the proposed pipeline.

## Phase 0 and time limits

The completed run was cancelled at six hours. Formatting failed 127 seconds into the job. The auto_update test executable started at 16:00:45 UTC and test_auto_update_downloads remained pending until cancellation at 21:45:45. The missing lock directory was observed twice. The obsolete HTTP response fixture was identified in source. Keep updater behavior unchanged, initialize the lock directory and test database, mock the GitHub releases response and bound both waits to 30 seconds. Report the observed state on failure. Keep the formatting-only change separate. The 58 rustfmt paths resolve to 55 distinct files.

Option B retains coverage and fixes the underlying test alongside CI. A timeout-only hotfix would still fail on a clean runner. The approved two-tier policy keeps existing dev fallback checks and adds complete validation for nightly and release pushes. Start with a 90-minute validation budget, 3 minutes for formatting, 15 for check, 30 for Clippy, 20 per test package including compilation, 45 for Linux dev build and 60 for Apple Silicon dev build. End the offending process group, report elapsed time and package, and fail before starting the next package. Reserve time for reporting and distinguish runner cancellation from test failure. Tune from measured evidence. Do not reduce stable bundle budgets without data.

## Approaches

The user chose artifacts on every eligible push and Apple Silicon only for development. Manual-only and selective builds would save minutes but leave some commits without downloads. Keep Intel in official releases. Universal development bundles add a second compile.

Proposed scheduling after review of runner costs and failure behavior:

- Serial verification and Linux build maximize reuse but put every test on the build path. A runner per package repeats setup and dependency compilation.
- Run validation and tests on one Linux runner, then launch Linux and macOS builds in parallel. This delays builds until tests pass but avoids a third concurrent runner, transmitting scope, duplicate test setup and unverified downloads. Prefer this split for the first measurement. Consider overlapping tests with builds only if measured savings justify the extra compilation and a separate artifact gate.
- Reusing dev binaries for stable releases would change channel, flags, signing and bundle contents. Defer promotion across runs. Reuse successful jobs within a run.

## Two-tier verification

| Event | Validation at the event SHA | Deliverables |
| --- | --- | --- |
| Eligible dev push | Affected owners and direct consumers plus mandatory suites. Widen to full on workspace changes or unreliable base. | Linux x86_64 and macOS Apple Silicon after PASS |
| Nightly on dev | Full workspace, including UI contract, harness, fmt, check, Clippy and tests | Summary and diagnostics only |
| Push of v* | Version and changelog, then the same full validation on the tag commit | Existing platform bundles and Linux archive, then publication |
| PR | Read-only UI contract and regression suites | Summary only |
| Manual | Preserve the explicit dispatch behavior below | Selected artifacts and the existing manual tag exception |

Use one reusable validation workflow. Nightly runs at 19:17 UTC (02:17 Vietnam the following day) with separate concurrency, read access and no signing secrets. Verify the checked-out event SHA even if dev moves while the run queues. Do not treat a targeted success as evidence of full coverage. Initially run every night. Defer skipping identical revisions until successful full validation can be proven for the exact SHA and workflow revision.

For lockfile changes keep full fallback while reliable dependency impact is unavailable. A wrong narrow selection would hide regressions. Measure before batching Cargo invocations or removing cargo check. Run each mandatory package once across verification and packaging. Keep zero-pass required suites PARTIAL and collect evidence on clean runners before enabling a blocking release gate. A failing nightly does not cancel dev, and release must independently validate its own SHA.

## Events and jobs

Keep build-linux.yml as the dev and manual entry. Preserve dev push exclusions for docs/** and .agents/**, full checkout, cancellation of superseded runs on the same branch and separate concurrency groups for PRs, manual runs and tags. Never cancel publication due to a dev push. Keep linux-arm-crash-test.yml manual and independent.

1. Linux validation sets up the pinned toolchain before metadata, resolves the base, plans once, checks the diff and runs selected UI and harness steps. Install system dependencies and restore Cargo cache before Rust compilation. Expose Formatting, Cargo check and Clippy as separate steps. Stop at a failed phase. A Clippy failure skips all downstream builds and packages.
2. Run tests and test summary in the same validation job. Keep the plan and dependencies on that runner. Only PASS unlocks both platform jobs. Give each its own cache and rerun boundary. Do not transfer target directories. Measure any duplicate compilation between Linux validation and release build.
3. Each build validates its output, archives it, computes SHA-256 and uploads the archive and checksum once for 14 days. Link each successful download with its SHA and platform even if its sibling fails. Mark the run successful only after both uploads succeed. Never publish dev downloads as releases.
4. A final summary job depends directly on all preceding jobs with `if: always()`. Give it no publishing credentials. Also finish each long job with an always-run local summary. Runner loss or hard cancellation can prevent local reporting.

Manual Linux dispatch retains its existing scope, including `skip_tests` for db_client and ai_workflow only. Keep manual macOS and platform choices in release.yml. PRs always run ui-contract.yml read-only, without credentials persisted, path filters or release secrets. Name the scanner and both regression steps. Keep Python 3.12, pinned tree-sitter dependencies and the pinned Rust toolchain.

## Verification contract

Keep script/verify as the single source of selection, command construction, result parsing and status precedence. Preserve quick, targeted, harness, ui, full, compare, --base and --dry-run. CI writes one data-only JSON plan under RUNNER_TEMP with commit, base, mode, changed paths, owners, direct consumers, workspace triggers, unknown paths, test targets and selected phases. Export only small flags and identifiers via GITHUB_OUTPUT. Validate the plan on load, reconstruct commands from known phase names and pass arguments without shell evaluation. Missing or mismatched plans block dependent work.

For dev use targeted only for a nonzero 40-hex before SHA that is an ancestor of HEAD. Otherwise select full with an explicit reason. Preserve workspace expansion, diff checks, archive exclusions, harness-only and source-only scanner selection. Classify all touched CI workflow paths as harness inputs. Unknown scope and empty targeted selections retain existing blocking semantics. Run docs/scan_ui.py --check once for catalog, tokens, Storybook and ownership. Report its subchecks in logs. Split catalog and workflow tests into named steps, then run all remaining selected docs/test_*.py modules exactly once. Persist the scanner environment across steps.

Keep ./script/clippy and its release, all-targets, all-features and deny-warnings behavior. Retain per-package selection and workspace-wide fmt/check/Clippy for full scope. Preserve locked tests per selected testable package including component owners and consumers. Partition tests into affected packages, component regressions, db_client and ai_workflow with deterministic precedence for the two mandatory packages. On dev include each mandatory package once even outside scope. Full tag verification includes the mandatory packages. Preserve the manual test policy. No new package matrix or feature unification across tests.

## Outputs and release ownership

Linux keeps ubuntu-24.04, mold, existing release overrides, target/release/wu and artifactory-linux-x86_64.tar.gz containing executable wu-editor. Scope Linux flags to Linux jobs. Verify architecture, dependencies and extracted executable. macOS uses macos-15, lld and script/bundle-mac aarch64-apple-darwin in dev channel. Keep Wu-aarch64.dmg containing Wu Dev.app. Use ad-hoc signing without release secrets. Verify DMG integrity, mount read-only, check bundle identity me.farshed.Wu-Dev, arm64 executable and signature, then detach reliably. Record CI startup smoke evidence on both platforms separately from archive checks. Gatekeeper may prompt or block downloaded ad-hoc builds. No claim of notarization or interactive native acceptance.

For v* pushes make release.yml the sole publisher. Reuse the Linux artifact job via workflow_call in the same run alongside existing stable platform bundles. Preserve the distinct dev-channel single binary and stable Linux distribution, both Mac architectures, Windows, ARM, remote servers, translation checks and symbol exclusions. Require version, changelog and full validation PASS before expensive tag builds. Disable supplemental Linux unit tests on this route because full validation ran them. Publish only after required jobs pass, with contents: write confined to publication. Restrict downloads to release assets and exclude plans and reports. Keep release.yml dispatch build-only. For manual build-linux.yml dispatch on a v* tag preserve Linux asset publication via the same guarded publishing logic, validate version and serialize against tag publication. Keep manual branch runs artifact-only. Never create a tag for verification.

Manual tag dispatch retains the existing create-or-update behavior for the Linux asset as an explicit exception to the multiplatform push gate. Use the same release owner and tag lock. The manual path must preserve existing assets and release notes. Show Linux-only scope prominently. The alternative of requiring an existing release would change dispatch behavior.

## Evidence and performance

On CI, run the extracted Linux executable and the mounted DMG executable with --help and a 30-second timeout. Require exit zero and Wu usage output. The version flag is disabled. This checks loading and CLI startup only. For GUI readiness open a unique temporary text file with isolated user data, require a visible window for that file within 60 seconds on Xvfb with software graphics or a macOS GUI session, and clean up processes and mounts on all exits. Report unsupported display infrastructure as PARTIAL and investigate on CI. Keep interactive migration acceptance separate.

Use real named steps and package log groups, close groups on errors and annotate the failing phase, package and exit code immediately. For workspace commands use the compiler diagnostic when identifiable, otherwise report workspace with a log link. Escape untrusted names in commands and Markdown. Record elapsed monotonic time and observed counts per command in structured results. Use job and step timings from Actions for setup and external actions when available. Report unavailable values as unknown. Do not infer counts from selected packages or count ignored tests as passed.

Write Stage | Status | Duration | Details to GITHUB_STEP_SUMMARY with package, measured counts, reason and job/log link. PASS requires successful required checks, FAIL takes precedence over PARTIAL, and both block delivery. Preserve verifier exit codes 0/1/2. Required tests with zero passing cases, blocked tools and missing required evidence are PARTIAL. Distinguish intentional SKIPPED, no test target and upstream failure from incomplete execution. Preserve failures even if reporting fails. Fall back to needs results when step records are unavailable. Include attempt and SHA for reruns.

Use rust-cache for registry and compatible target dependencies by OS, target, toolchain, lockfile, profile and flags. Keep incompatible caches apart. Record restore/save cost, cache hits and free disk before and after heavy phases. Avoid caching packaged outputs. Preserve stable optimization settings. Compare at least three comparable CI runs per workload and cache state using medians, recording runner class, queue time, elapsed time, disk and duplicated compilation. Treat cold migration, small warm edits and tags separately. Retain changes that reduce measured time without lost coverage or unacceptable runner cost.

## Acceptance

- Scheduled validation runs independently of dev, produces no installable artifacts and has no publication access. A failed or partial full tag check blocks every bundle and publisher.
- Actions exercises targeted, fallback, workspace-wide, UI-only, mixed, ignored push, PR, manual skip and tag routing with fixtures and authorized runs. Regression tests cover CLI compatibility, plan integrity, deduplication and result precedence.
- An injected wu_shell Clippy failure identifies the package, skips builds and packaging and leaves a readable failing summary. A failing test prevents verified downloads. A missing report cannot turn a run green. A failed platform rerun preserves the other successful build.
- A green eligible dev run provides both verified downloads, checksums and CI startup evidence. Release checks prove version mismatch blocks publication and only eligible refs can publish. Use fixtures for publication until an authorized real tag exists.
- All builds, tests and smoke checks run exclusively on GitHub Actions. No local execution, automatic push, merge or archival. Keep migration tasks T11/T12 open pending their own CI and native evidence.
