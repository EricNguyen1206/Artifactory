# Wu Domain UI and Atomic Components Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Align docs/DESIGN.md, native components/ and docs/storybook.html on Material UI roles, Atomic Design levels, domain ownership, tokens and observable states.

**Architecture:** Keep feature-local UI with its domain and organize shared controls by composition. Derive Storybook metadata from Rust source and the reviewed rules in docs/DESIGN.md. Keep flat imports, stable identities and existing package boundaries wherever possible.

**Tech Stack:** Pinned Rust, Cargo workspace, GPUI, Python 3.10+, tree-sitter, Storybook and Wu verification scripts.

**Spec:** docs/specs/2026-12-12-atomic-components-design.md

## Global Constraints

- The user stopped local builds after T10. Run all further Rust compilation, application builds, tests and Clippy on GitHub Actions. Local work is limited to source edits and lightweight static checks. This overrides local commands throughout this plan. Do not automatically push, deploy or publish. Record CI results only once available.

- Use snake_case files and PascalCase types. Preserve Wu styling, constructor semantics, keyboard behavior, accessibility and visual output.
- No React dependency, redesign, new screens or placeholder layouts. Website UI is out of scope.
- No new page-to-page dependencies. Keep runtime identifiers, action namespaces, settings keys, persistence formats and registration order stable.
- Keep ui and ui::prelude flat. No permanent Rust aliases. Add a service package only for a demonstrated cycle or independent consumer.
- Follow docs/README.md and docs/DESIGN.md. Exclude both archive directories from discovery. Use ./script/clippy. Never accept visual baselines automatically.

- Keep domain vocabulary in docs/DOMAIN.md. Keep rules in docs/DESIGN.md and source identities in Rust. Never hand-edit generated Storybook data.
- Keep the chosen subagent-driven workflow. T1 and T2 evidence stands. T3–5 are new tooling and documentation tasks. Obtain T1 prototype approval or waiver before T6 native edits. Previous tasks 3–9 are now T6–12.

## Review Focus

1. Native and React ChatView must link to their own implementations, even after a move (T3–4).
2. A private control keeps its domain and composition level when a role resembles a generic control (T3, T9–10).
3. Stale offline values or a failed live token fetch must never look current (T5).
4. Old Preview IDs must restore after renames. Unknown IDs must fall back safely (T6–8).
5. Missing examples, invalid references and forbidden dependencies must fail verification even if the inventory is fresh (T4, T10–12).

---

## File map and repeatable checks

Extend docs/scan_ui.py, docs/storybook.html and the existing Python tests. Keep the four-field inventory for source discovery. Add generated JSON blocks ui-contract and ui-tokens to the same HTML file. Update docs/DESIGN.md in the implementation batches that change the rules. Do not add a parallel hand-maintained catalog.

Use the following review examples throughout the migration. The owner is independent of the role. Before T8 the first four symbols keep their current Rust spelling.

| Current → canonical | Role | Level | Domain | Example check |
| --- | --- | --- | --- | --- |
| Label → Typography | Typography | Atoms | shared | Enlarged text and truncation |
| CountBadge → Badge | Badge | Atoms | shared | 0, 99, 100 and 99+ display cap |
| Facepile → AvatarGroup | AvatarGroup | Molecules | shared | Arbitrary children and overlap order |
| TabBar → Tabs | Tabs | Molecules | shared | Pinned tabs and keyboard focus |
| ModelPicker | Autocomplete | Organisms | agent_chat | Empty results and Escape |
| AgentPanel | Wu-specific | Pages | agent_chat | Retry and cancellation |
| Workspace | Wu-specific | Pages | workspace | Reopen split panes |



