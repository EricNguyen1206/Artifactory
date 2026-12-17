# n8n-compatible Workflow Rewrite Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace Wu's workflow feature with an n8n-compatible one: n8n workflow JSON, items, expressions and community nodes executed through an independently written `n8n-workflow` shim, an n8n-layout UI in Wu theme, and a canvas that holds 60 Hz at 500 nodes.

**Architecture:** `workflow_core` gains the n8n file model, items, an expression compiler, native core-node transforms, and a schema-aware catalog; `workflow_runtime` gains a credential-scoped HTTP broker, a community package loader and the Bun shim host; `components/pages/ai_workflow` gets the rewritten n8n-layout UI. The existing scheduler, coordinator, durable store, approvals, profile isolation and worker sandbox are extended, not replaced.

**Tech Stack:** Rust 1.97.1, GPUI, Tokio, serde/serde_json, SQLite via SQLx, Bun in the pinned Docker image, reqwest, rustls.

**Spec:** docs/specs/2026-12-16-n8n-workflow-design.md

## Global Constraints

- This plan supersedes `docs/plans/2026-12-13-workflow-builder.md`. Its completed tasks stay done. Its open items (ComfyUI smoke run, installed packaging on macOS/Windows/Linux, per-package verification, native walkthrough, `./script/verify`) move to Task 17 here; do not re-open the old plan.
- Never bundle, vendor or copy n8n source (`n8n-workflow`, `n8n-nodes-base`). The shim is written from public documentation; each shimmed API is named in `extensions/workflow-builder/n8n-shim/API.md`.
- Never write unknown fields away. Import and export round-trip every key not modelled by Wu.
- Secrets never enter graphs, logs, exports, sandbox files, expression scope or artifact metadata. Personal and Company profile data never mix.
- Triggers do not activate workflows. No cron, no inbound HTTP listener, no active/inactive state.
- One attempt per node carrying all its items. Item branching happens inside the node.
- Native core nodes run in the coordinator process. Community and Code nodes run only in the Docker-isolated Bun sandbox of `crates/workflow_runtime/src/bun.rs`.
- Bun runs only on the pinned image; when Docker or isolation is unavailable, community and Code nodes are blocked with a reason and everything else still works.
- Native UI changes start only after the prototype in Task 11 is approved by the user (`docs/DESIGN.md#review-before-implementation`). Use Wu `ui` and `theme` tokens, never n8n colours or fonts.
- Crate ownership, extension contract, command ids (`ai_workflow::ToggleFocus`, `NewWorkflow`, `RunWorkflow`), legacy editor fallback and the Wu invariants in `docs/DOMAIN.md` stay unchanged.
- Run repository commands from the repository root through `rtk`. Record real counts and exit codes next to each task before checking it off.

## Review Focus

1. Importing a real n8n workflow with node types Wu does not implement must keep every parameter and position, show the node as unresolved, and block only its downstream branches.
2. A node returning `continueOnFail` or an error output must not fail the run and must route items to the error output only.
3. A community node asking for network or a credential must never reach the network directly and must never see the secret; the broker must refuse an endpoint outside the profile allowlist.
4. Upgrading a legacy v1 or V2 workflow must be previewable, backed up, atomic and reversible, and must never rewrite an unknown newer file.
5. Cancelling a run while a sandboxed node is running must kill the container and must not let a late result authorize downstream writes.

## File Structure

- `crates/workflow_core/src/workflow_core.rs` — existing model; gains `Document::N8n`, `Node` n8n fields, re-exports.
- `crates/workflow_core/src/n8n.rs` — n8n workflow file model, import, export, Wu namespace.
- `crates/workflow_core/src/items.rs` — items, outputs, paired-item rules.
- `crates/workflow_core/src/expression.rs` — `{{ }}` compile, fast-path resolve, script-required marker.
- `crates/workflow_core/src/nodes.rs` — native core-node transforms.
- `crates/workflow_core/src/validation.rs` — schema-aware catalog, `typeVersion` ranges, error outputs.
- `crates/workflow_core/src/scheduler.rs` — per-output routing, error outputs, continue-on-fail.
- `crates/workflow_runtime/src/credentials.rs` — credential kinds, schema-driven store.
- `crates/workflow_runtime/src/broker.rs` — scoped outbound HTTP.
- `crates/workflow_runtime/src/community.rs` — local package install, manifest, digest, resolution.
- `crates/workflow_runtime/src/static_data.rs` — durable per-workflow static data.
- `crates/workflow_runtime/src/bun.rs` — shim host and JSON-line bridge.
- `extensions/workflow-builder/n8n-shim/` — TypeScript shim (`index.ts`, `API.md`).
- `components/pages/ai_workflow/src/panel/n8n.rs` — new top bar, palette, NDV host.
- `components/pages/ai_workflow/src/canvas_view.rs` — canvas rewrite.
- `docs/specs/2026-12-16-n8n-workflow.html` — prototype (approval gate).

---

### Task 1: Read and write n8n workflow files without losing data

**Files:**
- Create: `crates/workflow_core/src/n8n.rs`
- Modify: `crates/workflow_core/src/workflow_core.rs` (module decl, `Document` enum, `read_document`)
- Test: `crates/workflow_core/src/n8n.rs` (`mod tests`)

**Interfaces:**
- Consumes: `GraphV2`, `Node`, `Edge`, `Document`.
- Produces:
  - `pub const WU_KEY: &str = "wu";`
  - `pub struct WorkflowFile { pub name: String, pub nodes: Vec<serde_json::Value>, pub connections: serde_json::Value, pub settings: serde_json::Value, pub wu: Option<WuMeta>, pub extra: serde_json::Map<String, serde_json::Value> }`
  - `pub struct WuMeta { pub id: Uuid, pub profile: Uuid, pub workspace: Option<Uuid>, pub coordinator: CoordinatorRef, pub revision: u64, pub cwd: Option<String>, pub description: String }`
  - `pub fn is_n8n(value: &serde_json::Value) -> bool` — true when the object has an array `nodes` whose first element has string `type` and object `parameters`, plus an object `connections`.
  - `pub fn read(bytes: &[u8]) -> Result<WorkflowFile>`
  - `pub fn write(file: &WorkflowFile) -> Result<Vec<u8>>`
  - `Document::N8n(WorkflowFile)`.

- [x] **Step 1: Write the failing test**

```rust
#[test]
fn n8n_round_trip_preserves_unknown_fields() -> Result<()> {
    let source = br#"{"name":"Imported","nodes":[{"parameters":{"path":"a.txt"},"type":"n8n-nodes-base.readWriteFile","typeVersion":1,"position":[10,20],"id":"n1","unknownNodeKey":{"keep":true}}],"connections":{},"settings":{"executionOrder":"v1"},"pinData":{},"versionId":"abc","meta":{"templateCredsSetupCompleted":true}}"#;
    let file = read(source)?;
    assert_eq!(file.name, "Imported");
    assert!(file.extra.contains_key("pinData") && file.extra.contains_key("meta"));
    let written = write(&file)?;
    let original: serde_json::Value = serde_json::from_slice(source)?;
    let again: serde_json::Value = serde_json::from_slice(&written)?;
    for key in ["pinData", "versionId", "meta", "settings"] {
        assert_eq!(again.get(key), original.get(key), "{key}");
    }
    assert_eq!(again["nodes"][0]["unknownNodeKey"]["keep"], serde_json::json!(true));
    Ok(())
}

#[test]
fn n8n_detected_by_shape_not_version() -> Result<()> {
    let bytes = br#"{"nodes":[{"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[0,0],"id":"a"}],"connections":{}}"#;
    assert!(matches!(crate::read_document(bytes)?, crate::Document::N8n(_)));
    Ok(())
}
```

- [x] **Step 2: Run test to verify it fails**

Run: `rtk cargo test --locked -p workflow_core n8n_`
Expected: FAIL — `n8n` module and `Document::N8n` do not exist.

- [x] **Step 3: Implement the module**

