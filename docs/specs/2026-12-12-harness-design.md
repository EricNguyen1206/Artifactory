# Wu development harness

Proposed for review on 2026-12-12. The subject is repository automation, distinct from the Rust agent provider crate.

## Intent

Give developers, agents and CI the same answer to three questions. Which checks apply to this change? What actually ran? Can the work be closed safely? The current workspace defaults to wu. The Linux build tests db_client and ai_workflow. Neither establishes coverage for an arbitrary changed crate.

## Decisions and acceptance

1. **Safe completion.** Use explicit Spec and Supersedes references. Archive the completed plan and its companion documents only when eligible. Retain a superseded design and its matching HTML while another active plan needs them. Multiple plans may share a design. Retrying after a successful move or interruption must preserve data and never replace an existing destination. Never infer success from a missing file alone.
2. **Local proof.** Keep tests beside the Python harness. Validate links, active references, skills, document limits, scanner freshness and browser behavior locally. Ordinary verification is read-only with respect to tracked files. A clean checkout must explain missing optional tools. Prioritize repeatable tests over adding another rules document.
3. **One verifier.** Provide quick, targeted (default), harness, ui and full modes. Determine impact from actual Git changes and Cargo membership. Default to changed packages and direct reverse dependencies for shared Rust code. Offer an explicit full workspace run for broad risk. Show selected scope, commands, test counts and reasons for omissions. Zero matched tests cannot establish coverage.
4. **Acceptance and UI.** Link scope to acceptance criteria. Require human review of a proposed UI before changing native UI. Check keyboard, failure and cancellation behavior where applicable. Treat browser prototypes and native screenshots as separate evidence. Compare macOS output against approved baselines only. Missing baselines or unavailable tools remain visible.
5. **Portable execution.** A fresh clone must carry Wu conventions even when upstream Superpowers is unmodified. Preserve the README-first rule, direct active paths, archive exclusions and one owner per fact. Retain the Linux release build and its existing tests. Keep documentation-only pushes out of Actions. No automatic publishing, baseline acceptance or integration.
6. **Measure outcomes.** Establish comparable performance observations and repeatable agent scenarios. Collect evidence before imposing timing thresholds. Avoid expanding routine checks to every crate for small changes.

## Constraints

- Rust 1.97.1 via rust-toolchain.toml. Use ./script/clippy.
- Python 3.10+ for new harness tooling. No new Cargo dependencies.
- ARCHITECTURE.md stays below 200 lines.
- No archive discovery or content reads without explicit user request.
- No changes to user-global skills during implementation.

## Trade-offs

A local verifier costs setup time but avoids coupling routine checks to hosted runners. Direct consumers bound routine cost and can miss transitive changes, so shared contract changes require an explicit wider review. Preserve the existing native Metal runner. Browser tests can run elsewhere but only validate the HTML preview. Avoid duplicating the entire Superpowers distribution in the repo.
