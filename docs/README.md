# Wu development

Read this index first. Open only the section or file required for the current task. Never enumerate, search, index or read either `archived/` directory unless the user's prompt explicitly requests archived material. Apply this exclusion to repository-wide searches and delegated tasks. Never follow a link into an archive implicitly.

| Task | Read next |
| --- | --- |
| Locate ownership, trace events or choose shared code | [Architecture](ARCHITECTURE.md) |
| Change layout, theme, typography or interactions | [Design](DESIGN.md) · [Storybook](storybook.html) |
| Interpret a domain term or change business behavior | [Domain vocabulary and invariants](DOMAIN.md) |
| Implement or resume a feature | Its specific active plan and referenced spec |
| Build, test or review | [Verification](#verify-a-change) and applicable [repository rules](../AGENTS.md) |
| Install Wu or measure memory | [Installation](INSTALL.md) or [memory benchmark](memory-benchmark.md) |

## Superpowers in Wu

These conventions override Superpowers storage defaults in this repository. Use one stable lowercase kebab-case feature key across revisions. Search only active filenames for that key. Keep one current design per feature. Use a new date for a replacement, edit same-day drafts in place.

- **brainstorming** writes `docs/specs/YYYY-MM-DD-<feature>-design.md`. Record intent, constraints, alternatives, decision, trade-offs and acceptance criteria once. For a replacement, add a standalone line such as `**Supersedes:** docs/specs/2026-01-01-model-picker-design.md` naming its exact predecessor. Omit the line for a first design. Use plain repository-relative paths.
- **writing-plans** writes `docs/plans/YYYY-MM-DD-<feature>.md`. Include the standalone header `**Spec:** docs/specs/2026-01-02-model-picker-design.md` with the actual path. Track execution and verification with Markdown checkboxes. Resume in place. Reference the spec for rationale.
- **finishing-a-development-branch** after tests pass, before integration or worktree cleanup, run `python3 docs/finish.py docs/plans/YYYY-MM-DD-<feature>.md` for each plan completed by this branch. Substitute the actual filename. With no plan, skip archival. Resolve ambiguity from branch context or ask. Never bulk archive. Report moves and include them in the branch before integration. Stop on errors.

The helper moves the completed plan and only its explicitly superseded, older, same-feature spec into their respective `archived/` directories. The current spec stays active. Archive destinations are write-only during normal work. Use `--dry-run` to preview. Preserve stable links by citing the feature key in long-lived guides.

Update guides only for lasting changes to current behavior. Keep implementation details in code and tests. Link to the owner of a fact instead of copying it.

## Verify a change

Use the [pinned Rust toolchain](../rust-toolchain.toml). Run commands from the repository root. The default Cargo member is wu. Select packages explicitly for focused checks.

```sh
cargo fmt -p agent_chat -- --check
cargo check --locked -p agent_chat
cargo test --locked -p agent_chat
./script/clippy -p agent_chat
git diff --check HEAD
git status --short
```

Replace agent_chat with the affected package. Repeat for other affected packages. For a shared API, use `cargo tree -i agent_harness` with the changed package name to identify callers to check. The [Clippy wrapper](../script/clippy) uses release mode and may also run repository-wide checks.

For UI work, launch with `cargo run --locked -p wu --bin wu`. Exercise the changed interaction and a failure or cancellation path. Record the platform and observed result.

The [Linux workflow](../.github/workflows/build-linux.yml) normally runs `cargo test -p db_client -p ai_workflow` and `cargo build --release -p wu`. Pushes to dev skip this workflow when all changed files are under `.agents/` or `docs/`. Version tags and manual runs remain enabled.

For documentation or skill changes, verify relative links and examples. Check workspace membership offline with `cargo metadata --locked --offline --no-deps --format-version 1`. This command does not compile Rust.