Model `nodes`, `connections`, `settings` as `serde_json::Value` and capture everything else in `extra` with `#[serde(flatten)]`. `write` re-serialises `extra` at the top level and emits `wu` only when `file.wu` is `Some`. In `read_document`, test `is_n8n` on the parsed `Value` before the existing version dispatch, so v1 and v2 files keep their current path. Reject a file that is n8n-shaped but whose `nodes` is not an array of objects.

- [x] **Step 4: Run test to verify it passes**

Run: `rtk cargo test --locked -p workflow_core n8n_`
Expected: PASS, 2 tests.

- [x] **Step 5: Commit**

```bash
git add crates/workflow_core/src/n8n.rs crates/workflow_core/src/workflow_core.rs
git commit -m "Read and write n8n workflow files without losing data"
```

---

### Task 2: Convert between n8n files and the runtime graph

**Files:**
- Modify: `crates/workflow_core/src/n8n.rs`
- Test: same file

**Interfaces:**
- Produces:
  - `pub fn to_graph(file: &WorkflowFile, profile: Uuid) -> Result<GraphV2>`
  - `pub fn from_graph(graph: &GraphV2) -> Result<WorkflowFile>`
  - `pub fn unresolved(graph: &GraphV2) -> Vec<String>` — node ids whose type has no catalog schema.
  - `pub fn n8n_ports(node_type: &str, outputs: usize) -> Vec<Port>` — one input `in`, outputs `out`, `out1`…`outN-1`.
- `Node` gains `#[serde(default)] pub type_version: f64`, `#[serde(default)] pub parameters: serde_json::Value`, `#[serde(default)] pub on_error: OnError`, `#[serde(default)] pub retry_on_fail: bool`, `#[serde(default)] pub always_output_data: bool`, `#[serde(default)] pub credential: Option<Uuid>`.
- `pub enum OnError { #[default] Stop, Continue, ErrorOutput }`.
- `Edge` port names become `out`, `out1`, `out2`… for numbered n8n outputs; `error` for the error output.

- [x] **Step 1: Write the failing test**

```rust
#[test]
fn n8n_to_graph_keeps_parameters_and_blocks_only_downstream() -> Result<()> {
    let file = read(br#"{"name":"W","nodes":[
        {"parameters":{},"type":"n8n-nodes-base.manualTrigger","typeVersion":1,"position":[0,0],"id":"t"},
        {"parameters":{"weird":{"x":1}},"type":"community.unknown","typeVersion":3,"position":[200,0],"id":"u"},
        {"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[400,0],"id":"n"}],
      "connections":{"t":{"main":[[{"node":"u","type":"main","index":0}]]},
        "u":{"main":[[{"node":"n","type":"main","index":0}]]}}}"#)?;
    let graph = to_graph(&file, Uuid::new_v4())?;
    assert_eq!(graph.nodes.len(), 3);
    let unknown = graph.nodes.iter().find(|n| n.id == "u").expect("node");
    assert_eq!(unknown.type_version, 3.0);
    assert_eq!(unknown.parameters["weird"]["x"], serde_json::json!(1));
    assert_eq!(graph.edges.len(), 2);
    assert!(graph.edges.iter().all(|e| e.kind == EdgeKind::Flow));
    assert_eq!(unresolved(&graph), vec!["u".to_string()]);
    Ok(())
}

#[test]
fn n8n_export_refuses_wu_only_graphs() -> Result<()> {
    let mut graph = WorkflowGraph::template_agents_skill_loop().to_v2(Uuid::new_v4())?;
    graph.edges[0].kind = EdgeKind::Async;
    let error = from_graph(&graph).expect_err("async edge");
    assert!(error.to_string().contains(&graph.edges[0].id));
    Ok(())
}
```

- [x] **Step 2: Run test to verify it fails**

Run: `rtk cargo test --locked -p workflow_core n8n_to_graph n8n_export`
Expected: FAIL — functions and fields missing.

- [x] **Step 3: Implement conversion**

`to_graph` reads each node's `type`, `typeVersion`, `parameters`, `position`, `id` and `name`; port names come from the declared output count; connections come from `connections.<source>.main[<index>]` entries (`node`, `index`). The original node object stays in `WorkflowFile::nodes` so export can round-trip keys Wu does not model; `Node::parameters` holds the `parameters` object untouched. `from_graph` builds `nodes` from `Node::parameters`/position and `connections` grouped by port index; it returns an error naming each edge id whose `kind` is not `Flow` or whose port is not `out`/`outN`/`error`. `wu` carries `WuMeta` built from the graph.

- [x] **Step 4: Run test to verify it passes**

Run: `rtk cargo test --locked -p workflow_core n8n_to_graph n8n_export`
Expected: PASS.

- [x] **Step 5: Commit**

```bash
git add crates/workflow_core/src/n8n.rs crates/workflow_core/src/workflow_core.rs
git commit -m "Convert between n8n files and the runtime graph"
```

---

### Task 3: Items and per-output node results

**Files:**
- Create: `crates/workflow_core/src/items.rs`
- Modify: `crates/workflow_core/src/workflow_core.rs` (module decl, re-export)
- Test: `crates/workflow_core/src/items.rs`

**Interfaces:**
- Produces:
  - `pub struct BinaryRef { pub mime_type: String, pub artifact: Uuid }`
  - `pub struct Item { pub json: serde_json::Value, pub binary: Option<std::collections::BTreeMap<String, BinaryRef>>, pub paired_item: Option<u32> }`
  - `pub type Items = Vec<Item>;`
  - `pub enum OutputMode { Paired, All }`
  - `pub struct NodeOutput { pub port: String, pub items: Items }`
  - `pub fn item(json: serde_json::Value) -> Item`
  - `pub fn paired_item(inputs: &[Item], index: usize, produced: &Item) -> Item` — sets `paired_item` to `index`, or reuses the last input when `index` exceeds the input length (n8n behaviour).
  - `pub fn split_by_paired(inputs: &[Item], mode: OutputMode) -> Vec<Items>`.

- [x] **Step 1: Write the failing test**

```rust
#[test]
fn items_pair_like_n8n() {
    let inputs = vec![item(json!({"i":0})), item(json!({"i":1}))];
    assert_eq!(split_by_paired(&inputs, OutputMode::All).len(), 1);
    assert_eq!(split_by_paired(&inputs, OutputMode::All)[0].len(), 2);
    assert_eq!(split_by_paired(&inputs, OutputMode::Paired).len(), 2);
    let produced = item(json!({"o":9}));
    assert_eq!(paired_item(&inputs, 1, &produced).paired_item, Some(1));
    assert_eq!(paired_item(&inputs, 7, &produced).paired_item, Some(1));
    assert_eq!(paired_item(&[], 0, &produced).paired_item, None);
}
```

- [x] **Step 2: Run test to verify it fails**

Run: `rtk cargo test --locked -p workflow_core items_pair_like_n8n`
Expected: FAIL — module missing.

- [x] **Step 3: Implement**

Straight structs and the three functions. `split_by_paired(.., Paired)` clones each item into its own single-item run; `All` returns one run containing every item. Empty input returns one empty run for `All` and an empty vec for `Paired`.

- [x] **Step 4: Run test to verify it passes**

Run: `rtk cargo test --locked -p workflow_core items_pair_like_n8n`
Expected: PASS.

- [x] **Step 5: Commit**

```bash
git add crates/workflow_core/src/items.rs crates/workflow_core/src/workflow_core.rs
git commit -m "Add n8n item model and per-output node results"
```

---

### Task 4: Compile and evaluate `{{ }}` expressions

**Files:**
- Create: `crates/workflow_core/src/expression.rs`
- Modify: `crates/workflow_core/src/workflow_core.rs`
- Test: `crates/workflow_core/src/expression.rs`