Use the spec table for all 41 shared modules. Move crates/ui/src/* to components/*, then replace components/components.rs and its module directory with atoms.rs, molecules.rs, organisms.rs and their sibling directories. Keep utilities and traits in their existing modules. Preserve the internal src/ layout of every other moved package.

The T1 gallery baseline identifies 62 native crate owners. The source review also identified the `project_symbols` picker as a production UI owner. For each package P below, the source is crates/P/ and the destination is the listed directory plus /P/. Each row defines destinations, not build order.

| Task | Destination | Packages |
| --- | --- | --- |
| 4 | components | theme |
| 6 | components/pages | agent_chat |

### T10 package checklist

Checks in this list confirm source relocation only. The moves were grouped into two batches in direct dependency order for the enabled normal edges reported by T1 Cargo metadata.

- [x] markdown → components/organisms/markdown/
- [x] ui_input → components/molecules/ui_input/
- [x] workspace → components/pages/workspace/
- [x] breadcrumbs → components/molecules/breadcrumbs/
- [x] notifications → components/organisms/notifications/
- [x] panel → components/templates/panel/
- [x] picker → components/organisms/picker/
- [x] platform_title_bar → components/templates/platform_title_bar/
- [x] remote_connection → components/pages/remote_connection/
- [x] svg_preview → components/pages/svg_preview/
- [x] ui_prompt → components/organisms/ui_prompt/
- [x] command_palette → components/pages/command_palette/
- [x] component_preview → components/pages/component_preview/
- [x] dev_container → components/pages/dev_container/
- [x] editor → components/pages/editor/
- [x] onboarding → components/pages/onboarding/
- [x] open_path_prompt → components/pages/open_path_prompt/
- [x] settings_profile_selector → components/pages/settings_profile_selector/
- [x] theme_selector → components/pages/theme_selector/
- [x] activity_indicator → components/molecules/activity_indicator/
- [x] call_hierarchy → components/pages/call_hierarchy/
- [x] db_client → components/pages/db_client/
- [x] debugger_tools → components/pages/debugger_tools/
- [x] diagnostics → components/pages/diagnostics/
- [x] encoding_selector → components/pages/encoding_selector/
- [x] extensions_ui → components/pages/extensions_ui/
- [x] git_ui_core → components/organisms/git_ui_core/
- [x] go_to_line → components/pages/go_to_line/
- [x] image_viewer → components/pages/image_viewer/
- [x] inspector_ui → components/pages/inspector_ui/
- [x] language_onboarding → components/pages/language_onboarding/
- [x] language_selector → components/pages/language_selector/
- [x] language_tools → components/pages/language_tools/
- [x] line_ending_selector → components/pages/line_ending_selector/
- [x] lsp_command_selector → components/pages/lsp_command_selector/
- [x] markdown_preview → components/pages/markdown_preview/
- [x] picker_preview → components/pages/picker_preview/
- [x] project_symbols → components/pages/project_symbols/
- [x] recent_projects → components/pages/recent_projects/
- [x] snippets_ui → components/pages/snippets_ui/
- [x] tab_switcher → components/pages/tab_switcher/
- [x] tabular_data_preview → components/pages/tabular_data_preview/
- [x] tasks_ui → components/pages/tasks_ui/
- [x] terminal_view → components/pages/terminal_view/
- [x] toolchain_selector → components/pages/toolchain_selector/
- [x] ai_workflow → components/pages/ai_workflow/
- [x] auto_update_ui → components/pages/auto_update_ui/
- [x] file_finder → components/pages/file_finder/
- [x] git_ui → components/pages/git_ui/
- [x] lsp_locations → components/pages/lsp_locations/
- [x] outline → components/pages/outline/
- [x] project_panel → components/pages/project_panel/
- [x] search → components/pages/search/
- [x] title_bar → components/templates/title_bar/
- [x] debugger_ui → components/pages/debugger_ui/
- [x] keymap_editor → components/pages/keymap_editor/
- [x] outline_panel → components/pages/outline_panel/
- [x] settings_ui → components/pages/settings_ui/

T11 handles wu. Keep gpui and component runtime/registry code under crates/. Classify ComponentExample and ComponentExampleGroup as preview infrastructure. Keep `crates/auto_update_helper/src/dialog.rs` with the standalone Windows updater binary. The dialog uses its own Win32 message loop and progress controls. Keep platform backends with their current owners.

**Move cycle** — repeat for each package, using the package checkboxes above. Use the package name from Cargo metadata as P. Start each cycle from the preceding green commit.

1. Assert the target path with `test -f "$DEST/Cargo.toml"` (fails before move). Capture `cargo tree --locked -i "$P"` and existing package tests.
2. Use git mv. Update root Cargo.toml members, workspace dependencies, relative paths in consumers, includes, assets, build scripts, CI and current guide links in the same change. Check package-relative paths against the new depth. Preserve package names, features and entry points.
3. Run `cargo metadata --locked --offline --no-deps --format-version 1`. Require the expected manifest, unchanged consumer names and no unexplained package delta. Recheck the target path. Update affected policy references, examples, docs/design.mdx and current guide links. Refresh with `python3 docs/scan_ui.py` then require `python3 docs/scan_ui.py --check` exit 0.
4. Run `cargo fmt -p "$P" -- --check`, `cargo check --locked -p "$P"`, `cargo test --locked -p "$P"`, `./script/clippy -p "$P"` and check each direct consumer with cargo check --locked -p. Require exit 0 and compare test counts.
5. Review the staged diff with rename detection. Record test counts, change in production Rust lines across both roots and package count, explaining any growth. Commit only reviewed paths with `git commit -m "Move $P to $DEST" -- "${paths[@]}"` after staging that explicit path list. Stop on regression and repair the current batch before continuing.

### Task 1 — Establish a migration baseline

**Files and interfaces** — docs/scan_ui.py inventory() returns [symbol, path, line, kind] rows. Use docs/storybook.html, Cargo.toml and this plan. Keep raw evidence outside Git.

- [x] Record BASE as the actual integration fork commit. Run `python3 docs/scan_ui.py --check` with docs/DESIGN.md dependencies. Resolve stale rows before counting. BASE is `4e21b1a02c74712e9bf987d7101f71b0d499d83a`, the merge base with `origin/dev` when the plan branch forked. The scanner passed with 793 entries in 297 files, including 752 native rows in 62 crate owners.
- [x] Check the package order against enabled dependencies and adjust the checklist for newly discovered owners. Locked Cargo metadata contains 180 workspace members and matches every native owner. `project_symbols` joins T10 after `picker_preview`. Its PickerDelegate renders rows through an associated type. The per-symbol mappings, source references, supplemental source review and script/workflow paths are recorded in the ignored T1 workspace.
- [x] Capture current component IDs and preview names via component::components().components() after registration. A separate local probe linked all eight registering packages. Its 54 runtime ID/name pairs matched the source inventory exactly. The Wu dev binary built with the macOS system linker and gpui_platform/runtime_shaders because the configured Homebrew linker and Xcode metal command were unavailable.
- [ ] Save baseline screenshots, keyboard, failure and cancellation results and production line counts using the same set of tracked non-test Rust paths before and after each batch.
  - The macOS visual runner saved five current images to the ignored T1 workspace. All five comparison groups failed on absent reviewed PNGs, preventing the remaining three captures. No images were promoted to baselines.
  - On macOS arm64 the local build and tests used `RUSTFLAGS="-C symbol-mangling-version=v0 --cfg tokio_unstable"`. The command `cargo test --locked -p agent_chat -p gpui_platform --features gpui_platform/runtime_shaders --lib` passed 151 agent_chat tests, including retry and stopping the queue after failure. All three gpui_platform tests were ignored. These results cover logic only. Keyboard and visible recovery still need native review.
  - Source evidence contains 54 candidate registrations and unique IDs, including `TabBar` and `ui::components::label::label::Label`. Full application restoration and native interaction evidence remain open. The baseline excludes dedicated test and benchmark sources and contains 959,298 physical lines across 1,134 tracked production Rust paths under `crates/` and `components/`. Carry those paths forward through moves and account for splits and new files separately.
- [x] Record the prototype decision before native edits. The user approved the revised plan and waived prototype review for this behavior-preserving refactor. The interactive examples remain in docs/specs/2026-12-12-atomic-components.html.
  - Chrome passed the prototype and offline and live Storybook checks at 375 and 1280 px. Preview restoration uses the original literal `TabBar` and the full stored `CountBadge` and `Label` IDs. Chrome verified all three IDs and the unknown-ID fallback at both widths. The harness passed 54 tests. Reviewed native fixtures were unavailable.
- [x] Commit the checklist and any prototype by path with message “Record UI migration baseline”.

### Task 2 — Teach tooling about both roots

**Files and interfaces** — script/verify affected(paths: set[str], metadata: dict) returns (owners, consumers). Keep docs/scan_ui.py entries(path), inventory() and review_exports(catalog) row format unchanged. Test in docs/test_scope.py, docs/test_catalog.py and docs/test_report.py.

- [x] Add test_nested_page_owner with metadata for components/Cargo.toml (ui), components/pages/agent_chat/Cargo.toml and crates/wu/Cargo.toml pointing to agent_chat. Assert `affected({"components/pages/agent_chat/src/chat_view.rs"}, metadata) == ({"agent_chat"}, {"wu"})`. In test_components_scan assert a components-only Rust diff schedules docs/scan_ui.py --check.
- [x] Add test_atomic_inventory with the existing demo fixture plus components/atoms/demo.rs defining Render for NewDemo. Assert both names occur once, an omitted export warns and a symlink is rejected.
- [x] Run `python3 -m unittest docs.test_scope docs.test_catalog docs.test_report`. Expect scanner and scheduling failures. Existing nearest-manifest selection should pass.
- [x] Add components to the scanner Git pathspec and verify scan trigger. Cover both transitional and final export files, shared layout functions and checked paths. Reuse nearest-manifest selection.
- [x] Repeat the tests with parser dependencies installed. Require green with no skipped new tests. Commit “Scan and verify nested component packages”.

T2 evidence (79d43fe2). The focused suite had seven failing subtests before the change and passed all 28 tests after it. Targeted verification against 4e21b1a0 passed all 57 harness tests with zero ignored and the 793-row catalog check. The current diff selected documentation and harness checks only. Nested Cargo owners were exercised by fixtures. Independent review passed for scope and code quality.

### Task 3 — Define ownership and generate the component contract

**Files and interfaces** — docs/DESIGN.md, docs/scan_ui.py, docs/storybook.html, docs/test_catalog.py and docs/test_report.py. Keep inventory() rows [symbol, path, line, kind]. Add `build_contract(rows: list[list], design: str, metadata: dict) -> list[dict]`. Each record carries path, symbol, kind, owner, domain, level, role, aliases and story. Join on (path, symbol, kind). Resolve owner from the nearest Cargo.toml package name. Line numbers belong only to source links. Exclude helpers from the join.

- [x] Add test_contract_identity and test_contract_rejects_invalid_policy to CatalogTests. Use both ChatView paths from T1, ModelPicker and a moved Badge fixture. Assert `len(chat_views) == 2`, `{r["domain"] for r in chat_views} == {"agent_chat", "web"}`, and `(picker["owner"], picker["level"], picker["role"]) == ("agent_chat", "Organisms", "Autocomplete")`. Assert ValueError for missing, ambiguous and duplicate targets, unknown levels and mismatched owners.
- [x] Run `python3 -m unittest docs.test_catalog docs.test_report`. Expect missing build_contract. Extend temporary repositories with the required design, manifests and HTML markers.
- [x] Replace the heuristic guidance in docs/DESIGN.md with the five composition definitions, reuse rule, domain glossary link, state expectations and two bounded Markdown tables. Use markers `<!-- ui-owners:start -->` and `<!-- ui-owners:end -->`, with the same convention for ui-rules. Columns are package/domain/scope and owner/module/symbol/kind/level/role/aliases/story. Use paths relative to the owning manifest for module, with * for any module. Split aliases on commas and use a dash for none.
- [x] List domain overrides and page roots in the owner table, using columns package/domain/scope with scope shared, page or framework. Declare every application package in scope. Group git_ui and git_ui_core under git, ai_workflow under workflow, db_client under database, agent_chat under agent_chat, and workspace and the shell under workspace. Use package names as the domain value for other features. Shared primitives use shared, framework rows use framework and React uses web. Keep previously shared packages with domain behavior under their explicit domain even when stored in organisms/.
- [x] Implement build_contract using checked_path and one `cargo metadata --locked --offline --no-deps --format-version 1` result per scan. Inject fixture metadata in isolated tests. Infer shared levels from atomic directories. Default private views to Organisms only when they own a feature region. Specify a module default in the rule table with symbol * for uniform groups, and an exact selector for page roots and any exceptions. Exact selectors take precedence over module defaults. Keep unmatched entries unclassified. Seed the review examples above, migrate approved Material UI aliases from parts and retain specialized names. For unmigrated packages show unclassified records in the index and report their counts. Require complete classifications for each moved package, with the temporary components/components/ tree remaining transitional through T7. Reject conflicting shared level and path.
- [x] Generate ui-contract alongside inventory using the existing JSON escaping. Check both blocks without writing on --check. Test stale metadata with unchanged source rows, a line-only move and a repeated generation with zero byte changes. Run the focused suite, refresh and run `python3 docs/scan_ui.py --check`. Require clean results. Commit “Define domain and component ownership for Wu”.

T3 evidence (1ac2df88). All 26 catalog and report tests passed. 385 records classified. Reordering declarations leaves the metadata stable. Nested packages preserve private levels. Chrome verified helper scope across four layouts. Independent review passed after correction.

### Task 4 — Bind Storybook examples to the contract

**Files and interfaces** — docs/storybook.html, docs/scan_ui.py, docs/test_catalog.py, script/verify_ui.py and docs/test_visual.py. Read T3 records. Use `sample(storyId, template)` with an HTMLTemplateElement for reviewed native examples, keyed by a stable string such as shared.badge or agent_chat.model_picker. Group related examples only when domain and level agree.

- [x] Add test_story_bindings. Assert missing and duplicate sample IDs, an orphaned story and a native story targeting only web records fail --check. Add browser assertions in preview(page, url) for distinct native/web ChatView links, model picker search by Autocomplete, exact domain and level filters, and clearing all filters. Run focused tests and the browser check. Expect failures from silent sample omission and absent filters.
- [x] Replace native alias(), atomic(), path-based scope guesses and name-only sample matching with T3 data. Render role and actual symbol separately. Display owner, domain, level, kind and source link. Search former names, role, symbol and domain. Keep web examples scoped to web, helpers in their separate filter and all existing Vietnamese controls usable by keyboard.
- [x] Bind explicit story IDs to static HTML example templates using data-story attributes. Use only trusted local templates for markup. Render metadata via textContent. Validate references in docs/scan_ui.py with the standard HTML parser. Use `native(<Preview ID or action>) <reason>` for native-only cases. Require a story or this evidence for every public shared control family and domain entry screen. Cover the review examples, keeping actual Rust names until T8. Report remaining coverage by domain.
- [x] Verify `python3 -m unittest docs.test_catalog docs.test_visual` and `python3 -c 'from pathlib import Path; from script.verify_ui import browser; assert browser(Path.cwd()) == "PASS"'`. Require both widths and both sources, including no horizontal overflow. Commit “Connect Storybook examples to their actual owners”.

T4 evidence (9ccbb07b). Review passed after shared scope, domain and template fixes. 25 tests passed. Chrome passed both widths and sources. 158 stories cover 189 records including all 118 shared records and 51 native pages.

### Task 5 — Keep design tokens and checks reproducible

**Files and interfaces** — docs/scan_ui.py, docs/storybook.html, docs/DESIGN.md, docs/test_catalog.py, docs/test_visual.py, script/verify_ui.py and new .github/workflows/ui-contract.yml. Implement `token_snapshot(theme: dict, spacing: str, typography: str) -> dict` returning themes, spacing and sizes in the shapes consumed by render().

- [x] Add test_token_snapshot and test_stale_contract. Assert the Base8 row equals [4,8,10], the four sizes equal {"Large":16,"Default":14,"Small":12,"XSmall":10} at baseline, and each displayed palette key equals the source value for Wu Dark, Wu Dark Translucent and Wu Light. Change one fixture color, remove a size and tamper with a generated value separately. Expect stale exit 1 or invalid-input exit 2 with the offending source named. Run the T4 focused command to see red.
- [x] Generate ui-tokens from assets/themes/wu/wu.json and the active ui styles/spacing.rs and styles/typography.rs. Replace hand-copied offline arrays. Preserve live fetches and compare the displayed subset for both modes. Update token links and the Base8 example in docs/DESIGN.md. Use separate checked markers for ui-tokens and ui-contract, preserve all surrounding handwritten HTML, and update the catalog and report fixtures for both blocks. Ensure --check detects a conflicting documented Base8 row. Regenerate twice and require byte-identical output.
- [x] In script/verify_ui.py simulate one failed token request and assert the visible fallback label and unchanged offline values. Verify compact, comfortable and enlarged text, all three themes and a successful reload. Repeat T4 checks and require green.
- [x] Add a read-only pull_request workflow running `python3 docs/scan_ui.py --check` and focused catalog tests on Python 3.12 with the pinned parser versions from docs/DESIGN.md. Run on every pull request, including docs-only changes skipped by the Linux build. Use the pinned Rust toolchain for metadata and contents: read permission. Keep existing Linux release triggers. Add a workflow assertion in docs/test_workflow.py. Run `./script/verify harness` and require PASS. Commit “Verify Storybook tokens and component metadata on pull requests”.

T5 evidence (2c7063d7). 72 harness tests passed, plus Chrome offline, HTTP fallback and live modes at 375 and 1280 px. Review passed after validating exact JSON markers, token order and the 12 displayed swatches. The read-only pull request workflow has not run on GitHub.

### Task 6 — Protect saved Preview identity

**Files and interfaces** — crates/component/src/component.rs supplies Component::id() -> ComponentId. In crates/component_preview/src/component_preview.rs extract the existing restore lookup as `fn restored_page(saved: &str, registry: &component::ComponentRegistry) -> PreviewPage`.

- [x] Add test_saved_preview_identity. For each T1 saved ID linked into the component_preview test binary assert `matches!(restored_page(saved, &registry), PreviewPage::Component(id) if id.0 == saved)`. Assert AllComponents and an unknown string both return PreviewPage::AllComponents. Cover the literal TabBar and a default module-qualified ID.
- [x] Run `cargo test --locked -p component_preview test_saved_preview_identity`. Expect missing helper.
- [x] Reuse the existing lookup and fallback in the helper and deserializer. Initialize the test registry via component::init(). For each moved registered type whose default would change, override `fn id() -> ComponentId` in its existing Component impl with the original literal captured in T1. Leave already stable IDs alone.
- [x] Repeat the test and compare registry keys with the baseline, including count and uniqueness. Compare the full application registry separately in Wu to cover registrations absent from the test binary. Require all saved selections to resolve. Commit “Keep component preview identities stable”.

T6 evidence (bb68f73e). 49 linked IDs and both fallbacks passed the Preview regression. A Wu dev build and a separate probe linked against its registering packages confirmed all 54 prior IDs. Used gpui_platform/runtime_shaders and the system linker. Review passed.

### Task 7 — Move shared UI and theme

**Files and interfaces** — crates/ui/Cargo.toml becomes components/Cargo.toml with [lib] path = "ui.rs". Preserve theme and ui dependencies. Update script/verify_ui.py, docs/storybook.html, docs/test_visual.py, docs/ARCHITECTURE.md and docs/DESIGN.md.

- [x] Add test_component_token_paths asserting both live spacing and typography sources resolve under components/styles/ and exist. Run `python3 -m unittest docs.test_visual` and confirm the old paths fail.
- [x] Run the move cycle for theme.
- [x] Run the move cycle for ui. Flatten only ui/src, updating the temporary shared export path and Storybook live token fetches in the same batch. Keep ui_macros separate.
- [x] Switch T5 paths and the generated snapshot together. Update docs/design.mdx, docs/DESIGN.md and live token allowlists. Repeat visual tests and T6. Open offline and live galleries and verify the data-source label and links before committing the ui batch.

T7 evidence (4455e744 and e90f7a6c). Review passed for the combined changes. UI and theme consumer names unchanged. Checks grouped across the moves passed workspace compilation, Clippy, 246 library tests (3 ignored), 73 harness tests and Chrome. Existing token values and inventory identities matched. Theme link corrected in the second commit.

### Task 8 — Apply Atomic Design and Material UI names

**Files and interfaces** — components/ui.rs, prelude.rs, component_prelude.rs, each mapped module and its callers. Preserve constructors returning Self for Typography::new(label: impl Into<SharedString>), Badge::new(count: usize), AvatarGroup::new(faces: SmallVec<[AnyElement; 2]>) and Tabs::new(id: impl Into<ElementId>).

- [x] Add test_atomic_exports in components/ui.rs importing all four names from ui's root and checking prelude visibility for previously exported names. Construct AvatarGroup with a non-avatar element. In the current count_badge.rs test a private `fn badge_text(count: usize) -> String` used by render. Assert `[0, 99, 100, usize::MAX].map(badge_text) == ["0", "99", "99+", "99+"]`.
- [x] Run `cargo test --locked -p ui` before adding exports. Expect unresolved renamed symbols.
- [x] Apply the spec table. Split toggle.rs into atoms/checkbox.rs, atoms/switch.rs and molecules/switch_field.rs. Preserve specialized labels, menu variants and list item behavior. Re-export through ui.rs and update internal sibling imports. Replace only resolved UI symbols across callers, doctests, preview display names and examples. Retain T6 IDs.
- [x] Change the four T3 selectors to canonical Rust names and record the previous names as search aliases. Update docs/design.mdx and the DESIGN.md component examples. Confirm old and new searches resolve to one source and that badge, tabs, text and avatar examples preserve the review cases. Refresh the catalog. Run the ui cycle checks, T6 and `cargo check --locked --workspace`. Check pinned and unpinned tabs in workspace and confirm no old Rust imports remain. Commit “Organize shared controls and migrate their public names”.

T8 evidence (bc3a80c6). Both reviews passed. 248 grouped tests passed (3 ignored), 41 UI doctests, 36 pinned workspace checks and 73 harness tests passed. Clippy, workspace check, alias links and browser checks passed. The linked registry still contained the same 54 IDs. Production-path Rust lines measured 959,586 including inline tests.

### Task 9 — Pilot the page move with Agent Chat

**Files and interfaces** — crates/agent_chat/src/{agent_chat,session,notifications,agent_panel,commit_message}.rs and chat_view/persistence.rs move together. Preserve AgentStore::global(languages: Arc<LanguageRegistry>, cx: &mut App) -> Entity<Self> and agent_chat::init.

- [x] Add GPUI test_global_store_reuse in session.rs with two global lookups. Assert `assert_eq!(first.entity_id(), second.entity_id())`. Run `cargo test --locked -p agent_chat test_global_store_reuse` as a passing characterization test.
- [x] Run the move cycle for agent_chat. Keep notifications::watch inside the one-time creation branch. Check git_ui and wu consumers.
- [x] Verify agent_chat ownership for AgentPanel, ChatPanel, ChatView, ModelPicker and UsageRings. Add the empty-result and Escape cases to the ModelPicker story. Confirm the native ChatView link points into components/pages/agent_chat/ and the web counterpart stays unchanged.
- [ ] Before committing, open two windows, restore a chat, trigger one eligible background completion and count one notification. Cancel a request then simulate provider failure. Verify no stuck progress, visible error and a usable retry. Record observed counts separately from the entity identity test.

T9 evidence (47b4d26d). Workspace check, Clippy, 250 grouped Rust tests (3 ignored) and both gallery modes passed. The GPUI test restored a temporary chat with two test windows and measured one notification in the fake platform. Separate cancellation and retry tests passed. UsageRings denotes the ContextCard and UsageCard views in usage_rings.rs. Review accepted code and tests. Native desktop delivery and combined visible recovery remain open.

### Task 10 — Migrate the remaining packages

**Files and interfaces** — use the T1 per-package checklist and exact map. Keep Editor and Workspace together with their Render impls. Retain each package's public init signature and feature flags.

- [x] Add test_domain_edges to docs/test_scope.py. Compare normal local dependency pairs by package name with the T1 graph. Exclude build and dev dependencies. Assert a synthetic ui → agent_chat edge and a new db_client → agent_chat page edge are rejected, existing agent_chat → editor is preserved and path-only changes pass. Run `python3 -m unittest docs.test_scope` to see red.
- [x] Implement `forbidden_edges(edges: set[tuple[str, str]], allowed: set[tuple[str, str]], pages: set[str]) -> set[tuple[str, str]]` in docs/scan_ui.py using T3 metadata and a reviewed list of existing page edges in docs/DESIGN.md. Reject shared ui → page and new page → page dependencies on --check. Check by package name across both roots during migration. Retest and require green. Commit “Check domain dependency boundaries”.
- [ ] Execute one move cycle per T10 checklist entry (deviation recorded below). In each cycle require tests for missing domain rules and missing required stories to fail on a deliberately incomplete fixture. Update T3 rules and T4 examples with the move, rerun --check and the T4 browser checks and record the migrated domain. Preserve the UUID and loop-limit rules from docs/DOMAIN.md when moving ai_workflow. Update affected links there. For each mixed owner compare normal dependency edges before and after. Reject new page-to-page edges. If a cycle occurs, first restore the original edge direction and keep the owning type with its implementation.
- [x] In the `auto_update_ui` cycle, account for the package-manager and non-bundled update prompts currently authored in `auto_update::check`. Put their presentation with Update UI and preserve the `auto_update::Check` action and updater ownership.
- [x] In the `workspace` cycle, move the Windows ETW status notification presentation from `crates/etw_tracing/etw_tracing.rs` into Workspace notifications. Preserve the shared notification identity, reveal-and-dismiss behavior, and existing `etw_tracing` dependency on `workspace`. Keep action registration, save-path selection, and ETW recording and subprocess handling with `etw_tracing`.
- [ ] Before each affected commit rerun T6 and the relevant smoke case. For editor/workspace reopen a split pane and verify focus and selection. For db_client cancel a connection and fail a connection without losing the form. For ai_workflow cancel a run and verify the next run starts. For selectors test Escape and focus return. For remaining pages open and close the registered view and compare with T1.
- [ ] Verify `cargo test --locked -p db_client -p ai_workflow` and the Linux workflow's `cargo build --release -p wu` succeed. Update .github/workflows/build-linux.yml only where changed paths require it.

T10 evidence (8663e618 through 5a936632). All 58 packages moved in groups of 46 and 12. All 529 moved source identities and all 385 classifications matched the baseline after path translation. 75 harness tests passed. Browser checks passed at 375 and 1280 px. Workspace compilation passed before T11. Review accepted the implementation. The updater now relies on UI registration and dropped its workspace dependency. Existing formatting drift remains in 25 unchanged files from 11 moved packages. The branch gained 847 physical Rust lines through T10, including inline tests.

The user requested immediate termination of all local builds. The grouped suite had completed Agent Chat, AI Workflow, Preview and Database tests before interruption. The complete suite, updater tests, Clippy and Linux release are unverified. Windows ETW and manual native acceptance remain open. GitHub Actions owns remaining build work.

### Task 11 — Move Wu shell views and close coverage gaps

**Files and interfaces** — crates/wu/src/wu.rs (AboutWindow), wu/quick_action_bar.rs and its preview, wu/open_url_modal.rs and wu/move_to_applications.rs. Keep crates/wu/src/main.rs startup and visual_test_runner.rs in wu.

- [ ] Add a catalog assertion in docs/test_catalog.py that no production view from the T1 shell list remains under crates/wu/src/. Run `python3 -m unittest docs.test_catalog` and expect the named shell rows to fail.
- [x] Move those views to components/pages/wu_shell/src/ with library root wu_shell.rs and workspace package wu_shell. The binary remains under crates/wu and consumes the shell package. Pass app-only actions through existing GPUI dispatch. Keep startup and action registration order intact. Include macro-only views found in T1. Update Cargo.toml and crates/wu/Cargo.toml and refresh Cargo.lock for a new package.
- [x] Include inline application presentation found in T1. Cover launch-directory errors, platform file-watcher errors, software GPU warnings, quit confirmation, formatted keymap load notifications and CLI installation prompts, notifications and toasts. Keep startup, platform detection and action control flow with their existing owners.
- [ ] Remove obsolete UI path fallbacks from the scanner, tests and scripts. Refresh the index and run the catalog tests plus T6. Compare T1 rows by mapped symbol, owner and kind, accounting for splits explicitly. Require zero unexplained losses and zero unclassified production views. Fail --check for any remaining unclassified application view, missing required story or native-only reason, or stale ownership rule. Test by removing a domain mapping and an example independently. Verify docs/DESIGN.md, docs/design.mdx and docs/ARCHITECTURE.md contain no obsolete active UI links.
- [ ] Launch `cargo run --locked -p wu --bin wu`. Check About, quick actions and cancelling the URL modal. Commit “Move application views and finalize component discovery”.

T11 source moved in 49b96263. Static catalog inspection found 793 entries, 158 stories and zero unclassified views. Cargo.lock was edited manually. Compilation with the locked dependencies, tests and interactive checks are pending. All further builds are reserved for GitHub Actions.

### Task 12 — Verify the complete branch

**Files and interfaces** — record evidence beside this plan's checkboxes. Use BASE from T1.

- [ ] Record per-domain totals for classified views, shared control families, example coverage, justified native-only cases and unresolved records. Require zero unresolved records. Review sample states against native Preview separately.
- [ ] On CI run `./script/verify harness` and `./script/verify targeted --base "$BASE"`. Review owners, consumers, omissions and actual test counts.
- [ ] On CI run `./script/verify full --base "$BASE"` and `./script/verify ui --base "$BASE"`. Require PASS (0). Record Chrome at 375 and 1280 px, offline and live previews, native macOS Metal results with reviewed fixtures, both densities and enlarged text. Missing evidence stays open.
- [ ] Review `git diff --check "$BASE"`, the complete rename-aware diff, staged, unstaged and new paths excluding archives. Compare line and package counts with T1, confirm no unintended UI duplication and record coverage gaps.
- [ ] Commit verification evidence by path. Only after all agreed checks pass and tasks are complete use the Wu finishing workflow from docs/README.md. Leave this plan active on FAIL or PARTIAL. Do not publish or integrate automatically.
