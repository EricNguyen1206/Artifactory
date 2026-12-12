# Align Wu design guidance, native components and Storybook by domain

## Intent and decision

Make native Wu controls easy to find using familiar Material UI names and keep each screen's private views together. The user chose a top-level components/ alongside crates/ (B), centralizing all application screens and layouts there (B2), with feature-local components (option 2). The rewrite must keep docs/DESIGN.md, components/ and docs/storybook.html consistent as the system evolves. The following ownership and synchronization rules are proposed for review.

## Approaches

- Renaming all of crates/ would move infrastructure and business logic under a UI name. Reorganizing only crates/ui would leave screens scattered. A sibling components/ costs more path updates than an internal reshuffle but gives the UI a single home.
- Keeping pages in feature crates would minimize dependency changes. Separate page packages under components/ centralize the UI while keeping higher-level dependencies out of shared controls.
- Classifying every private view globally would split a single feature across many folders. Grouping private controls with the page makes ownership clear but requires promoting them when reuse emerges.

## Boundaries

Move the existing ui package to components/Cargo.toml with library root ui.rs. Keep public imports flat through ui and ui::prelude. Use private Rust modules with sibling files such as atoms.rs and atoms/button.rs. Keep styles, traits, utils and preludes beside ui.rs. Move shared theme presentation under components/theme/ as a separate package retaining its name and dependency direction. Keep nonvisual settings, procedural macros, the GPUI runtime, platform integration, data, services and application startup outside the UI library. Website UI is out of scope.

Use one workspace member per existing independent feature UI package under components/pages/<feature>/, preserving package names and init entry points wherever possible. Group related screens within a feature. Put reusable layouts under components/templates/. Pure layouts can live in ui. Controls or layouts requiring higher-level dependencies such as editor input get separate sibling packages at their respective level. Never make ui depend on its consumers or re-export them through ui. Register all packages explicitly in Cargo.toml and use workspace dependencies.

A page owns rendering, focus, layout, commands and subscriptions that drive the view. Keep private children next to it regardless of their complexity. Promote a control when two independent features share the same behavior or it already has a general-purpose public API. Move cross-feature UI to the lowest appropriate shared level. Shared templates accept regions from callers. Pages may depend on shared controls and services. Extract shared contracts or use events when a dependency would point back to the caller. No new page-to-page dependencies. Keep runtime identifiers, action namespaces, settings keys, persistence formats and registration order stable.

For example, components/pages/agent_chat/ keeps AgentPanel, ChatPanel, ChatView, ModelPicker, UsageRings and notification presentation. Move the existing agent_chat package intact, including its private session module. Keep notifications::watch in AgentStore::global once per store. Preserve agent_chat::init and the API used by git_ui. Keep Editor and Workspace with their Render implementations. For mixed packages including db_client and ai_workflow, extract nonvisual services only when an actual cycle or independent consumer requires it. Move application-specific views even when embedded in startup or service packages. Framework internals, test fixtures and examples remain with their owners.

## Design system contract

Use three independent decisions. Material UI gives familiar names to equivalent controls. Atomic Design describes composition. Domain ownership identifies who changes behavior and vocabulary. A private ModelPicker is an Agent Chat organism with the Autocomplete role. It stays beside ChatView. A shared Badge is an atom and has no dependency on Agent Chat. A domain can span several packages. Reuse the vocabulary in docs/DOMAIN.md and preserve workflow identity, loop limits and session behavior. Keep the feature directories already agreed. Domain labels do not require a new Cargo layer.

- docs/DESIGN.md owns composition rules, approved role mappings, domain ownership exceptions, and usage and state requirements. Link to the domain glossary and the implementation. Keep design tokens in their existing Rust and theme sources.
- Rust owns actual symbols, source locations, behavior, exports and persisted IDs. Use the nearest Cargo member to identify the owner. Keep old display names searchable only where a rename occurred. A role analogy alone never changes a specialized API.
- docs/scan_ui.py reconciles source with policy and generates the Storybook index and offline token snapshot. Bind examples by source identity. Distinguish a native view from a React example even if names match. Display helper rows separately. Preserve framework and website records without treating them as application pages.
- Storybook presents the result and interactive examples. Each public shared control family and domain entry screen needs a linked example or a recorded native-only demonstration with a reason. Private helpers need source coverage only. Verify browser and native behavior separately.
- Reject unresolved or duplicate policy references, stale generated data, missing required stories, broken source references and new forbidden domain dependencies. Verify both stale and clean cases in automation. A fresh index alone cannot establish visual equivalence.