**Interfaces:**
- Produces:
  - `pub struct Scope<'a> { pub json: Option<&'a serde_json::Value>, pub nodes: &'a std::collections::BTreeMap<String, &'a Items>, pub parameters: &'a serde_json::Value, pub now_ms: i64, pub execution_id: &'a str, pub workflow_name: &'a str }`
  - `pub enum Segment { Text(String), Path(Vec<PathStep>), Script(String) }`
  - `pub enum PathStep { Key(String), Index(usize) }`
  - `pub enum Compiled { Value(serde_json::Value), Template(Vec<Segment>) }`
  - `pub enum Outcome { Value(serde_json::Value), NeedsScript(Vec<String>) }`
  - `pub fn compile(raw: &serde_json::Value) -> Result<Compiled>`
  - `pub fn evaluate(compiled: &Compiled, scope: &Scope) -> Result<Outcome>` — pure Rust; a `Script` segment makes it return `NeedsScript` with those sources instead of failing.
  - `pub fn render(compiled: &Compiled, scope: &Scope, script_results: &[serde_json::Value]) -> Result<serde_json::Value>` — substitutes script results back in source order.

- [x] **Step 1: Write the failing test**

```rust
#[test]
fn expressions_resolve_paths_and_defer_scripts() -> Result<()> {
    let nodes = BTreeMap::from([(
        "Read".to_string(),
        &vec![item(json!({"rows":[{"id":7}]}))],
    )]);
    let scope = Scope { json: Some(&json!({"a":{"b":[1,2]}})), nodes: &nodes, parameters: &json!({}), now_ms: 0, execution_id: "e", workflow_name: "W" };
    assert_eq!(evaluate(&compile(&json!("{{ $json.a.b[1] }}"))?, &scope)?, Outcome::Value(json!(2)));
    assert_eq!(evaluate(&compile(&json!("x={{ $node[\"Read\"].json.rows[0].id }}"))?, &scope)?, Outcome::Value(json!("x=7")));
    assert_eq!(evaluate(&compile(&json!("{{ $now.toISO() }}"))?, &scope)?, Outcome::NeedsScript(vec!["$now.toISO()".into()]));
    assert!(compile(&json!("{{ unterminated ")).is_err());
    Ok(())
}

#[test]
fn render_substitutes_script_results_in_order() -> Result<()> {
    let compiled = compile(&json!("{{ $now }} and {{ $today }}"))?;
    let scope = Scope { json: None, nodes: &BTreeMap::new(), parameters: &json!({}), now_ms: 0, execution_id: "e", workflow_name: "W" };
    assert_eq!(render(&compiled, &scope, &[json!(1), json!(2)])?, json!("1 and 2"));
    Ok(())
}
```

- [x] **Step 2: Run test to verify it fails**

Run: `rtk cargo test --locked -p workflow_core expressions_ render_substitutes`
Expected: FAIL — module missing.

- [x] **Step 3: Implement**

Parse for `{{`/`}}` pairs; whitespace-only template collapses to the bare value when the template is a single expression with no surrounding text. Recognise a path grammar (`$json`, `$node["Name"].json`, `.key`, `[n]`, `["key"]`) and treat anything else as `Script`. `$now`, `$today`, `$random`, `$items()`, `$parameter`, `$workflow`, `$execution`, `$getWorkflowStaticData` and any operator always become `Script`. Unbalanced delimiters, an empty expression and a path index on a non-array are errors naming the expression.

- [x] **Step 4: Run test to verify it passes**

Run: `rtk cargo test --locked -p workflow_core expressions_ render_substitutes`
Expected: PASS, 2 tests.

- [x] **Step 5: Commit**

```bash
git add crates/workflow_core/src/expression.rs crates/workflow_core/src/workflow_core.rs
git commit -m "Compile and evaluate n8n-style expressions"
```

---

### Task 5: Native core-node transforms

**Files:**
- Create: `crates/workflow_core/src/nodes.rs`
- Modify: `crates/workflow_core/src/workflow_core.rs`
- Test: `crates/workflow_core/src/nodes.rs`

**Interfaces:**
- Produces:
  - `pub struct RunContext { pub now_ms: i64, pub execution_id: String, pub workflow_name: String, pub iteration: u32 }`
  - `pub enum Failure { Stop(anyhow::Error), Continue(anyhow::Error) }`
  - `pub fn run(node_type: &str, parameters: &serde_json::Value, inputs: &std::collections::BTreeMap<String, Items>, context: &RunContext) -> Result<Vec<NodeOutput>>` — inputs keyed by input port name (`in`, `in1`, `in2`…); a missing key is an empty input.
  - Handled types: `n8n-nodes-base.noOp`, `set`, `if`, `switch`, `merge`, `splitInBatches`, `manualTrigger`, `scheduleTrigger`, `webhook`, `stickyNote`, `executeWorkflow` (rejected with "nested workflows are not supported"), and Wu's own `context_file`, `db_query`, `harness_step`, `skill` markers (returned unchanged as pass-through for the runtime to execute).
- `if`/`switch`/`filter` return two or more outputs; `merge` returns one merged output; `splitInBatches` returns `done` and `loop` outputs.

- [x] **Step 1: Write the failing test**

```rust
#[test]
fn core_nodes_transform_items() -> Result<()> {
    let context = RunContext { now_ms: 0, execution_id: "e".into(), workflow_name: "W".into(), iteration: 0 };
    let inputs = vec![item(json!({"a":1})), item(json!({"a":5}))];
    let set = run("n8n-nodes-base.set", &json!({"values":{"string":[{"name":"b","value":"x"}]}}), &inputs, &context)?;
    assert_eq!(set[0].items[0].json["b"], json!("x"));
    let branch = run("n8n-nodes-base.if", &json!({"conditions":{"number":[{"value1":"={{ $json.a }}","operator":{"operation":"gt"},"value2":2}]}}), &inputs, &context)?;
    assert_eq!(branch[0].items.len(), 1);
    assert_eq!(branch[1].items.len(), 1);
    assert_eq!(branch[0].port, "out");
    assert_eq!(branch[1].port, "out1");
    let merged = run("n8n-nodes-base.merge", &json!({"mode":"append"}), &inputs, &context)?;
    assert_eq!(merged[0].items.len(), 2);
    let noop = run("n8n-nodes-base.noOp", &json!({}), &inputs, &context)?;
    assert_eq!(noop[0].items.len(), 2);
    assert!(run("n8n-nodes-base.executeWorkflow", &json!({}), &inputs, &context).is_err());
    Ok(())
}
```

- [x] **Step 2: Run test to verify it fails**

Run: `rtk cargo test --locked -p workflow_core core_nodes_transform_items`
Expected: FAIL — module missing.

- [x] **Step 3: Implement**

Resolve parameter values through Task 4 (`compile` then `evaluate`, deferring scripts: a script in a core-node parameter returns an error "expression needs the script worker" so a caller must pre-render). Implement `set` (string/number/boolean values, keep-only-set, dot notation), `if`/`filter` (number, string, boolean, date operators; the `combinator` `and`/`or`), `switch` (rules with output keys, fallback output), `merge` (append, merge-by-key, merge-by-position, choose-branch), `splitInBatches` (batch size from `batchSize`, input split into `loop` and remaining `done`), pass-through triggers and sticky notes. Return one `NodeOutput` per output port in declaration order.

- [x] **Step 4: Run test to verify it passes**

Run: `rtk cargo test --locked -p workflow_core core_nodes_transform_items`
Expected: PASS.

- [x] **Step 5: Commit**

```bash
git add crates/workflow_core/src/nodes.rs crates/workflow_core/src/workflow_core.rs
git commit -m "Run n8n core nodes natively in the coordinator"
```

---

### Task 6: Schema-aware catalog with typeVersion ranges and error outputs

**Files:**
- Modify: `crates/workflow_core/src/validation.rs`
- Test: same file (`mod tests`)

