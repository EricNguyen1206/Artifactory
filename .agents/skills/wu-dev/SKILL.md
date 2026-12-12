---
name: wu-dev
description: Implement, debug, or review Rust and GPUI changes in the Wu editor workspace. Use for Wu code tasks, including its coding agent integrations. Skip general Codex usage questions and unrelated Rust projects.
---

Start with the [Wu index](../../../docs/README.md) and follow its routing and archive exclusions. Check git status and inspect existing changes before editing. For reviews, report findings without changing files unless requested.

Identify the observable behavior and its owner. Follow the relevant action or event to the state update and the rendered result. For provider changes, check the boundary between agent_chat and agent_harness. Read only relevant modules and tests.

For a bug, reproduce it and capture the failure in a focused regression test when feasible. For a feature, define an observable success case and a relevant failure case. Keep changes scoped to the owners and preserve unrelated work.

Follow Wu’s [Definition of Done](../../../docs/README.md#definition-of-done) from planning through handoff.
