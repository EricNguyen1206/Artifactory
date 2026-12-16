# Task 8 report

## Built
- `credentials.rs`: re-exports `workflow_core::validation::{CredentialType, CredentialField, CredentialFieldKind, Injection}` (not redefined); `Credential` (hand-written redacting Debug, no serde); `credentials::Store` put/get/list/delete, all keyed by profile. `put` refuses overwriting an id owned by another profile.
- `store.rs`: credentials table created in `Store::open` (via `credentials::SCHEMA`, `values` quoted); `Store::credentials()` accessor.
- `broker.rs`: `Broker`, `BrokerRequest`, `BrokerResponse`, `AllowedEndpoint`, `Scope { profile, workspace }` (no such type existed; the only `Scope` is the expression one in workflow_core, so it is defined here), `register_type`, `credentials()`.
  Checks: scope profile, http/https only, scheme+host+port allowlist, Host/Authorization/Cookie rejected (case-insensitive; also the injected header name), 8 MiB request/response cap (content-length and streamed), 30 s timeout, no redirects, no proxy, response headers authorization/cookie/set-cookie removed, transport errors replaced by fixed text (query injection puts secret in the URL).
- Field convention for injection: Header/Query use field `value`, Bearer `token`, Basic `username`+`password`.

## TDD
RED: `/tmp/wu-cargo test --locked -p workflow_runtime broker` with tests only in broker.rs: compile failure, 39 errors (`Broker`, `Uuid`, ... undeclared).
GREEN: same command after implementing: 6 passed (plan test + bearer injection reaches server/not response, query injection + non-leaking failure, scheme/header/port/foreign-credential refusal, body caps, Debug redaction); credentials tests (round-trip profile isolation, Debug) also pass (59 lib tests ok).

Failing set before and after: identical 5 FFmpeg-dependent tests: media (comfy_recovery_client_id_history_after_lost_post, comfy_recovery_parallel_render_and_preview) and workflow_journeys (youtube_repair_reuses_audio, resident_cancels_leased_renderer, resident_requires_enrollment_and_pins_endpoints). One `--no-fail-fast` run showed local_reconnect failures under load; they pass (15/15) on isolated reruns, flaky when run concurrently, unrelated.

## Concerns
- Secret storage: existing `registry.rs` (keychain/oo7) is private, keyed per remote endpoint and needs a live keyring (absent in tests). Values are stored as JSON in the plan-specified `values` column, i.e. plaintext at rest in SQLite. Needs a follow-up to move secrets into the keyring.
- `Broker::new(root, profile)` uses a lazily-connected `root/credentials.db`; it is separate from the run store file unless the caller passes `Store::credentials()` (no constructor for that yet).
- reqwest already a dependency (zed fork, same builder as adapters.rs); nothing added. No clippy/rustfmt available; `cargo fmt` unavailable, formatting by hand.
- Redirects are not followed (3xx returned to caller) rather than re-validated.

## Fix report round 1
Changes:
- Secrets moved to host storage: `credentials::SecretStore` (enum `Keyring` | `Memory`; the keyring variant reuses `registry.rs` oo7/security-framework code, service "workflow-credentials", account = credential id; `registry::delete` added for linux and macos; no new dependency). `credentials.values` column now holds only field names. `put` checks the owner profile, writes the secret first, then the row, and removes the secret if the row write fails (an update first removes the old item because the keyring never replaces in place). `get`/`list` join row and secret; foreign-profile `get` never touches the keyring; `delete` removes the row then the secret. `open_lazy` creates credentials.db with mode 0600 on unix. `Broker::with_secrets` added; `Broker::new` uses the keyring.
- Userinfo (`u:p@`, `u@`, `:p@`) rejected with "url userinfo is not allowed", with and without a credential.
- Query injection now drops same-named existing pairs before appending.
- New tests: basic and header injection reach the server, 3xx returned not followed, streaming response cap with no Content-Length, host case-insensitivity (LOCALHOST vs LocalHost), header-injection collision, query replacement, transport failure test now awaits its server and asserts the secret was sent, DB holds no secret value / 0600 / delete removes secret.
Commands/output:
- RED (userinfo check and query filter temporarily disabled): `test broker::tests::query_injection_replaces_same_named_pairs ... FAILED`, `test broker::tests::userinfo_and_host_case ... FAILED`, 10 passed 2 failed.
- GREEN: `/tmp/wu-cargo test --locked -p workflow_runtime --lib -- broker credentials`: all pass; full lib suite 66 passed, 2 ignored.
- `/tmp/wu-cargo check --locked -p workflow_runtime -p ai_workflow --all-targets`: Finished, no warnings.
- Full `--no-fail-fast`: same 5 FFmpeg failures (media 2, workflow_journeys 3). local_reconnect also flaked in that mode; it flakes identically with my changes stashed (1 failed at baseline) and passes 15/15 alone.
Concerns: keyring path is untested against a live keyring (tests use Memory); an update failing after the old secret is removed leaves a row without secret (get then errors, no leak).