**Interfaces:**
- Produces:
  - `pub struct CredentialField { pub name: String, pub kind: CredentialFieldKind, pub required: bool }`
  - `pub enum CredentialFieldKind { Text, Secret, Url }`
  - `pub struct CredentialType { pub name: String, pub fields: Vec<CredentialField>, pub inject: Injection }`
  - `pub enum Injection { Header(String), Bearer, Basic, Query(String) }` — lives here so `workflow_core` stays free of runtime types; `workflow_runtime::broker` consumes it.
  - `pub struct NodeSchema { pub node_type: String, pub versions: std::ops::RangeInclusive<u32>, pub ports: Vec<Port>, pub credentials: Vec<String>, pub error_output: bool }`
  - `Catalog::register_node(schema: NodeSchema) -> Result<()>` (keeps `register` working for existing callers)
  - `Catalog::schema(&self, node: &Node) -> Option<&NodeSchema>`
  - `Catalog::resolve_version(&self, node_type: &str, version: f64) -> Option<&NodeSchema>`
  - `validate` returns `Err` naming `node.port` when a node's `type_version` is outside the declared range, and adds an `error` output port when `node.on_error == OnError::ErrorOutput` and the schema declares `error_output`.
  - `ExecutionPlan` gains `pub blocked: std::collections::HashSet<String>` for unresolved node ids.

- [x] **Step 1: Write the failing test**

```rust
#[test]
fn validate_versions_and_error_outputs() -> Result<()> {
    let mut catalog = Catalog::default();
    catalog.register_node(NodeSchema {
        node_type: "n8n-nodes-base.httpRequest".into(),
        versions: 3..=4,
        ports: crate::n8n_ports("httpRequest", 1),
        credentials: vec!["httpHeaderAuth".into()],
        error_output: true,
    })?;
    let mut graph = graph_with_node("httpRequest", 4.0);
    graph.nodes[0].on_error = OnError::ErrorOutput;
    assert!(validate(&graph, &catalog)?.blocked.is_empty());
    let plan = validate(&graph, &catalog)?;
    assert!(plan.graph.nodes[0].ports.iter().any(|p| p.name == "error"));
    graph.nodes[0].type_version = 2.0;
    let error = validate(&graph, &catalog).expect_err("old version");
    assert!(error.to_string().contains("httpRequest"));
    Ok(())
}
```

- [x] **Step 2: Run test to verify it fails**

Run: `rtk cargo test --locked -p workflow_core validate_versions_and_error_outputs`
Expected: FAIL — types missing.

- [x] **Step 3: Implement**

Keep `schemas` for the legacy `register` path; add `nodes: HashMap<String, NodeSchema>`. `check` consults `nodes` first, then `schemas`. Unresolved nodes (no schema, no registered version) are added to `blocked` and their outgoing edges are excluded from the plan instead of failing validation. Range check compares `type_version` as `f64` against the inclusive range.

- [x] **Step 4: Run test to verify it passes**

Run: `rtk cargo test --locked -p workflow_core validate_versions_and_error_outputs`
Expected: PASS.

- [x] **Step 5: Commit**

```bash
git add crates/workflow_core/src/validation.rs
git commit -m "Validate node versions, credentials and error outputs"
```

---

### Task 7: Route outputs, error outputs and continue-on-fail through the scheduler

**Files:**
- Modify: `crates/workflow_core/src/scheduler.rs`, `crates/workflow_core/src/validation.rs`
- Test: `crates/workflow_core/src/scheduler.rs`

