use std::collections::BTreeMap;

use editor::{Editor, EditorEvent};
use gpui::{
    AnyElement, App, Context, Entity, IntoElement, ParentElement, RenderOnce, SharedString, Styled,
    Subscription, Window, div, prelude::*, px,
};
use serde_json::Value;
use ui::{Button, ButtonStyle, LabelSize, Typography, prelude::*};
use uuid::Uuid;
use workflow_core::validation::{CredentialFieldKind, CredentialType, NodeSchema};
use workflow_core::{Item, Node, OnError, PortDirection, RunStatus};

use super::{NdvTab, ShellEvent, WorkflowShell};

/// Items shown per Input/Output pane; the rest collapse into a "N more" row.
pub(super) const MAX_DEPTH: usize = 6;
pub(super) const EDIT_LIMIT: usize = 2_000;
pub(super) const ITEM_WINDOW: usize = 50;
pub(super) const CELL_LIMIT: usize = 80;
pub(super) const TABLE_COLUMNS: usize = 8;
pub(super) const MASK: &str = "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemView {
    Json,
    Table,
    Schema,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParameterKind {
    Text,
    Number,
    Toggle,
    Json,
}

impl ParameterKind {
    pub(super) fn of(value: &Value) -> Self {
        match value {
            Value::String(_) => Self::Text,
            Value::Number(_) => Self::Number,
            Value::Bool(_) => Self::Toggle,
            _ => Self::Json,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParameterField {
    pub key: String,
    pub kind: ParameterKind,
    pub value: Value,
    /// Only values a single-line editor shows faithfully; the rest stay read-only.
    pub editable: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParameterForm {
    pub fields: Vec<ParameterField>,
    pub read_only: bool,
    /// Pretty parameters JSON, only for read-only (unresolved) nodes.
    pub raw: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NdvState {
    pub node: String,
    pub form: ParameterForm,
    pub error: Option<SharedString>,
}

/// `NodeSchema` carries no parameter descriptions yet, so the form follows the
/// stored parameter keys and value types.
pub fn build_parameter_form(node: &Node, _schema: &NodeSchema) -> ParameterForm {
    let fields = node
        .parameters
        .as_object()
        .map(|parameters| {
            parameters
                .iter()
                .map(|(key, value)| ParameterField {
                    key: key.clone(),
                    kind: ParameterKind::of(value),
                    value: value.clone(),
                    editable: is_editable(value),
                })
                .collect()
        })
        .unwrap_or_default();
    ParameterForm {
        fields,
        read_only: false,
        raw: None,
    }
}

pub(super) fn raw_parameter_form(parameters: &Value) -> ParameterForm {
    ParameterForm {
        fields: Vec::new(),
        read_only: true,
        raw: Some(truncate(
            &serde_json::to_string_pretty(&clip_strings(parameters)).unwrap_or_default(),
            20_000,
        )),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct NodeStep {
    pub node: String,
    pub label: String,
    pub status: RunStatus,
    pub input: Option<Vec<Item>>,
    pub output: Option<Vec<Item>>,
}

/// One finished or running execution. Fed by the owner of run history through
/// `WorkflowShell::set_runs`; the shell stores no secrets beyond what it is given.
#[derive(Clone, Debug, PartialEq)]
pub struct RunRecord {
    pub id: Uuid,
    pub status: RunStatus,
    pub started_ms: i64,
    pub finished_ms: i64,
    pub error: Option<String>,
    pub steps: Vec<NodeStep>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExecutionRow {
    pub run: Uuid,
    pub status: RunStatus,
    pub started_ms: i64,
    pub duration_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialChoice {
    pub id: Uuid,
    pub name: String,
    pub kind: String,
    /// Set when the credential points at a key another tool holds.
    pub linked: Option<LinkedState>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedState {
    pub tool: String,
    pub has_api_key: bool,
    pub allowed: bool,
}

/// A saved workflow reads back with rewritten `source` objects (keys the editor does not
/// model), which is no reason to rebuild the editor the user is typing in.
fn same_models_ignoring_source(
    left: &BTreeMap<String, Node>,
    right: &BTreeMap<String, Node>,
) -> bool {
    left.len() == right.len()
        && left.iter().all(|(id, node)| {
            right.get(id).is_some_and(|other| {
                let mut other = other.clone();
                other.source = node.source.clone();
                *node == other
            })
        })
}

pub(super) const STEP_DATA_UNAVAILABLE: &str = "Step data is not available for this run";

pub(super) fn is_editable(value: &Value) -> bool {
    match value {
        Value::String(text) => {
            !text.contains(['\n', '\r']) && text.chars().nth(EDIT_LIMIT).is_none()
        }
        Value::Number(_) | Value::Bool(_) => true,
        _ => false,
    }
}

pub(super) fn truncate(text: &str, limit: usize) -> String {
    let mut clipped: String = text.chars().take(limit).collect();
    if text.chars().nth(limit).is_some() {
        clipped.push('\u{2026}');
    }
    clipped
}

/// Bounds what the render thread pretty-prints: string length, array length,
/// object width and nesting depth, each with a visible "N more" marker.
pub(super) fn clip_strings(value: &Value) -> Value {
    clip_value(value, 0)
}

fn clip_value(value: &Value, depth: usize) -> Value {
    match value {
        Value::String(text) => Value::String(truncate(text, CELL_LIMIT * 2)),
        Value::Array(_) | Value::Object(_) if depth >= MAX_DEPTH => {
            Value::String("\u{2026}".into())
        }
        Value::Array(values) => {
            let mut clipped: Vec<Value> = values
                .iter()
                .take(ITEM_WINDOW)
                .map(|value| clip_value(value, depth + 1))
                .collect();
            if values.len() > ITEM_WINDOW {
                clipped.push(Value::String(format!(
                    "{} more",
                    values.len() - ITEM_WINDOW
                )));
            }
            Value::Array(clipped)
        }
        Value::Object(map) => {
            let mut clipped: serde_json::Map<String, Value> = map
                .iter()
                .take(ITEM_WINDOW)
                .map(|(key, value)| (key.clone(), clip_value(value, depth + 1)))
                .collect();
            if map.len() > ITEM_WINDOW {
                clipped.insert(
                    "\u{2026}".into(),
                    Value::String(format!("{} more", map.len() - ITEM_WINDOW)),
                );
            }
            Value::Object(clipped)
        }
        other => other.clone(),
    }
}

pub(super) fn item_window(items: &[Item]) -> (&[Item], usize) {
    let shown = items.len().min(ITEM_WINDOW);
    (&items[..shown], items.len() - shown)
}

pub(super) fn binary_labels(item: &Item) -> Vec<String> {
    item.binary
        .iter()
        .flatten()
        .map(|(name, reference)| format!("{name} ({})", reference.mime_type))
        .collect()
}

pub(super) fn item_json_blocks(items: &[Item]) -> Vec<String> {
    let (shown, _) = item_window(items);
    shown
        .iter()
        .map(|item| {
            let mut display = serde_json::json!({ "json": clip_strings(&item.json) });
            let binary: Vec<Value> = binary_labels(item).into_iter().map(Value::String).collect();
            if !binary.is_empty() {
                display["binary"] = Value::Array(binary);
            }
            serde_json::to_string_pretty(&display).unwrap_or_default()
        })
        .collect()
}

#[derive(Debug, PartialEq)]
pub(super) struct ItemTable {
    pub(super) header: Vec<String>,
    pub(super) rows: Vec<Vec<String>>,
}

pub(super) fn cell(value: &Value) -> String {
    match value {
        Value::String(text) => truncate(text, CELL_LIMIT),
        other => truncate(&other.to_string(), CELL_LIMIT),
    }
}

pub(super) fn item_table(items: &[Item]) -> ItemTable {
    let (shown, _) = item_window(items);
    let mut header: Vec<String> = Vec::new();
    for item in shown {
        if let Some(map) = item.json.as_object() {
            for key in map.keys() {
                if header.len() < TABLE_COLUMNS && !header.contains(key) {
                    header.push(key.clone());
                }
            }
        }
    }
    let has_binary = shown.iter().any(|item| item.binary.is_some());
    let rows = shown
        .iter()
        .map(|item| {
            let mut row: Vec<String> = header
                .iter()
                .map(|key| item.json.get(key).map(cell).unwrap_or_default())
                .collect();
            if has_binary {
                row.push(binary_labels(item).join(", "));
            }
            row
        })
        .collect();
    if has_binary {
        header.push("binary".into());
    }
    ItemTable { header, rows }
}

pub(super) fn item_schema(items: &[Item]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut seen = Vec::new();
    for item in item_window(items).0 {
        for (key, value) in item.json.as_object().into_iter().flatten() {
            if !seen.contains(key) {
                seen.push(key.clone());
                let kind = match value {
                    Value::Null => "null",
                    Value::Bool(_) => "boolean",
                    Value::Number(_) => "number",
                    Value::String(_) => "string",
                    Value::Array(_) => "array",
                    Value::Object(_) => "object",
                };
                lines.push(format!("{key}: {kind}"));
            }
        }
    }
    lines
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialRow {
    pub label: String,
    pub required: bool,
    pub masked: bool,
    pub display: String,
}

/// Rows come from the credential type alone, so no value can reach this form.
pub(super) fn credential_form_rows(kind: &CredentialType) -> Vec<CredentialRow> {
    kind.fields
        .iter()
        .map(|field| {
            let masked = field.kind == CredentialFieldKind::Secret;
            CredentialRow {
                label: field.name.clone(),
                required: field.required,
                masked,
                display: if masked { MASK.into() } else { String::new() },
            }
        })
        .collect()
}

#[derive(IntoElement)]
pub(super) struct CredentialForm {
    kind: CredentialType,
}

impl RenderOnce for CredentialForm {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let border = cx.theme().colors().border;
        v_flex()
            .gap_1()
            .child(Typography::new(format!("{} credential", self.kind.name)).size(LabelSize::Small))
            .children(credential_form_rows(&self.kind).into_iter().map(|row| {
                v_flex()
                    .child(
                        Typography::new(format!(
                            "{}{}",
                            row.label,
                            if row.required { " *" } else { "" }
                        ))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                    )
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .border_1()
                            .border_color(border)
                            .child(Typography::new(row.display).size(LabelSize::Small)),
                    )
            }))
    }
}

pub fn render_credential_form(kind: &CredentialType) -> impl IntoElement {
    CredentialForm { kind: kind.clone() }
}

pub fn input_items(shell: &WorkflowShell, node: &str) -> Option<Vec<Item>> {
    shell.input_items_ref(node).map(<[Item]>::to_vec)
}

pub fn output_items(shell: &WorkflowShell, node: &str) -> Option<Vec<Item>> {
    shell.output_items_ref(node).map(<[Item]>::to_vec)
}

pub(super) fn status_label(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Succeeded => "Succeeded",
        RunStatus::Failed => "Failed",
        RunStatus::Canceled => "Canceled",
        RunStatus::Rejected => "Rejected",
        RunStatus::Blocked => "Blocked",
        RunStatus::TimedOut => "Timed out",
        RunStatus::TurnLimit => "Turn limit",
    }
}

pub(super) fn duration_label(milliseconds: i64) -> String {
    format!("{}.{:03}s", milliseconds / 1000, milliseconds % 1000)
}

pub(super) struct NodeEditors {
    pub(super) node: String,
    pub(super) fields: Vec<(String, Entity<Editor>)>,
    pub(super) notes: Entity<Editor>,
    pub(super) _subscriptions: Vec<Subscription>,
}

impl WorkflowShell {
    /// Replaces the node models only when the owner's copy changed, so edits
    /// made here survive repeated renders of an unchanged document.
    pub fn set_node_models(&mut self, nodes: Vec<Node>, cx: &mut Context<Self>) {
        if self.supplied_models == nodes {
            return;
        }
        let incoming: BTreeMap<String, Node> = nodes
            .iter()
            .map(|node| (node.id.clone(), node.clone()))
            .collect();
        self.supplied_models = nodes;
        // The owner echoing back an edit made here must not rebuild the editor being typed in.
        if same_models_ignoring_source(&incoming, &self.models) {
            return;
        }
        self.models = incoming;
        self.node_editors = None;
        cx.notify();
    }

    pub fn set_runs(&mut self, runs: Vec<RunRecord>, cx: &mut Context<Self>) {
        self.runs = runs;
        cx.notify();
    }

    pub fn set_credentials(
        &mut self,
        choices: Vec<CredentialChoice>,
        types: Vec<CredentialType>,
        cx: &mut Context<Self>,
    ) {
        self.credentials = choices;
        self.credential_types = types;
        cx.notify();
    }

    pub fn allow_linked(&mut self, tool: &str, cx: &mut Context<Self>) {
        cx.emit(ShellEvent::AllowLinkedCredential(tool.to_owned()));
    }

    pub fn credential_choices(&self) -> &[CredentialChoice] {
        &self.credentials
    }

    pub fn credential_types(&self) -> &[CredentialType] {
        &self.credential_types
    }

    pub fn node_model(&self, node_id: &str) -> Option<&Node> {
        self.models.get(node_id)
    }

    pub fn ndv_state(&self) -> Option<NdvState> {
        let node_id = self.selected.as_ref()?;
        let Some(node) = self.models.get(node_id) else {
            return Some(NdvState {
                node: node_id.clone(),
                form: raw_parameter_form(&Value::Null),
                error: Some("This node is not in the workflow, so it is unresolved.".into()),
            });
        };
        Some(match self.catalog.schema(node) {
            Some(schema) => NdvState {
                node: node_id.clone(),
                form: build_parameter_form(node, schema),
                error: None,
            },
            None => NdvState {
                node: node_id.clone(),
                form: raw_parameter_form(&node.parameters),
                error: Some(
                    format!(
                        "Node type {} (version {}) is not in the catalog. \
                         Its parameters are kept unchanged.",
                        node.node_type, node.type_version
                    )
                    .into(),
                ),
            },
        })
    }

    /// Triggers have no input port; every other node, resolved or not, can show an Input tab.
    pub fn ndv_input_is_available(&self, node_id: &str) -> bool {
        self.models
            .get(node_id)
            .and_then(|node| self.catalog.schema(node))
            .is_none_or(|schema| {
                schema
                    .ports
                    .iter()
                    .any(|port| port.direction == PortDirection::Input)
            })
    }

    pub fn set_node_output(&mut self, node_id: &str, items: Vec<Item>, cx: &mut Context<Self>) {
        self.node_outputs.insert(node_id.into(), items);
        cx.notify();
    }

    pub fn ndv_output(&self, node_id: &str) -> Option<Vec<Item>> {
        output_items(self, node_id)
    }

    pub(super) fn input_items_ref(&self, node_id: &str) -> Option<&[Item]> {
        self.latest_step(node_id)?.input.as_deref()
    }

    pub(super) fn output_items_ref(&self, node_id: &str) -> Option<&[Item]> {
        self.node_outputs
            .get(node_id)
            .map(Vec::as_slice)
            .or_else(|| self.latest_step(node_id)?.output.as_deref())
    }

    pub fn no_items_message(&self) -> &'static str {
        if self.runs.is_empty() {
            "No data yet. Run the workflow to see items."
        } else {
            "Item data is not available for this run."
        }
    }

    pub(super) fn run_steps(&self, run: Uuid) -> &[NodeStep] {
        self.runs
            .iter()
            .find(|record| record.id == run)
            .map_or(&[], |record| record.steps.as_slice())
    }

    pub(super) fn is_resolved(&self, node_id: &str) -> bool {
        self.models
            .get(node_id)
            .is_some_and(|node| self.catalog.schema(node).is_some())
    }

    pub(super) fn latest_step(&self, node_id: &str) -> Option<&NodeStep> {
        self.runs
            .iter()
            .max_by_key(|run| run.started_ms)?
            .steps
            .iter()
            .find(|step| step.node == node_id)
    }

    pub fn execution_rows(&self) -> Vec<ExecutionRow> {
        let mut rows: Vec<ExecutionRow> = self
            .runs
            .iter()
            .map(|run| ExecutionRow {
                run: run.id,
                status: run.status,
                started_ms: run.started_ms,
                duration_ms: (run.finished_ms - run.started_ms).max(0),
            })
            .collect();
        rows.sort_by_key(|row| std::cmp::Reverse(row.started_ms));
        rows
    }

    #[allow(clippy::type_complexity)]
    pub fn node_steps(
        &self,
        run: Uuid,
    ) -> Vec<(String, RunStatus, Option<Vec<Item>>, Option<Vec<Item>>)> {
        self.runs
            .iter()
            .find(|record| record.id == run)
            .map(|record| {
                record
                    .steps
                    .iter()
                    .map(|step| {
                        (
                            step.label.clone(),
                            step.status,
                            step.input.clone(),
                            step.output.clone(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn toggle_run(&mut self, run: Uuid, cx: &mut Context<Self>) {
        self.expanded_run = if self.expanded_run == Some(run) {
            None
        } else {
            Some(run)
        };
        cx.notify();
    }

    pub(super) fn update_node(
        &mut self,
        node_id: &str,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Node),
    ) -> bool {
        if !self.is_resolved(node_id) {
            return false;
        }
        let Some(node) = self.models.get_mut(node_id) else {
            return false;
        };
        change(node);
        let changed = Box::new(node.clone());
        cx.emit(ShellEvent::NodeChanged(changed));
        cx.notify();
        true
    }

    /// Writes one parameter key; every other key, known or not, is untouched.
    pub fn edit_parameter(
        &mut self,
        node_id: &str,
        key: &str,
        value: Value,
        cx: &mut Context<Self>,
    ) -> Result<(), SharedString> {
        let resolved = self
            .models
            .get(node_id)
            .is_some_and(|node| self.catalog.schema(node).is_some());
        if !resolved {
            return Err("Unresolved nodes are read-only.".into());
        }
        let applied = self.update_node(node_id, cx, |node| {
            if !node.parameters.is_object() {
                node.parameters = Value::Object(Default::default());
            }
            if let Some(parameters) = node.parameters.as_object_mut() {
                parameters.insert(key.into(), value);
            }
        });
        if applied {
            Ok(())
        } else {
            Err("Node not found.".into())
        }
    }

    pub fn edit_parameter_text(
        &mut self,
        node_id: &str,
        key: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        let current = self
            .models
            .get(node_id)
            .and_then(|node| node.parameters.get(key));
        let kind = match current {
            Some(value) if is_editable(value) => ParameterKind::of(value),
            _ => ParameterKind::Json,
        };
        let parsed = match kind {
            ParameterKind::Text => Ok(Value::String(text.into())),
            ParameterKind::Number => text
                .trim()
                .parse::<i64>()
                .map(Value::from)
                .or_else(|_| {
                    text.trim()
                        .parse::<f64>()
                        .ok()
                        .and_then(serde_json::Number::from_f64)
                        .map(Value::Number)
                        .ok_or(())
                })
                .map_err(|_| format!("{key} must be a number")),
            ParameterKind::Toggle | ParameterKind::Json => Err(format!("{key} is read-only here")),
        };
        self.edit_error = match parsed {
            Ok(value) => self.edit_parameter(node_id, key, value, cx).err(),
            Err(message) => Some(message.into()),
        };
        cx.notify();
    }

    pub fn toggle_parameter(&mut self, node_id: &str, key: &str, cx: &mut Context<Self>) {
        let current = self
            .models
            .get(node_id)
            .and_then(|node| node.parameters.get(key))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        self.edit_error = self
            .edit_parameter(node_id, key, Value::Bool(!current), cx)
            .err();
    }

    pub fn set_on_error(&mut self, node_id: &str, on_error: OnError, cx: &mut Context<Self>) {
        self.update_node(node_id, cx, |node| node.on_error = on_error);
    }

    pub fn set_retry_on_fail(&mut self, node_id: &str, enabled: bool, cx: &mut Context<Self>) {
        self.update_node(node_id, cx, |node| node.retry_on_fail = enabled);
    }

    pub fn set_always_output_data(&mut self, node_id: &str, enabled: bool, cx: &mut Context<Self>) {
        self.update_node(node_id, cx, |node| node.always_output_data = enabled);
    }

    pub fn set_credential(
        &mut self,
        node_id: &str,
        credential: Option<Uuid>,
        cx: &mut Context<Self>,
    ) {
        self.update_node(node_id, cx, |node| node.credential = credential);
    }

    /// n8n keeps notes in the node object; Wu does not model them, so they live in `source`.
    pub fn set_notes(&mut self, node_id: &str, notes: &str, cx: &mut Context<Self>) {
        self.update_node(node_id, cx, |node| {
            let source = node
                .source
                .get_or_insert_with(|| Value::Object(Default::default()));
            if let Some(object) = source.as_object_mut() {
                if notes.is_empty() {
                    object.remove("notes");
                } else {
                    object.insert("notes".into(), Value::String(notes.into()));
                }
            }
        });
    }

    pub fn parameter_editor(&self, key: &str) -> Option<&Entity<Editor>> {
        self.node_editors
            .as_ref()?
            .fields
            .iter()
            .find(|(field, _)| field == key)
            .map(|(_, editor)| editor)
    }

    pub(super) fn ensure_node_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(node_id) = self.selected.clone() else {
            return;
        };
        let editable = self
            .models
            .get(&node_id)
            .is_some_and(|node| self.catalog.schema(node).is_some());
        if !editable {
            self.node_editors = None;
            return;
        }
        if self
            .node_editors
            .as_ref()
            .is_some_and(|editors| editors.node == node_id)
        {
            return;
        }
        let Some(node) = self.models.get(&node_id).cloned() else {
            return;
        };
        let mut subscriptions = Vec::new();
        let mut fields = Vec::new();
        for (key, value) in node.parameters.as_object().into_iter().flatten() {
            let text = match value {
                Value::String(text) if is_editable(value) => text.clone(),
                Value::Number(number) => number.to_string(),
                _ => continue,
            };
            let editor = Self::single_line_editor(&text, window, cx);
            let (node_id, key) = (node_id.clone(), key.clone());
            subscriptions.push(cx.subscribe(&editor, {
                let key = key.clone();
                move |shell, editor, event: &EditorEvent, cx| {
                    if matches!(event, EditorEvent::BufferEdited) {
                        let text = editor.read(cx).text(cx);
                        shell.edit_parameter_text(&node_id, &key, &text, cx);
                    }
                }
            }));
            fields.push((key, editor));
        }
        let notes_text = node
            .source
            .as_ref()
            .and_then(|source| source.get("notes"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let notes = Self::single_line_editor(notes_text, window, cx);
        subscriptions.push(cx.subscribe(&notes, {
            let node_id = node_id.clone();
            move |shell, editor, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    let text = editor.read(cx).text(cx);
                    shell.set_notes(&node_id, &text, cx);
                }
            }
        }));
        self.node_editors = Some(NodeEditors {
            node: node_id,
            fields,
            notes,
            _subscriptions: subscriptions,
        });
    }
}

pub(super) fn render_executions(
    shell: &WorkflowShell,
    cx: &mut Context<WorkflowShell>,
) -> AnyElement {
    let colors = cx.theme().colors();
    let rows = shell.execution_rows();
    v_flex()
        .id("executions")
        .flex_1()
        .h_full()
        .overflow_y_scroll()
        .p_2()
        .gap_1()
        .child(Typography::new("Executions").size(LabelSize::Small))
        .when(rows.is_empty(), |this| {
            this.child(
                Typography::new("No executions yet.")
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
        })
        .children(rows.into_iter().enumerate().map(|(index, row)| {
            let run = row.run;
            let expanded = shell.expanded_run == Some(run);
            let error = shell
                .runs
                .iter()
                .find(|record| record.id == run)
                .and_then(|record| record.error.clone());
            v_flex()
                .child(
                    h_flex()
                        .id(("execution-row", index))
                        .gap_2()
                        .px_2()
                        .py_1()
                        .cursor_pointer()
                        .when(expanded, |this| this.bg(colors.element_selected))
                        .hover(|style| style.bg(colors.element_hover))
                        .on_click(cx.listener(move |shell, _, _, cx| shell.toggle_run(run, cx)))
                        .child(Typography::new(status_label(row.status)).size(LabelSize::Small))
                        .child(
                            Typography::new(duration_label(row.duration_ms))
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        ),
                )
                .when(expanded, |this| {
                    this.children(error.map(|message| {
                        Typography::new(truncate(&message, 400))
                            .size(LabelSize::XSmall)
                            .color(Color::Error)
                    }))
                    .when(shell.run_steps(run).is_empty(), |this| {
                        this.child(
                            Typography::new(STEP_DATA_UNAVAILABLE)
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                    })
                    .children(shell.run_steps(run).iter().map(|step| {
                        v_flex()
                            .pl_4()
                            .gap_0p5()
                            .child(
                                Typography::new(format!(
                                    "{} - {}",
                                    step.label,
                                    status_label(step.status)
                                ))
                                .size(LabelSize::Small),
                            )
                            .child(render_item_blocks("Input", step.input.as_deref()))
                            .child(render_item_blocks("Output", step.output.as_deref()))
                    }))
                })
        }))
        .into_any_element()
}

pub(super) fn render_item_blocks(title: &'static str, items: Option<&[Item]>) -> impl IntoElement {
    let blocks = items.map(item_json_blocks).unwrap_or_default();
    let hidden = items.map_or(0, |items| item_window(items).1);
    v_flex()
        .child(
            Typography::new(match items {
                Some(items) => format!("{title} ({} items)", items.len()),
                None => format!("{title}: no data"),
            })
            .size(LabelSize::XSmall)
            .color(Color::Muted),
        )
        .children(
            blocks
                .into_iter()
                .map(|block| Typography::new(block).size(LabelSize::XSmall)),
        )
        .when(hidden > 0, |this| {
            this.child(
                Typography::new(format!("{hidden} more"))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
        })
}

pub(super) fn render_items(
    shell: &WorkflowShell,
    items: Option<&[Item]>,
    cx: &mut Context<WorkflowShell>,
) -> AnyElement {
    let border = cx.theme().colors().border;
    let views = [
        (ItemView::Json, "JSON"),
        (ItemView::Table, "Table"),
        (ItemView::Schema, "Schema"),
    ];
    let toggle = h_flex()
        .gap_1()
        .children(views.into_iter().map(|(view, label)| {
            Button::new(("item-view", view as usize), label)
                .style(if shell.item_view == view {
                    ButtonStyle::Filled
                } else {
                    ButtonStyle::Subtle
                })
                .on_click(cx.listener(move |shell, _, _, cx| {
                    shell.item_view = view;
                    cx.notify();
                }))
        }));
    let Some(items) = items else {
        return v_flex()
            .gap_1()
            .child(toggle)
            .child(
                Typography::new(shell.no_items_message())
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .into_any_element();
    };
    let hidden = item_window(&items).1;
    let body = match shell.item_view {
        ItemView::Json => v_flex()
            .gap_1()
            .children(
                item_json_blocks(&items)
                    .into_iter()
                    .map(|block| Typography::new(block).size(LabelSize::XSmall)),
            )
            .into_any_element(),
        ItemView::Table => {
            let table = item_table(&items);
            let row = |cells: Vec<String>, color: Color| {
                h_flex()
                    .gap_2()
                    .children(cells.into_iter().map(move |text| {
                        div()
                            .w(px(90.0))
                            .overflow_hidden()
                            .child(Typography::new(text).size(LabelSize::XSmall).color(color))
                    }))
            };
            v_flex()
                .child(
                    div()
                        .pb_1()
                        .border_b_1()
                        .border_color(border)
                        .child(row(table.header, Color::Muted)),
                )
                .children(
                    table
                        .rows
                        .into_iter()
                        .map(|cells| row(cells, Color::Default)),
                )
                .into_any_element()
        }
        ItemView::Schema => v_flex()
            .children(
                item_schema(&items)
                    .into_iter()
                    .map(|line| Typography::new(line).size(LabelSize::XSmall)),
            )
            .into_any_element(),
    };
    v_flex()
        .gap_1()
        .child(toggle)
        .child(
            Typography::new(format!("{} items", items.len()))
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        )
        .child(body)
        .when(hidden > 0, |this| {
            this.child(
                Typography::new(format!("{hidden} more"))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
        })
        .into_any_element()
}

pub(super) fn render_parameters(
    shell: &WorkflowShell,
    state: &NdvState,
    cx: &mut Context<WorkflowShell>,
) -> AnyElement {
    let border = cx.theme().colors().border;
    let node_id = state.node.clone();
    v_flex()
        .gap_2()
        .children(state.error.clone().map(|error| {
            Typography::new(error)
                .size(LabelSize::XSmall)
                .color(Color::Warning)
        }))
        .children(state.form.raw.clone().map(|raw| {
            div()
                .p_1()
                .border_1()
                .border_color(border)
                .child(Typography::new(raw).size(LabelSize::XSmall))
        }))
        .children(state.form.fields.iter().enumerate().map(|(index, field)| {
            let control = match (field.kind, shell.parameter_editor(&field.key)) {
                (ParameterKind::Toggle, _) => {
                    let (node_id, key) = (node_id.clone(), field.key.clone());
                    let label = if field.value == Value::Bool(true) {
                        "On"
                    } else {
                        "Off"
                    };
                    Button::new(("ndv-toggle", index), label)
                        .style(ButtonStyle::Subtle)
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            shell.toggle_parameter(&node_id, &key, cx)
                        }))
                        .into_any_element()
                }
                (_, Some(editor)) => div()
                    .h(px(30.0))
                    .px_2()
                    .border_1()
                    .border_color(border)
                    .child(editor.clone())
                    .into_any_element(),
                (_, None) => v_flex()
                    .child(Typography::new(cell(&field.value)).size(LabelSize::Small))
                    .child(
                        Typography::new("Read-only: the value is too large or not a single line.")
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .into_any_element(),
            };
            v_flex()
                .child(
                    Typography::new(field.key.clone())
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
                .child(control)
        }))
        .children(shell.edit_error.clone().map(|error| {
            Typography::new(error)
                .size(LabelSize::XSmall)
                .color(Color::Error)
        }))
        .into_any_element()
}

pub(super) fn render_settings(
    shell: &WorkflowShell,
    node_id: &str,
    cx: &mut Context<WorkflowShell>,
) -> AnyElement {
    let border = cx.theme().colors().border;
    let Some(node) = shell.models.get(node_id) else {
        return Typography::new("Settings are unavailable for a node that is not in the workflow.")
            .size(LabelSize::XSmall)
            .color(Color::Muted)
            .into_any_element();
    };
    let resolved = shell.is_resolved(node_id);
    let schema = shell.catalog.schema(node);
    let kinds: Vec<&String> = schema
        .map(|schema| schema.credentials.iter().collect())
        .unwrap_or_default();
    let choices: Vec<&CredentialChoice> = shell
        .credentials
        .iter()
        .filter(|choice| {
            kinds.contains(&&choice.kind) || (choice.linked.is_some() && !kinds.is_empty())
        })
        .collect();
    let credential_forms: Vec<&CredentialType> = shell
        .credential_types
        .iter()
        .filter(|kind| kinds.contains(&&kind.name))
        .collect();
    let on_error = [
        (OnError::Stop, "Stop workflow"),
        (OnError::Continue, "Continue"),
        (OnError::ErrorOutput, "Error output"),
    ];
    type FlagSetter = fn(&mut WorkflowShell, &str, bool, &mut Context<WorkflowShell>);
    let flag = |id: &'static str, label: &'static str, value: bool, change: FlagSetter| {
        let node_id = node_id.to_string();
        h_flex()
            .gap_2()
            .child(Typography::new(label).size(LabelSize::Small))
            .child(
                Button::new(id, if value { "On" } else { "Off" })
                    .style(ButtonStyle::Subtle)
                    .disabled(!resolved)
                    .on_click(
                        cx.listener(move |shell, _, _, cx| change(shell, &node_id, !value, cx)),
                    ),
            )
    };
    v_flex()
        .gap_2()
        .child(
            Typography::new("On error")
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        )
        .child(
            h_flex()
                .gap_1()
                .children(
                    on_error
                        .into_iter()
                        .enumerate()
                        .map(|(index, (value, label))| {
                            let node_id = node_id.to_string();
                            Button::new(("ndv-on-error", index), label)
                                .style(if node.on_error == value {
                                    ButtonStyle::Filled
                                } else {
                                    ButtonStyle::Subtle
                                })
                                .disabled(!resolved)
                                .on_click(cx.listener(move |shell, _, _, cx| {
                                    shell.set_on_error(&node_id, value, cx)
                                }))
                        }),
                ),
        )
        .child(flag(
            "ndv-retry",
            "Retry on fail",
            node.retry_on_fail,
            WorkflowShell::set_retry_on_fail,
        ))
        .child(flag(
            "ndv-always",
            "Always output data",
            node.always_output_data,
            WorkflowShell::set_always_output_data,
        ))
        .child(
            Typography::new("Credential")
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        )
        .when(choices.is_empty(), |this| {
            this.child(
                Typography::new("No saved credentials for this node.")
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
        })
        .children(choices.into_iter().enumerate().map(|(index, choice)| {
            let (node_id, id) = (node_id.to_string(), choice.id);
            let usable = choice
                .linked
                .as_ref()
                .is_none_or(|linked| linked.has_api_key);
            let label = if choice.linked.is_some() {
                choice.name.clone()
            } else {
                format!("{} ({})", choice.name, choice.kind)
            };
            let needs_permission = choice
                .linked
                .as_ref()
                .filter(|linked| linked.has_api_key && !linked.allowed)
                .map(|linked| linked.tool.clone());
            h_flex()
                .gap_1()
                .child(
                    Button::new(("ndv-credential", index), label)
                        .style(if node.credential == Some(id) {
                            ButtonStyle::Filled
                        } else {
                            ButtonStyle::Subtle
                        })
                        .disabled(!resolved || !usable)
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            shell.set_credential(&node_id, Some(id), cx)
                        })),
                )
                .children(needs_permission.map(|tool| {
                    Button::new(("ndv-credential-allow", index), "Allow Wu to read it")
                        .style(ButtonStyle::Subtle)
                        .on_click(cx.listener(move |shell, _, _, cx| shell.allow_linked(&tool, cx)))
                }))
        }))
        .children(credential_forms.into_iter().map(render_credential_form))
        .child(
            Typography::new("Notes")
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        )
        .children(shell.node_editors.as_ref().map(|editors| {
            div()
                .h(px(30.0))
                .px_2()
                .border_1()
                .border_color(border)
                .child(editors.notes.clone())
        }))
        .into_any_element()
}

pub(super) fn render_ndv(
    shell: &WorkflowShell,
    cx: &mut Context<WorkflowShell>,
) -> impl IntoElement {
    let border = cx.theme().colors().border;
    let title: SharedString = shell.selected.clone().unwrap_or_default().into();
    let node_id = shell.selected.clone().unwrap_or_default();
    let state = shell.ndv_state();
    let body = match (shell.ndv_tab, state) {
        (NdvTab::Parameters, Some(state)) => render_parameters(shell, &state, cx),
        (NdvTab::Input, _) if !shell.ndv_input_is_available(&node_id) => {
            Typography::new("This node is a trigger and has no input.")
                .size(LabelSize::XSmall)
                .color(Color::Muted)
                .into_any_element()
        }
        (NdvTab::Input, _) => render_items(shell, shell.input_items_ref(&node_id), cx),
        (NdvTab::Output, _) => render_items(shell, shell.output_items_ref(&node_id), cx),
        (NdvTab::Settings, _) => render_settings(shell, &node_id, cx),
        (_, None) => div().into_any_element(),
    };
    v_flex()
        .id("ndv")
        .w(px(360.0))
        .h_full()
        .overflow_y_scroll()
        .p_2()
        .gap_2()
        .border_l_1()
        .border_color(border)
        .child(
            h_flex()
                .justify_between()
                .child(Typography::new(title).size(LabelSize::Small))
                .child(
                    Button::new("ndv-close", "Close")
                        .on_click(cx.listener(|shell, _, _, cx| shell.deselect(cx))),
                ),
        )
        .child(
            h_flex()
                .gap_1()
                .children(NdvTab::ALL.into_iter().map(|(tab, label)| {
                    Button::new(("ndv-tab", tab as usize), label)
                        .style(if shell.ndv_tab == tab {
                            ButtonStyle::Filled
                        } else {
                            ButtonStyle::Subtle
                        })
                        .on_click(cx.listener(move |shell, _, _, cx| shell.set_ndv_tab(tab, cx)))
                })),
        )
        .child(body)
}