Alternatives considered include duplicating a full catalog in Markdown and relying on the existing JavaScript name heuristics. The first duplicates paths on every move. The second confuses namesakes and private controls. Use structural defaults plus reviewed exceptions, with one generation command and no new runtime framework.

## Shared module mapping

Use snake_case files and PascalCase types. Match [Material UI roles](https://mui.com/material-ui/all-components/) by behavior. Preserve Wu styling, constructor semantics, keyboard behavior, accessibility and visual output. No React dependency, redesign, new screens or placeholder layouts.

| Destination | Current modules and proposed names |
| --- | --- |
| atoms | avatar, button (including icon_button), chip, count_badge → badge, divider, gradient_fade, icon, image, indicator, label → typography, progress, tab, toggle (split checkbox and switch), tooltip |
| molecules | banner, callout, disclosure, dropdown_menu, facepile → avatar_group, group, keybinding, keybinding_hint, list items, popover, stack, tab_bar → tabs, tree_view_item, SwitchField from toggle |
| organisms | collab, context_menu, data_table, diff_stat, indent_guides, list, modal, notification, popover_menu, project_empty_state, right_click_menu, scrollbar |
| Supporting utilities and traits | navigable, redistributable_columns, sticky_items |

Rename public Facepile → AvatarGroup, Label → Typography, CountBadge → Badge and TabBar → Tabs together with their Rust usages, examples, previews and docs. Preserve the badge's 99+ cap and arbitrary children of AvatarGroup. Keep specialized labels and Wu-specific concepts recognizable. Keep Checkbox and Switch distinct. Preserve distinct menu APIs. Audit nested exports and remaining features against the same naming rule. The implementer chooses exact helper filenames and additional unambiguous equivalents, recording old and new names in the migration inventory. Retain original names for ambiguous matches and resolve local collisions with explicit imports. Migrate all in-repository callers together without permanent aliases. Preserve externally stored names separately from Rust identifiers. Pin previous Component::id() values when names or module paths change. Check restoration of saved Preview pages. Track source line counts and package counts per batch to explain added complexity.

## Migration and acceptance

1. Before moving files, inventory native views and helpers by source, symbol, owner, destination, new name and consumers using docs/scan_ui.py plus manual checks for macros and inline views. Include every production UI package. Classify exceptions explicitly. Capture Cargo dependencies, the existing gallery and interaction evidence. Follow docs/DESIGN.md for prototype approval or explicit waiver before native edits.
2. Make tooling recognize both roots first. Update script/verify selection, script/verify_ui.py, scanner discovery and export checks, Storybook links and live token paths, build scripts, CI and current guides. Prove a components-only change selects its owning package and affected consumers. Move ui, update paths and migrate shared exports in buildable batches.
3. Prove the page split with Agent Chat, then migrate remaining production UI in dependency order. Inventory mixed packages before committing to batch boundaries. Keep each batch buildable. Verify store notifications fire once, cancellation and failures reach the UI, and startup registration still works. Remove obsolete path assumptions after migration.
4. Account for every original module and production view with a destination or justified non-UI exception. Regenerate Storybook and compare the source index by mapped symbol. Check links and both preview modes. Require no stale active imports, missing registrations, unintended duplicate controls or cycles. Verify Cargo metadata offline and locked, formatting, affected tests, ./script/clippy and full workspace verification against the actual base. Run UI verification, review native and browser evidence separately and exercise uncovered keyboard, failure and cancellation paths. Report missing evidence and never auto-accept baselines.

Check each migrated domain against its declared ownership, role, composition, example coverage and token sources in the same commit. Require the offline gallery to match a successful live load for the documented token subset.

The design is complete only when all native application UI is accounted for. A successful first page migration alone does not satisfy B2.