**Interfaces:**
- `RunEvent::Succeeded` gains `pub error: bool` (the attempt failed but the node's `on_error` allowed continuing).
- `Command::Dispatch(Attempt)` unchanged; `Attempt` gains `pub output_ports: Vec<String>` copied from the plan so a worker knows the port names it must fill.
- `Scheduler::advance` routes a succeeded attempt's outputs by port: `out`/`outN` select the matching `EdgeBranch::Always` edges, `error` selects edges whose `from.port == "error"`; an attempt with `error: true` and `OnError::Stop` behaves exactly like `Failed`.
- `RunEvent::Failed` with a node whose `retry_on_fail` is set and whose attempt number is below 3 re-dispatches instead of failing the run; `Command::Dispatch` carries the incremented attempt number.
- `pub fn port_branch(port: &str) -> Option<u32>` — `out` → 0, `outN` → N, `error` → `None`.

- [x] **Step 1: Write the failing test**

```rust
#[test]
fn error_output_continues_and_routes() -> Result<()> {
    let plan = plan_with_error_output();
    let mut scheduler = Scheduler::new(Uuid::new_v4(), plan)?;
    let dispatched = scheduler.advance(RunEvent::Start, 4)?;
    let first = dispatch_id(&dispatched, "http");
    let commands = scheduler.advance(
        RunEvent::Succeeded { attempt: first, condition: None, outputs: vec![], error: true },
        4,
    )?;
    assert!(commands.iter().any(|c| matches!(c, Command::Dispatch(a) if a.node == "recover")));
    assert!(!commands.iter().any(|c| matches!(c, Command::Dispatch(a) if a.node == "success")));
    Ok(())
}

#[test]
fn stop_on_error_fails_run() -> Result<()> {
    let plan = plan_with_error_output_stop();
    let mut scheduler = Scheduler::new(Uuid::new_v4(), plan)?;
    let dispatched = scheduler.advance(RunEvent::Start, 4)?;
    let first = dispatch_id(&dispatched, "http");
    let commands = scheduler.advance(
        RunEvent::Succeeded { attempt: first, condition: None, outputs: vec![], error: true },
        4,
    )?;
    assert!(matches!(commands.last(), Some(Command::Finish(RunStatus::Failed))));
    Ok(())
}

#[test]
fn retry_on_fail_redispatches_up_to_three() -> Result<()> {
    let plan = plan_with_retry("http", 3);
    let mut scheduler = Scheduler::new(Uuid::new_v4(), plan)?;
    let dispatched = scheduler.advance(RunEvent::Start, 4)?;
    let mut attempt = dispatch_id(&dispatched, "http");
    for expected in 2..=3 {
        let commands = scheduler.advance(RunEvent::Failed(attempt), 4)?;
        attempt = dispatch_id(&commands, "http");
        assert_eq!(attempt_number(&commands), expected);
    }
    let commands = scheduler.advance(RunEvent::Failed(attempt), 4)?;
    assert!(matches!(commands.last(), Some(Command::Finish(RunStatus::Failed))));
    Ok(())
}
```

- [x] **Step 2: Run test to verify it fails**

Run: `rtk cargo test --locked -p workflow_core error_output_continues stop_on_error_fails retry_on_fail`
Expected: FAIL — `RunEvent::Succeeded` has no `error` field.

- [x] **Step 3: Implement**

Add the field with `#[serde(default)]`. In `advance`, when `error` is true and the node's policy is `Stop`, reuse the existing failure path; otherwise treat as success with the `error` port selected. Update every existing `RunEvent::Succeeded` construction in `crates/` and `components/` to pass `error: false`.

- [x] **Step 4: Run test to verify it passes**

Run: `rtk cargo test --locked -p workflow_core`
Expected: PASS, including the existing scheduler tests.

- [x] **Step 5: Commit**

```bash
git add crates/workflow_core/src/scheduler.rs crates/workflow_core/src/validation.rs
git commit -m "Route node error outputs through the scheduler"
```

---

### Task 8: Store credentials and broker scoped HTTP from nodes

**Files:**
- Create: `crates/workflow_runtime/src/credentials.rs`, `crates/workflow_runtime/src/broker.rs`
- Modify: `crates/workflow_runtime/src/workflow_runtime.rs`, `crates/workflow_runtime/src/store.rs`
- Test: `crates/workflow_runtime/src/broker.rs`

**Interfaces:**
- Produces:
  - `pub struct CredentialType { pub name: String, pub fields: Vec<CredentialField>, pub inject: Injection }` (re-export of the `workflow_core` type)
  - `pub struct Credential { pub id: Uuid, pub profile: Uuid, pub kind: String, pub values: std::collections::BTreeMap<String, String> }` (values read through the existing secret storage, never logged)
  - `pub struct Broker { ... }` with `pub fn new(root: &Path, profile: Uuid) -> Result<Self>`, `pub fn allow(&mut self, endpoint: AllowedEndpoint)`, `pub async fn request(&self, request: BrokerRequest, scope: Scope) -> Result<BrokerResponse>`
  - `pub struct BrokerRequest { pub method: String, pub url: String, pub headers: Vec<(String, String)>, pub body: Option<Vec<u8>>, pub credential: Option<Uuid> }`
  - `pub struct BrokerResponse { pub status: u16, pub headers: Vec<(String, String)>, pub body: Vec<u8> }`
  - `pub struct AllowedEndpoint { pub scheme: String, pub host: String, pub port: u16 }`
- Store table: `CREATE TABLE IF NOT EXISTS credentials (id BLOB PRIMARY KEY, profile BLOB NOT NULL, kind TEXT NOT NULL, values TEXT NOT NULL)`.

- [x] **Step 1: Write the failing test**

```rust
#[tokio::test]
async fn broker_refuses_unlisted_hosts_and_never_leaks_secret() -> Result<()> {
    let root = tempfile::tempdir()?;
    let profile = Uuid::new_v4();
    let mut broker = Broker::new(root.path(), profile)?;
    broker.allow(AllowedEndpoint { scheme: "http".into(), host: "127.0.0.1".into(), port: 9 });
    let scope = Scope { profile, workspace: Uuid::new_v4() };
    let error = broker
        .request(BrokerRequest { method: "GET".into(), url: "http://example.com/x".into(), headers: vec![], body: None, credential: None }, scope)
        .await
        .expect_err("unlisted host");
    assert!(error.to_string().contains("allowlist"));
    let error = broker
        .request(BrokerRequest { method: "GET".into(), url: "http://127.0.0.1:9/x".into(), headers: vec![], body: None, credential: None }, Scope { profile: Uuid::new_v4(), workspace: scope.workspace })
        .await
        .expect_err("wrong profile");
    assert!(error.to_string().contains("profile"));
    assert!(!format!("{broker:?}").contains("secret"));
    Ok(())
}
```

- [x] **Step 2: Run test to verify it fails**

Run: `rtk cargo test --locked -p workflow_runtime broker_refuses`
Expected: FAIL — modules missing.

- [x] **Step 3: Implement**

Parse the URL, reject non-`http`/`https` schemes, hosts outside the profile allowlist, ports outside the allowlist, and any `Host`/`Authorization`/`Cookie` header supplied by node code (the broker sets them). Follow no redirects. Cap body at 8 MiB and timeout at 30 s. Resolve the credential through `credentials::Store`, apply the injection to the outbound request, and never copy the secret into the response or any error message. Redact `authorization`, `cookie` and `set-cookie` from the returned headers.

- [x] **Step 4: Run test to verify it passes**

Run: `rtk cargo test --locked -p workflow_runtime broker_refuses`
Expected: PASS.

- [x] **Step 5: Commit**

```bash
git add crates/workflow_runtime/src/credentials.rs crates/workflow_runtime/src/broker.rs crates/workflow_runtime/src/workflow_runtime.rs crates/workflow_runtime/src/store.rs
git commit -m "Broker node HTTP through profile-scoped credentials"
```

---

### Task 9: Durable per-workflow static data

**Files:**
- Create: `crates/workflow_runtime/src/static_data.rs`
- Modify: `crates/workflow_runtime/src/store.rs`, `crates/workflow_runtime/src/workflow_runtime.rs`
- Test: `crates/workflow_runtime/src/static_data.rs`

**Interfaces:**
- Produces:
  - `pub struct StaticData { ... }` with `pub async fn open(store: &Store) -> Result<Self>`, `pub async fn read(&self, workflow: Uuid, profile: Uuid) -> Result<serde_json::Value>`, `pub async fn write(&self, workflow: Uuid, profile: Uuid, value: serde_json::Value) -> Result<()>`
- Table: `CREATE TABLE IF NOT EXISTS static_data (workflow BLOB NOT NULL, profile BLOB NOT NULL, value TEXT NOT NULL, PRIMARY KEY(workflow, profile))`.

- [x] **Step 1: Write the failing test**

```rust
#[tokio::test]
async fn static_data_is_partitioned_and_rejects_secrets() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::open(&root.path().join("runs.sqlite")).await?;
    let data = StaticData::open(&store).await?;
    let workflow = Uuid::new_v4();
    let personal = Uuid::new_v4();
    let company = Uuid::new_v4();
    data.write(workflow, personal, json!({"cursor": 5})).await?;
    assert_eq!(data.read(workflow, personal).await?, json!({"cursor": 5}));
    assert_eq!(data.read(workflow, company).await?, json!({}));
    assert!(data.write(workflow, personal, json!({"apiKey":"abc"})).await.is_err());
    Ok(())
}

#[tokio::test]
async fn static_data_survives_reopen() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("runs.sqlite");
    let workflow = Uuid::new_v4();
    let profile = Uuid::new_v4();
    {
        let store = Store::open(&path).await?;
        StaticData::open(&store).await?.write(workflow, profile, json!({"k":1})).await?;
    }
    let store = Store::open(&path).await?;
    assert_eq!(StaticData::open(&store).await?.read(workflow, profile).await?, json!({"k":1}));
    Ok(())
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `rtk cargo test --locked -p workflow_runtime static_data`
Expected: FAIL — module missing.

- [x] **Step 3: Implement**

Reject keys matching `(?i)(secret|token|password|apikey|api_key|credential)` and values over 1 MiB. Reads default to `{}`. Writes use one `INSERT … ON CONFLICT DO UPDATE` inside the existing pool.

- [x] **Step 4: Run test to verify it passes**

Run: `rtk cargo test --locked -p workflow_runtime static_data`
Expected: PASS, 2 tests.

- [x] **Step 5: Commit**

```bash
git add crates/workflow_runtime/src/static_data.rs crates/workflow_runtime/src/store.rs crates/workflow_runtime/src/workflow_runtime.rs
git commit -m "Persist per-workflow static data by profile"
```

---

### Task 10: Execute native core nodes and Wu nodes in the coordinator

**Files:**
- Modify: `crates/workflow_runtime/src/worker.rs`, `crates/workflow_runtime/src/coordinator.rs`
- Test: `crates/workflow_runtime/src/worker.rs` (`mod tests`)

**Interfaces:**
- Consumes: `workflow_core::nodes::run`, `items`, `expression`, `static_data::StaticData`, `broker::Broker`.
- Produces:
  - `Service::Core { broker: Broker, static_data: StaticData, now_ms: i64 }`
  - `Worker::run_core(&self, attempt: &Attempt, inputs: Items) -> Result<Vec<NodeOutput>>`
  - `runtime_catalog()` registers a `NodeSchema` for every supported `n8n-nodes-base.*` type with its version range.
- Artifacts: each `NodeOutput` is written as one artifact of MIME `application/json` holding `{ "items": [...] }`; `Attempt.output_ports` names them.

- [x] **Step 1: Write the failing test**

```rust
#[tokio::test]
async fn core_nodes_run_without_worker_ipc() -> Result<()> {
    let fixture = Fixture::new()?;
    let outputs = fixture
        .run_core(
            "n8n-nodes-base.set",
            json!({"values":{"string":[{"name":"b","value":"x"}]}}),
            vec![item(json!({"a":1}))],
        )
        .await?;
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0].port, "out");
    assert_eq!(outputs[0].items[0].json["b"], json!("x"));
    Ok(())
}

#[tokio::test]
async fn core_expression_with_script_requires_the_script_worker() -> Result<()> {
    let fixture = Fixture::new()?;
    let error = fixture
        .run_core("n8n-nodes-base.set", json!({"values":{"string":[{"name":"b","value":"={{ $now }}"}]}}), vec![item(json!({}))])
        .await
        .expect_err("script");
    assert!(error.to_string().contains("script"));
    Ok(())
}
```

- [x] **Step 2: Run test to verify it fails**

Run: `rtk cargo test --locked -p workflow_runtime core_nodes_run core_expression_with_script`
Expected: FAIL — `Service::Core` missing.

- [x] **Step 3: Implement**

`run_core` resolves each `Item`'s expressions against a `Scope` built from the attempt's input ports and `StaticData`, then calls `nodes::run`, then writes artifacts. When a node declares `always_output_data` and `nodes::run` returns an empty item list, emit one empty item `{}` on the first output. Add `Service::Core` to `authorize()` for any node type with a registered native schema and `Trust::Trusted`. Keep the existing `bun`, adapter and harness paths untouched.

- [x] **Step 4: Run test to verify it passes**

Run: `rtk cargo test --locked -p workflow_runtime`
Expected: PASS, existing tests included.

- [x] **Step 5: Commit**

```bash
git add crates/workflow_runtime/src/worker.rs crates/workflow_runtime/src/coordinator.rs
git commit -m "Execute native core nodes in the coordinator"
```

---

### Task 11: Write the n8n-layout prototype and get approval

**Files:**
- Create: `docs/specs/2026-12-16-n8n-workflow.html`
- Modify: `docs/specs/2026-12-16-n8n-workflow-design.md` (link the prototype)

**Interfaces:**
- Consumes: nothing from code.
- Produces: an approved prototype; every later UI task compares against it.

- [x] **Step 1: Build the prototype**

Static HTML/CSS/JS, offline, no build step. Wu theme tokens sampled from `components/theme`. Screens: canvas with n8n node cards and wires, left add-node palette with search and categories, right node detail panel with Parameters/Input/Output tabs and a Settings section, top bar with name/save/run/editor-executions switch, executions list with per-node input/output inspection, credential editor generated from a sample schema, import/export dialog, unresolved-node state, error output port, running/waiting/failed/skipped states, reduced-motion variant, compact and comfortable density.

- [x] **Step 2: Present it and wait**

Open the file for the user, list what to check, and stop. Do not edit native UI until the user approves. Record the approval date and any requested changes in the design doc.

- [x] **Step 3: Commit**

```bash
git add docs/specs/2026-12-16-n8n-workflow.html docs/specs/2026-12-16-n8n-workflow-design.md
git commit -m "Add n8n-layout workflow prototype"
```

---

### Task 12: Replace the workflow panel with the n8n layout

**Files:**
- Create: `components/pages/ai_workflow/src/panel/n8n.rs`
- Modify: `components/pages/ai_workflow/src/panel.rs`, `components/pages/ai_workflow/src/ai_workflow.rs`
- Test: `components/pages/ai_workflow/src/panel/n8n.rs`

**Interfaces:**
- Produces:
  - `pub enum Tab { Editor, Executions }`
  - `pub struct WorkflowShell { pub tab: Tab, pub palette_open: bool, pub palette_query: String, pub selected: Option<String>, pub ndv_tab: NdvTab }`
  - `pub enum NdvTab { Parameters, Input, Output, Settings }`
  - `pub fn render_shell(...) -> impl IntoElement`
  - Commands: `ai_workflow::TogglePalette`, `ai_workflow::ToggleExecutions` registered alongside the existing three.
- Legacy `BuilderState` stays for the old editor; the new shell is selected when the installed package declares `api_version = 2`.

- [x] **Step 1: Write the failing test**

```rust
#[gpui::test]
async fn shell_switches_tabs_and_filters_palette(cx: &mut TestAppContext) {
    let shell = init_shell(cx);
    shell.update(cx, |shell, cx| {
        shell.set_tab(Tab::Executions, cx);
        assert_eq!(shell.tab, Tab::Executions);
        shell.open_palette(cx);
        shell.set_palette_query("http", cx);
        assert!(shell.palette_matches().iter().all(|node| node.contains("http")));
        assert!(!shell.palette_matches().is_empty());
        shell.select("n1".into(), cx);
        shell.set_ndv_tab(NdvTab::Output, cx);
        assert_eq!(shell.ndv_tab, NdvTab::Output);
    });
}
```

- [x] **Step 2: Run test to verify it fails**

Run: `rtk cargo test --locked -p ai_workflow shell_switches_tabs`
Expected: FAIL — module missing.

- [x] **Step 3: Implement**

Render the shell from `ui` primitives: top bar, palette, canvas slot, NDV slot. Palette entries come from the catalog so native and community nodes appear together. Keyboard: `A` opens the palette, arrows and Enter add, `Escape` closes, `Tab` cycles nodes, `Home` fits, `Cmd/Ctrl+Enter` runs, `S` stops. Keep focus handles and the existing cancellation wiring.

- [x] **Step 4: Run test to verify it passes**

Run: `rtk cargo test --locked -p ai_workflow shell_switches_tabs`
Expected: PASS.

- [x] **Step 5: Commit**

```bash
git add components/pages/ai_workflow/src/panel/n8n.rs components/pages/ai_workflow/src/panel.rs components/pages/ai_workflow/src/ai_workflow.rs
git commit -m "Replace the workflow panel with the n8n layout"
```

---

### Task 13: Node detail panel with parameters, input and output

**Files:**
- Modify: `components/pages/ai_workflow/src/panel/n8n.rs`
- Test: same file

**Interfaces:**
- Produces:
  - `pub struct NdvState { pub node: String, pub form: ParameterForm, pub error: Option<SharedString> }`
  - `pub fn build_parameter_form(node: &Node, schema: &NodeSchema) -> ParameterForm`
  - `pub fn input_items(shell: &WorkflowShell, node: &str) -> Option<Vec<Item>>`
  - `pub fn output_items(shell: &WorkflowShell, node: &str) -> Option<Vec<Item>>`
  - `pub fn render_credential_form(kind: &CredentialType) -> impl IntoElement`
  - `pub fn execution_rows(&self) -> Vec<ExecutionRow>` with `pub struct ExecutionRow { pub run: Uuid, pub status: RunStatus, pub started_ms: i64, pub duration_ms: i64 }`
  - `pub fn node_steps(&self, run: Uuid) -> Vec<(String, RunStatus, Option<Vec<Item>>, Option<Vec<Item>>)>` — node label, status, input items, output items.

- [x] **Step 1: Write the failing test**

```rust
#[gpui::test]
async fn ndv_shows_unresolved_node_and_input_output(cx: &mut TestAppContext) {
    let shell = init_shell(cx);
    shell.update(cx, |shell, cx| {
        shell.select("unknown".into(), cx);
        let state = shell.ndv_state().expect("ndv");
        assert!(state.error.is_some());
        assert!(shell.ndv_input_is_available("unknown"));
        shell.set_node_output("unknown", vec![item(json!({"ok":true}))], cx);
        assert_eq!(shell.ndv_output("unknown").unwrap()[0].json["ok"], json!(true));
    });
}
```

- [x] **Step 2: Run test to verify it fails**

Run: `rtk cargo test --locked -p ai_workflow ndv_shows_unresolved`
Expected: FAIL — NDV missing.

- [x] **Step 3: Implement**

Parameters render as a form driven by the node schema's parameter descriptions; an unresolved node shows its raw JSON read-only with the reason. Input/Output tabs show items as pretty JSON with a table/list toggle, plus binary references as names and MIME types only. Settings shows `onError`, `retryOnFail`, `alwaysOutputData`, credential selector and notes. The credential form is generated from `CredentialType::fields` with secrets masked. The Executions tab lists runs with status and duration and expands a run into its node steps with input and output items.

- [x] **Step 4: Run test to verify it passes**

Run: `rtk cargo test --locked -p ai_workflow ndv_shows_unresolved`
Expected: PASS.

- [x] **Step 5: Pin the executions view**

Add `executions_list_shows_status_and_node_items`: seed two runs, assert `execution_rows()` returns them newest first with their status, and `node_steps(run)` returns each node with its input and output items. Run `rtk cargo test --locked -p ai_workflow executions_list` and require PASS.

- [x] **Step 6: Commit**

```bash
git add components/pages/ai_workflow/src/panel/n8n.rs
git commit -m "Add the node detail panel with parameters and items"
```

---

### Task 14: Import, export and upgrade through the UI

**Files:**
- Modify: `components/pages/ai_workflow/src/graph.rs`, `components/pages/ai_workflow/src/panel/n8n.rs`
- Test: `components/pages/ai_workflow/src/graph.rs`

**Interfaces:**
- Produces:
  - `pub fn import_n8n(dir: &Path, profile: Uuid, bytes: &[u8]) -> Result<PathBuf>`
  - `pub fn export_n8n(graph: &GraphV2) -> Result<Vec<u8>>`
  - `pub fn upgrade_to_n8n(path: &Path, profile: Uuid) -> Result<GraphV2>` — preview, backup to `.v1.bak`/`.v2.bak`, atomic replace, rollback on failure.
  - `pub enum ImportReport { Ok, Unresolved(Vec<String>), Blocked(Vec<String>) }`

- [x] **Step 1: Write the failing test**

```rust
#[test]
fn n8n_import_upgrade_and_export_keep_data() -> Result<()> {
    let root = tempfile::tempdir()?;
    let profile = Uuid::new_v4();
    let path = import_n8n(root.path(), profile, br#"{"name":"W","nodes":[{"parameters":{"a":1},"type":"community.missing","typeVersion":1,"position":[0,0],"id":"n"}],"connections":{}}"#)?;
    let original = std::fs::read(&path)?;
    assert!(matches!(import_report(&path, profile)?, ImportReport::Unresolved(ref ids) if ids == &["n"]));
    let graph = upgrade_to_n8n(&path, profile)?;
    assert_eq!(graph.nodes[0].parameters["a"], json!(1));
    assert!(path.with_extension("v1.bak").exists() || path.with_extension("v2.bak").exists());
    let exported = export_n8n(&graph)?;
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&exported)?["nodes"][0]["parameters"]["a"], json!(1));
    let mut lossy = graph.clone();
    lossy.edges.push(Edge { id: "x".into(), from: Endpoint { node: "n".into(), port: "out".into() }, to: Endpoint { node: "n".into(), port: "in".into() }, branch: EdgeBranch::Always, kind: EdgeKind::Bidi { initiator: "n".into(), max_turns: 1, timeout_ms: 1 } });
    assert!(export_n8n(&lossy).is_err());
    std::fs::write(&path, br#"{"version":9,"name":"future"}"#)?;
    assert!(upgrade_to_n8n(&path, profile).is_err());
    assert_eq!(std::fs::read(&path)?, br#"{"version":9,"name":"future"}"#);
    let _ = original;
    Ok(())
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `rtk cargo test --locked -p ai_workflow n8n_import_upgrade`
Expected: FAIL — functions missing.

- [x] **Step 3: Implement**

Reuse the existing `lock_directory`, `atomic_write`, `BackupScope` and preview/confirm machinery from `graph.rs`. Import writes the n8n file into the workflows directory under its `wu.id` or a fresh UUID. Export refuses Wu-only edges and names them. Upgrade from v1 and v2 writes the n8n form only after confirmation. The UI adds Import, Export and Upgrade to the top bar, showing the `ImportReport` before enabling Run.

- [x] **Step 4: Run test to verify it passes**

Run: `rtk cargo test --locked -p ai_workflow n8n_import_upgrade`
Expected: PASS.

- [x] **Step 5: Commit**

```bash
git add components/pages/ai_workflow/src/graph.rs components/pages/ai_workflow/src/panel/n8n.rs
git commit -m "Import, export and upgrade n8n workflows"
```

---

### Task 15: Install and run a community node through the Bun shim

**Files:**
- Create: `extensions/workflow-builder/n8n-shim/index.ts`, `extensions/workflow-builder/n8n-shim/API.md`, `crates/workflow_runtime/src/community.rs`
- Modify: `crates/workflow_runtime/src/bun.rs`, `crates/workflow_runtime/src/worker.rs`, `crates/workflow_runtime/src/workflow_runtime.rs`
- Test: `crates/workflow_runtime/src/community.rs`

**Interfaces:**
- Produces:
  - `pub struct PackageManifest { pub name: String, pub version: String, pub api_version: u32, pub nodes: Vec<PackageNode>, pub credentials: Vec<CredentialType> }`
  - `pub struct PackageNode { pub name: String, pub kind: String }` — `kind` is the n8n node `type` string.
  - `pub fn install(dir: &Path, profile: Uuid) -> Result<PackageManifest>` — reads `package.json`, computes a SHA-256 over every file, rejects symlinks, `..` paths and a missing manifest.
  - `pub fn resolve(dir: &Path, profile: Uuid, node_type: &str) -> Result<InstalledNode>`
  - Bridge protocol: newline-delimited JSON on stdout, messages `{"request":{"method":"http","url":…,"credential":…}}` → `{"response":{…}}`, `{"log":…}`, `{"result":{"outputs":[[{json}]]}}`.
  - `bun::run_community(&self, job: Job, cancel: CancellationToken) -> Result<Vec<NodeOutput>>`
- Shim surface (documented in `API.md`, written independently): `IExecuteFunctions.getInputData`, `getNodeParameter`, `getCredentials`, `getNode`, `helpers.httpRequest`, `helpers.returnJsonArray`, `helpers.constructExecutionMetaData`, `this.helpers.prepareBinaryData` (rejected), `INodeExecutionData`, `NodeOperationError`, `NodeApiError`.
- The `n8n-nodes-base.code` node uses the same sandbox and shim: its `jsCode` runs with `items`, `$input.all()`, `$json`, `$node` and returns items. `pythonCode` is rejected with "Python code nodes are not supported".

- [x] **Step 1: Write the failing test**

```rust
#[test]
fn community_install_rejects_traversal_and_records_digest() -> Result<()> {    let root = tempfile::tempdir()?;
    let profile = Uuid::new_v4();
    let package = root.path().join("pkg");
    std::fs::create_dir_all(package.join("dist"))?;
    std::fs::write(package.join("package.json"), br#"{"name":"n8n-nodes-fixture","version":"1.0.0","n8n":{"n8nNodesApiVersion":1,"nodes":["dist/Fixture.node.js"],"credentials":[]}}"#)?;
    std::fs::write(package.join("dist/Fixture.node.js"), "module.exports = {}")?;
    let manifest = install(&package, profile)?;
    assert_eq!(manifest.nodes.len(), 1);
    let resolved = resolve(root.path(), profile, &manifest.nodes[0].kind)?;
    assert_eq!(resolved.digest.len(), 64);
    std::fs::write(package.join("dist/Fixture.node.js"), "module.exports = {changed:true}")?;
    assert!(resolve(root.path(), profile, &manifest.nodes[0].kind).is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/etc/passwd", package.join("dist/leak.js"))?;
        assert!(install(&package, profile).is_err());
    }
    Ok(())
}
```

- [x] **Step 2: Run test to verify it fails**

Run: `rtk cargo test --locked -p workflow_runtime community_install_rejects`
Expected: FAIL — module missing.

- [x] **Step 3: Implement**

Install copies the package into the profile directory with `0o700`/`0o444` permissions, records the digest per node in the store, and rejects a changed file at resolve time. Extend `bun.rs` to mount the installed package read-only at `/input/package`, preload `n8n-shim/index.ts`, keep `--network=none`, and add the stdout JSON-line bridge. A `http` request is forwarded to the coordinator over the existing dispatch reply channel (the `DispatchReply::Query` path already used for the database host), which calls `Broker::request`. Shim code and any HTTP bridge live outside the sandbox; the container never gets a socket. Reject `prepareBinaryData`, filesystem helpers and any helper not listed in `API.md` with a named capability error.

- [x] **Step 4: Run test to verify it passes**

Run: `rtk cargo test --locked -p workflow_runtime community_install_rejects`
Expected: PASS.

- [x] **Step 5: Pin cancel and late results**

Add `community_cancel_kills_container_and_drops_late_output`: start `run_community` with a fake docker launcher that sleeps, cancel the token, assert `WorkerError::Canceled`, assert the cleanup command ran, and assert no artifact was written for the attempt. Run `rtk cargo test --locked -p workflow_runtime community_cancel` and require PASS.

- [x] **Step 6: Commit**

```bash
git add extensions/workflow-builder/n8n-shim crates/workflow_runtime/src/community.rs crates/workflow_runtime/src/bun.rs crates/workflow_runtime/src/worker.rs crates/workflow_runtime/src/workflow_runtime.rs
git commit -m "Run installed community nodes through the Bun shim"
```

---

### Task 16: Hold the frame budget on the rewritten canvas

**Files:**
- Modify: `components/pages/ai_workflow/src/canvas_view.rs`, `components/pages/ai_workflow/src/minimap.rs`, `components/pages/ai_workflow/src/performance.rs`, `components/pages/ai_workflow/benches/workflow_frames.rs`
- Test: `components/pages/ai_workflow/src/performance.rs`

**Interfaces:**
- Produces:
  - `pub fn frame_fixture(nodes: usize, edges: usize, active: usize) -> GraphV2`
  - `pub fn apply_event_batch(&mut self, batch: &[RunEvent])` — coalesces to one notify per frame
  - `pub struct FrameReport { pub p95_ms: f32, pub idle_redraws: u32, pub peak_rss: u64 }`
- Target: `frame_fixture(500, 750, 20)` holds p95 ≤ 16.7 ms in a release build; idle redraws are 0.

- [x] **Step 1: Write the failing test**

```rust
#[gpui::test]
async fn workflow_frame_budget_holds_for_large_graphs(cx: &mut TestAppContext) {
    let (graph, idle) = budget_fixture(cx).await;
    assert_eq!(graph.nodes.len(), 500);
    assert_eq!(graph.edges.len(), 750);
    assert_eq!(idle, 0);
}
```

- [x] **Step 2: Run test to verify it fails**

Run: `rtk cargo test --locked -p ai_workflow workflow_frame_budget`
Expected: FAIL — fixture and coalescing missing.

- [x] **Step 3: Implement and measure**

Profile before changing anything. Then apply the smallest changes that hold the budget: retain node card layout and text runs, cull offscreen nodes before shaping, batch run events into one frame notification, draw wires without per-frame path allocation, and stop idle animation when reduced motion is set. Record a 30-second pan/zoom replay at 500/750/20 and at 60/90/20, compact and comfortable, reduced motion on, in a **release** build on the reference desktop, plus the instrumented harness number for comparison with the previous 32 ms result.

- [x] **Step 4: Run test to verify it passes**

Run: `rtk cargo test --locked -p ai_workflow workflow_frame_budget`
Expected: PASS.

- [x] **Step 5: Commit**

```bash
git add components/pages/ai_workflow/src/canvas_view.rs components/pages/ai_workflow/src/minimap.rs components/pages/ai_workflow/src/performance.rs components/pages/ai_workflow/benches/workflow_frames.rs
git commit -m "Hold the frame budget on the workflow canvas"
```

---

### Task 17: Verify the branch and update the guides

**Files:**
- Modify: `docs/ARCHITECTURE.md`, `docs/DOMAIN.md`, `docs/DESIGN.md`, `docs/storybook.html`, `docs/specs/2026-12-16-n8n-workflow-design.md`

**Interfaces:**
- Consumes: every earlier task.
- Produces: recorded evidence and updated guides.

- [x] **Step 1: Update only lasting facts**

Ownership rows for `n8n.rs`, `items.rs`, `expression.rs`, `nodes.rs`, `broker.rs`, `credentials.rs`, `community.rs`, `static_data.rs` and the shim. New domain terms: item, expression, node version, community package, credential type, static data, unresolved node, error output. Storybook entries for the new panel, NDV, executions view and credential form.

- [ ] **Step 2: Run package checks**

Run for each touched package: `rtk cargo fmt -p "$package" -- --check`, `rtk cargo check --locked -p "$package"`, `rtk cargo test --locked -p "$package"`, `rtk ./script/clippy -p "$package"`. Record passed, failed and skipped counts and direct consumer coverage (`rtk cargo tree -i <package>`).

- [ ] **Step 3: Run the repository verification**

Run: `rtk ./script/verify targeted --base "$BASE"` with `BASE` the confirmed fork point, then `rtk ./script/verify full --base "$BASE"` for the workspace-wide changes. Record exit codes and any omissions.

- [ ] **Step 4: Walk the native app**

Run `rtk cargo run --locked -p wu --bin wu` on a disposable profile and exercise: import a real n8n workflow, unresolved node, edit parameters, run, error output, executions view, credential form, import/export, upgrade a v1 workflow with backup, cancel a running Code node, reduced motion, both densities, enlarged text.

- [x] **Step 5: Close the carried-over gaps or list them**

Re-run the ComfyUI image/video smoke run, the installed packaging checks on macOS/Windows/Linux, and the native walkthrough items carried from the superseded plan. Mark each done with evidence or leave it listed as an open gap with its reason.

- [x] **Step 6: Commit**

```bash
git add docs/ARCHITECTURE.md docs/DOMAIN.md docs/DESIGN.md docs/storybook.html docs/specs/2026-12-16-n8n-workflow-design.md
git commit -m "Document and verify the n8n workflow rewrite"
```

Keep this plan active on FAIL, PARTIAL or missing evidence. Follow the repository finish step only when `docs/README.md#definition-of-done` is satisfied. Never auto-publish or integrate.

---

## Evidence index

| Area | Task | Evidence |
| --- | --- | --- |
| File model and round-trip | 1–2 | `57fc49de..c4abcd57`; `workflow_core` 25 then 35 passed; RED was a compile failure on the missing `Document::N8n` and `to_graph`/`from_graph`. |
| Items and expressions | 3–4 | `c4abcd57..eafa6cbe`; `workflow_core` 36 then 40 passed; RED compile failures (26 errors for expressions). |
| Native core nodes and routing | 5–7 | `eafa6cbe..ba5ca1db`; `workflow_core` 58, 66 then 74 passed; Task 7 RED was 5 failing scheduler tests, and `workflow_runtime` lib 51 passed with only the five FFmpeg tests failing in the integration binaries. |
| Credentials, broker, static data | 8–10 | `ba5ca1db..e3bea13a`; `workflow_runtime` lib 66, 72 then 86 passed, `workflow_core` 85. Task 9 has no separate RED run, so its fail-first step stays unchecked. |
| Prototype approval | 11 | `410730f3`; the user approved the prototype on 2026-12-16 without changes. It was never run in a browser (Playwright is not installed). |
| UI shell, NDV, import/export | 12–14 | `5c06e5d2..ef6bcb3c`; `ai_workflow` 76, 88 then 95 passed, each with only the known `youtube` failure plus the mixed-directory defect later fixed in `04b37a6e`. Task 14 has no captured RED for its UI tests, so its fail-first step stays unchecked. |
| Community nodes and shim | 15 | `ef6bcb3c..8990e4bd`; `workflow_runtime` lib 117 passed. The cancel and late-result pin runs against a fake Docker launcher. The pinned image and Bun are unverified. |
| Frame budget | 16 | `8990e4bd..918601b8`; `release-fast` `ai_workflow` lib 122 passed, p95 about 7.9 ms at 500 nodes, 750 edges and 20 active transfers on the test window. |
| Guides and verification | 17 | `918601b8..93e7641b`, then `04b37a6e`, `8a6a8484` and the final-review fixes. `./script/verify targeted --base 2269240f` exits 1 with only environmental failures (no clippy, `wu` link, wasm32-wasip2, FFmpeg, `youtube`). The native walkthrough and the repository verification steps stay unchecked. |
