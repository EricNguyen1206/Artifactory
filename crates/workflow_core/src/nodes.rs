use std::cmp::Ordering;
use std::collections::BTreeMap;

use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Number, Value, json};

use crate::expression::{self, Outcome, Scope};
use crate::items::{Item, Items, NodeOutput};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunContext {
    pub now_ms: i64,
    pub execution_id: String,
    pub workflow_name: String,
    pub iteration: u32,
}

/// How a caller should treat a node error, mirroring `Node::on_error`.
#[derive(Debug)]
pub enum Failure {
    Stop(anyhow::Error),
    Continue(anyhow::Error),
}

/// `inputs` is keyed by input port name (`in`, `in1`, `in2`…); a missing port
/// is empty input.
pub fn run(
    node_type: &str,
    parameters: &Value,
    inputs: &BTreeMap<String, Items>,
    context: &RunContext,
) -> Result<Vec<NodeOutput>> {
    match node_type {
        "n8n-nodes-base.manualTrigger" | "n8n-nodes-base.webhook" => {
            Ok(vec![output("out", trigger_items(inputs, json!({})))])
        }
        "n8n-nodes-base.scheduleTrigger" => Ok(vec![output(
            "out",
            trigger_items(inputs, json!({"timestamp": iso_timestamp(context.now_ms)})),
        )]),
        "n8n-nodes-base.noOp"
        | "n8n-nodes-base.stickyNote"
        | "context_file"
        | "db_query"
        | "harness_step"
        | "skill" => Ok(vec![output("out", single(inputs).to_vec())]),
        "n8n-nodes-base.set" => set(parameters, single(inputs), context),
        "n8n-nodes-base.if" | "n8n-nodes-base.filter" => {
            branch(parameters, single(inputs), context)
        }
        "n8n-nodes-base.switch" => switch(parameters, single(inputs), context),
        "n8n-nodes-base.merge" => merge(parameters, inputs),
        "n8n-nodes-base.splitInBatches" => split_in_batches(parameters, single(inputs), context),
        "n8n-nodes-base.executeWorkflow" => bail!("nested workflows are not supported"),
        other => bail!("Unsupported node type `{other}`"),
    }
}

/// A trigger starts a run, so with no upstream items it emits one item itself.
fn trigger_items(inputs: &BTreeMap<String, Items>, seed: Value) -> Items {
    match single(inputs) {
        [] => vec![crate::items::item(seed)],
        existing => existing.to_vec(),
    }
}

/// `now_ms` in UTC as `YYYY-MM-DDTHH:MM:SS.mmmZ` (days-to-civil from Howard Hinnant's algorithm).
fn iso_timestamp(now_ms: i64) -> String {
    let days = now_ms.div_euclid(86_400_000);
    let millis = now_ms.rem_euclid(86_400_000);
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        millis / 3_600_000,
        millis / 60_000 % 60,
        millis / 1_000 % 60,
        millis % 1_000
    )
}

fn output(port: &str, items: Items) -> NodeOutput {
    NodeOutput {
        port: port.to_string(),
        items,
    }
}

fn port_name(index: usize) -> String {
    if index == 0 {
        "out".to_string()
    } else {
        format!("out{index}")
    }
}

fn single(inputs: &BTreeMap<String, Items>) -> &[Item] {
    inputs.get("in").map_or(&[], Vec::as_slice)
}

fn port_index(name: &str) -> Option<usize> {
    let suffix = name.strip_prefix("in")?;
    if suffix.is_empty() {
        return Some(0);
    }
    suffix.parse().ok()
}

/// Input ports in declaration order, skipping keys that are not input ports.
fn ports(inputs: &BTreeMap<String, Items>) -> Vec<(usize, &Items)> {
    let mut ports: Vec<(usize, &Items)> = inputs
        .iter()
        .filter_map(|(name, items)| port_index(name).map(|index| (index, items)))
        .collect();
    ports.sort_by_key(|(index, _)| *index);
    ports
}

/// Core nodes run in the coordinator, so a JS expression cannot be evaluated
/// here and must be rejected instead of silently yielding nothing.
pub fn resolve(
    raw: &Value,
    item: &Item,
    parameters: &Value,
    context: &RunContext,
) -> Result<Value> {
    let nodes: BTreeMap<String, &Items> = BTreeMap::new();
    let scope = Scope {
        json: Some(&item.json),
        nodes: &nodes,
        parameters,
        now_ms: context.now_ms,
        execution_id: &context.execution_id,
        workflow_name: &context.workflow_name,
    };
    let compiled = match raw {
        // n8n marks a parameter as an expression with a leading `=`.
        Value::String(text) => {
            let text = text.strip_prefix('=').unwrap_or(text);
            expression::compile(&Value::String(text.to_string()))?
        }
        _ => expression::compile(raw)?,
    };
    match expression::evaluate(&compiled, &scope)? {
        Outcome::Value(value) => Ok(value),
        Outcome::NeedsScript(sources) => bail!(
            "Expression `{}` needs the script worker; pre-render core-node parameters before running them natively",
            sources.join("`, `")
        ),
    }
}

fn text_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn set(parameters: &Value, inputs: &[Item], context: &RunContext) -> Result<Vec<NodeOutput>> {
    let keep_only_set = parameters
        .pointer("/options/keepOnlySet")
        .and_then(Value::as_bool)
        .or_else(|| parameters.get("keepOnlySet").and_then(Value::as_bool))
        .unwrap_or(false);
    let fields = set_fields(parameters)?;
    let mut outputs = Vec::with_capacity(inputs.len());
    for input in inputs {
        let mut json = if keep_only_set {
            Value::Object(Default::default())
        } else {
            input.json.clone()
        };
        for field in &fields {
            let value = coerce(
                resolve(&field.value, input, parameters, context)?,
                field.kind,
            )?;
            set_path(&mut json, &field.name, value)?;
        }
        outputs.push(Item {
            json,
            binary: input.binary.clone(),
            paired_item: input.paired_item,
        });
    }
    Ok(vec![output("out", outputs)])
}

#[derive(Clone, Copy)]
enum FieldKind {
    Text,
    Number,
    Boolean,
    /// `array`, `object` and untyped assignments take the value as written.
    Literal,
}

struct SetField {
    name: String,
    value: Value,
    kind: FieldKind,
}

/// n8n writes fields either as typed `values` buckets (typeVersion < 3.4) or as
/// a flat `assignments` list, so both shapes feed the same set loop.
fn set_fields(parameters: &Value) -> Result<Vec<SetField>> {
    let mut fields = Vec::new();
    if let Some(values) = parameters.get("values").and_then(Value::as_object) {
        for (bucket, kind) in [
            ("string", FieldKind::Text),
            ("number", FieldKind::Number),
            ("boolean", FieldKind::Boolean),
            ("array", FieldKind::Literal),
            ("object", FieldKind::Literal),
        ] {
            let Some(entries) = values.get(bucket).and_then(Value::as_array) else {
                continue;
            };
            for entry in entries {
                fields.push(SetField {
                    name: field_name(entry, bucket)?,
                    value: entry.get("value").cloned().unwrap_or(Value::Null),
                    kind,
                });
            }
        }
    }
    if let Some(entries) = parameters
        .pointer("/assignments/assignments")
        .and_then(Value::as_array)
    {
        for entry in entries {
            let kind = match entry.get("type").and_then(Value::as_str) {
                Some("string") => FieldKind::Text,
                Some("number") => FieldKind::Number,
                Some("boolean") => FieldKind::Boolean,
                _ => FieldKind::Literal,
            };
            fields.push(SetField {
                name: field_name(entry, "assignments")?,
                value: entry.get("value").cloned().unwrap_or(Value::Null),
                kind,
            });
        }
    }
    Ok(fields)
}

fn field_name(entry: &Value, bucket: &str) -> Result<String> {
    entry
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .with_context(|| format!("Set node `{bucket}` field needs a name"))
}

fn coerce(value: Value, kind: FieldKind) -> Result<Value> {
    match kind {
        FieldKind::Text => Ok(Value::String(text_of(&value))),
        FieldKind::Number => match &value {
            Value::Number(_) => Ok(value),
            Value::String(text) => {
                let number: f64 = text
                    .trim()
                    .parse()
                    .with_context(|| format!("Set node value `{text}` is not a number"))?;
                let number = Number::from_f64(number)
                    .with_context(|| format!("Set node value `{text}` is not a number"))?;
                Ok(Value::Number(number))
            }
            other => bail!("Set node value `{other}` is not a number"),
        },
        FieldKind::Boolean => match &value {
            Value::Bool(_) => Ok(value),
            Value::String(text) if text == "true" || text == "false" => {
                Ok(Value::Bool(text == "true"))
            }
            other => bail!("Set node value `{other}` is not a boolean"),
        },
        FieldKind::Literal => Ok(value),
    }
}

fn set_path(json: &mut Value, path: &str, value: Value) -> Result<()> {
    ensure!(!path.is_empty(), "Set node field has an empty name");
    let mut parts: Vec<&str> = path.split('.').collect();
    let last = parts
        .pop()
        .with_context(|| format!("Set node field `{path}` is empty"))?;
    ensure!(
        !last.is_empty(),
        "Set node field `{path}` ends with an empty segment"
    );
    if !json.is_object() {
        *json = Value::Object(Default::default());
    }
    let mut cursor = json;
    for part in parts {
        ensure!(
            !part.is_empty(),
            "Set node field `{path}` has an empty path segment"
        );
        let object = cursor
            .as_object_mut()
            .with_context(|| format!("Set node field `{path}` is not an object"))?;
        cursor = object
            .entry(part)
            .or_insert_with(|| Value::Object(Default::default()));
        if !cursor.is_object() {
            *cursor = Value::Object(Default::default());
        }
    }
    cursor
        .as_object_mut()
        .with_context(|| format!("Set node field `{path}` is not an object"))?
        .insert(last.to_string(), value);
    Ok(())
}

fn branch(parameters: &Value, inputs: &[Item], context: &RunContext) -> Result<Vec<NodeOutput>> {
    let (checks, combinator) = checks(parameters);
    let mut truthy = Vec::new();
    let mut falsy = Vec::new();
    for input in inputs {
        if passes(&checks, combinator, input, parameters, context)? {
            truthy.push(input.clone());
        } else {
            falsy.push(input.clone());
        }
    }
    Ok(vec![output("out", truthy), output("out1", falsy)])
}

fn switch(parameters: &Value, inputs: &[Item], context: &RunContext) -> Result<Vec<NodeOutput>> {
    let rules = switch_rules(parameters);
    let count = rules.len() + 1;
    // A fallback index past the rules would only reach ports that have no rule
    // and no edge; ignore it instead of allocating ports for it.
    let fallback = match fallback(parameters) {
        Fallback::Port(index) if index < count => Fallback::Port(index),
        Fallback::Port(_) | Fallback::Last => Fallback::Last,
        Fallback::Drop => Fallback::Drop,
    };
    let mut ports = vec![Items::new(); count];
    for input in inputs {
        let mut routed = false;
        for (index, checks, combinator) in &rules {
            if passes(checks, *combinator, input, parameters, context)? {
                if let Some(slot) = ports.get_mut(*index) {
                    slot.push(input.clone());
                }
                routed = true;
                break;
            }
        }
        if routed {
            continue;
        }
        let target = match fallback {
            Fallback::Drop => None,
            Fallback::Port(index) => Some(index),
            Fallback::Last => count.checked_sub(1),
        };
        if let Some(slot) = target.and_then(|index| ports.get_mut(index)) {
            slot.push(input.clone());
        }
    }
    Ok(ports
        .into_iter()
        .enumerate()
        .map(|(index, items)| output(&port_name(index), items))
        .collect())
}

/// Unmatched items go to the last output unless `fallbackOutput` is `none` or
/// names another output index.
enum Fallback {
    Last,
    Drop,
    Port(usize),
}

fn fallback(parameters: &Value) -> Fallback {
    let raw = parameters
        .pointer("/options/fallbackOutput")
        .or_else(|| parameters.get("fallbackOutput"));
    match raw {
        Some(Value::String(text)) if text == "none" => Fallback::Drop,
        Some(Value::String(text)) => text.trim().parse().map_or(Fallback::Last, Fallback::Port),
        Some(Value::Number(number)) => number
            .as_u64()
            .and_then(|index| usize::try_from(index).ok())
            .map_or(Fallback::Last, Fallback::Port),
        _ => Fallback::Last,
    }
}

/// One output per rule plus the fallback.
pub fn switch_output_count(parameters: &Value) -> usize {
    switch_rules(parameters).len() + 1
}

fn switch_rules(parameters: &Value) -> Vec<(usize, Vec<Check>, Combinator)> {
    let mut rules = Vec::new();
    if let Some(entries) = parameters
        .pointer("/rules/values")
        .and_then(Value::as_array)
    {
        for (index, entry) in entries.iter().enumerate() {
            let (checks, combinator) = checks(entry);
            rules.push((index, checks, combinator));
        }
    } else if let Some(entries) = parameters.get("rules").and_then(Value::as_array) {
        for (position, entry) in entries.iter().enumerate() {
            // Keep the port vec bounded by the declared rules; a stray index
            // falls back to the rule's own position.
            let index = entry
                .get("output")
                .and_then(Value::as_u64)
                .and_then(|index| usize::try_from(index).ok())
                .filter(|index| *index < entries.len())
                .unwrap_or(position);
            rules.push((
                index,
                vec![Check {
                    left: entry.get("value1").cloned().unwrap_or(Value::Null),
                    right: entry.get("value2").cloned().unwrap_or(Value::Null),
                    operation: operation_of(entry),
                }],
                Combinator::All,
            ));
        }
    }
    rules
}

fn merge(parameters: &Value, inputs: &BTreeMap<String, Items>) -> Result<Vec<NodeOutput>> {
    let mode = parameters
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("append");
    let combine_by = parameters
        .get("combineBy")
        .and_then(Value::as_str)
        .unwrap_or("combineByFields");
    let ports = ports(inputs);
    let items = match mode {
        "append" | "merge" => ports
            .iter()
            .flat_map(|(_, items)| items.iter().cloned())
            .collect(),
        "combine" | "combineByFields" if combine_by == "combineByFields" => {
            merge_by_fields(parameters, &ports)?
        }
        "combine" | "combineByPosition" if combine_by == "combineByPosition" => {
            combine_by_position(&ports)
        }
        "chooseBranch" => choose_branch(parameters, &ports)?,
        "combine" => bail!("Unsupported merge combineBy `{combine_by}`"),
        other => bail!("Unsupported merge mode `{other}`"),
    };
    Ok(vec![output("out", items)])
}

fn merge_by_fields(parameters: &Value, ports: &[(usize, &Items)]) -> Result<Items> {
    let fields: Vec<&str> = parameters
        .get("fieldsToMatchString")
        .or_else(|| parameters.get("fieldsToMatch"))
        .and_then(Value::as_str)
        .map(|text| {
            text.split(',')
                .map(str::trim)
                .filter(|field| !field.is_empty())
                .collect()
        })
        .unwrap_or_default();
    ensure!(
        !fields.is_empty(),
        "Merge combineByFields needs `fieldsToMatchString`"
    );
    let mut merged: Vec<(Vec<String>, Item)> = Vec::new();
    for input in ports.iter().flat_map(|(_, items)| items.iter()) {
        let key: Vec<String> = fields
            .iter()
            .map(|field| {
                input
                    .json
                    .get(*field)
                    .map_or(String::new(), Value::to_string)
            })
            .collect();
        match merged.iter_mut().find(|(existing, _)| *existing == key) {
            Some((_, target)) => merge_objects(&mut target.json, &input.json),
            None => merged.push((key, input.clone())),
        }
    }
    Ok(merged.into_iter().map(|(_, item)| item).collect())
}

/// Zip the ports by index; a port with fewer items contributes nothing at the
/// positions it lacks.
fn combine_by_position(ports: &[(usize, &Items)]) -> Items {
    let longest = ports
        .iter()
        .map(|(_, items)| items.len())
        .max()
        .unwrap_or(0);
    (0..longest)
        .map(|index| {
            let mut json = Value::Object(Default::default());
            for (_, items) in ports {
                if let Some(input) = items.get(index) {
                    merge_objects(&mut json, &input.json);
                }
            }
            Item {
                json,
                binary: None,
                paired_item: None,
            }
        })
        .collect()
}

/// n8n v3.1+ stores `useDataOfInput` (1-based), earlier versions `output`
/// (`input1`, `input2`… or `empty`). Both name the 1-based input port.
fn choose_branch(parameters: &Value, ports: &[(usize, &Items)]) -> Result<Items> {
    let error = || anyhow::anyhow!("Merge chooseBranch needs `output` or `useDataOfInput`");
    let index = if let Some(value) = parameters.get("useDataOfInput") {
        match value {
            Value::Number(number) => number.as_u64().and_then(|n| usize::try_from(n).ok()),
            Value::String(text) => text.trim().parse::<usize>().ok(),
            _ => None,
        }
        .map(|number| number.saturating_sub(1))
        .ok_or_else(error)?
    } else if let Some(value) = parameters.get("output") {
        match value.as_str().map(str::trim) {
            Some("empty") => return Ok(Items::new()),
            Some(text) => {
                let selection = text
                    .strip_prefix("input")
                    .and_then(|rest| rest.parse::<usize>().ok())
                    .map(|number| number.saturating_sub(1))
                    .or_else(|| port_index(text));
                selection.ok_or_else(error)?
            }
            None => return Err(error()),
        }
    } else {
        return Err(error());
    };
    Ok(ports
        .iter()
        .find(|(port, _)| *port == index)
        .map_or_else(Items::new, |(_, items)| items.to_vec()))
}

fn merge_objects(target: &mut Value, source: &Value) {
    if target.is_object() && source.is_object() {
        if let (Some(target), Some(source)) = (target.as_object_mut(), source.as_object()) {
            for (key, value) in source {
                target.insert(key.clone(), value.clone());
            }
        }
    } else {
        *target = source.clone();
    }
}

fn split_in_batches(
    parameters: &Value,
    inputs: &[Item],
    context: &RunContext,
) -> Result<Vec<NodeOutput>> {
    let size = parameters
        .get("batchSize")
        .and_then(Value::as_u64)
        .and_then(|size| usize::try_from(size).ok())
        .unwrap_or(1)
        .max(1);
    let start = usize::try_from(context.iteration)
        .unwrap_or(usize::MAX)
        .saturating_mul(size);
    let batch: Items = inputs.iter().skip(start).take(size).cloned().collect();
    let remaining: Items = inputs
        .iter()
        .skip(start.saturating_add(size))
        .cloned()
        .collect();
    // n8n output 0 is `done`, output 1 is `loop`.
    Ok(vec![output("out", remaining), output("out1", batch)])
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Combinator {
    All,
    Any,
}

struct Check {
    left: Value,
    right: Value,
    operation: String,
}

fn operation_of(entry: &Value) -> String {
    entry
        .pointer("/operator/operation")
        .and_then(Value::as_str)
        .unwrap_or("equals")
        .to_string()
}

/// IF v2, Filter v2 and Switch v2 nest the checks under `conditions.conditions`;
/// IF v1 and Filter v1 use typed `number`/`string`/`boolean`/`dateTime` buckets.
fn checks(parameters: &Value) -> (Vec<Check>, Combinator) {
    let conditions = parameters.get("conditions").unwrap_or(&Value::Null);
    let combinator = match conditions
        .get("combinator")
        .or_else(|| parameters.get("combineOperation"))
        .and_then(Value::as_str)
    {
        Some("or" | "any") => Combinator::Any,
        _ => Combinator::All,
    };
    let mut checks = Vec::new();
    if let Some(entries) = conditions.get("conditions").and_then(Value::as_array) {
        for entry in entries {
            checks.push(Check {
                left: entry.get("leftValue").cloned().unwrap_or(Value::Null),
                right: entry.get("rightValue").cloned().unwrap_or(Value::Null),
                operation: operation_of(entry),
            });
        }
    } else {
        for bucket in ["number", "string", "boolean", "dateTime"] {
            let Some(entries) = conditions.get(bucket).and_then(Value::as_array) else {
                continue;
            };
            for entry in entries {
                checks.push(Check {
                    left: entry.get("value1").cloned().unwrap_or(Value::Null),
                    right: entry.get("value2").cloned().unwrap_or(Value::Null),
                    operation: operation_of(entry),
                });
            }
        }
    }
    (checks, combinator)
}

fn passes(
    checks: &[Check],
    combinator: Combinator,
    item: &Item,
    parameters: &Value,
    context: &RunContext,
) -> Result<bool> {
    for check in checks {
        let left = resolve(&check.left, item, parameters, context)?;
        let right = resolve(&check.right, item, parameters, context)?;
        let matched = compare(&left, &right, &check.operation)?;
        match (combinator, matched) {
            (Combinator::All, false) => return Ok(false),
            (Combinator::Any, true) => return Ok(true),
            _ => {}
        }
    }
    Ok(combinator == Combinator::All)
}

fn compare(left: &Value, right: &Value, operation: &str) -> Result<bool> {
    match operation {
        "equals" | "equal" => Ok(loose_eq(left, right)),
        "notEquals" | "notEqual" => Ok(!loose_eq(left, right)),
        "gt" | "after" => Ok(ordering(left, right) == Some(Ordering::Greater)),
        "gte" => Ok(matches!(
            ordering(left, right),
            Some(Ordering::Greater | Ordering::Equal)
        )),
        "lt" | "before" => Ok(ordering(left, right) == Some(Ordering::Less)),
        "lte" => Ok(matches!(
            ordering(left, right),
            Some(Ordering::Less | Ordering::Equal)
        )),
        "contains" => Ok(text_of(left).contains(&text_of(right))),
        "notContains" => Ok(!text_of(left).contains(&text_of(right))),
        "startsWith" => Ok(text_of(left).starts_with(&text_of(right))),
        "endsWith" => Ok(text_of(left).ends_with(&text_of(right))),
        "true" => Ok(left == &Value::Bool(true)),
        "false" => Ok(left == &Value::Bool(false)),
        other => bail!("Unsupported condition operator `{other}`"),
    }
}

fn loose_eq(left: &Value, right: &Value) -> bool {
    left == right || ordering(left, right) == Some(Ordering::Equal)
}

/// ISO-8601 strings sort chronologically, so date operators reuse the string
/// ordering instead of parsing dates.
// shortcut: non-ISO date strings compare lexicographically, upgrade to real date parsing when a workflow needs locale or offset-aware dates.
fn ordering(left: &Value, right: &Value) -> Option<Ordering> {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => left.as_f64()?.partial_cmp(&right.as_f64()?),
        (Value::Number(left), Value::String(right)) => {
            left.as_f64()?.partial_cmp(&number_of(right)?)
        }
        (Value::String(left), Value::Number(right)) => {
            number_of(left)?.partial_cmp(&right.as_f64()?)
        }
        (Value::String(left), Value::String(right)) => Some(left.cmp(right)),
        _ => None,
    }
}

fn number_of(text: &str) -> Option<f64> {
    text.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::items::item;
    use serde_json::json;

    fn context() -> RunContext {
        RunContext {
            now_ms: 0,
            execution_id: "e".into(),
            workflow_name: "W".into(),
            iteration: 0,
        }
    }

    fn one(items: Vec<Item>) -> BTreeMap<String, Items> {
        BTreeMap::from([("in".to_string(), items)])
    }

    fn ports(list: Vec<(&str, Vec<Item>)>) -> BTreeMap<String, Items> {
        list.into_iter()
            .map(|(name, items)| (name.to_string(), items))
            .collect()
    }

    #[test]
    fn triggers_with_empty_input_emit_one_item() -> Result<()> {
        let empty = BTreeMap::new();
        for node_type in ["n8n-nodes-base.manualTrigger", "n8n-nodes-base.webhook"] {
            let out = run(node_type, &json!({}), &empty, &context())?;
            assert_eq!(out[0].items.len(), 1, "{node_type}");
            assert_eq!(out[0].items[0].json, json!({}));
        }
        let context = RunContext {
            now_ms: 1_700_000_000_123,
            ..context()
        };
        let out = run(
            "n8n-nodes-base.scheduleTrigger",
            &json!({}),
            &empty,
            &context,
        )?;
        assert_eq!(out[0].items.len(), 1);
        assert_eq!(
            out[0].items[0].json,
            json!({"timestamp": "2023-11-14T22:13:20.123Z"})
        );
        Ok(())
    }

    #[test]
    fn core_nodes_transform_items() -> Result<()> {
        let context = RunContext {
            now_ms: 0,
            execution_id: "e".into(),
            workflow_name: "W".into(),
            iteration: 0,
        };
        let inputs = one(vec![item(json!({"a":1})), item(json!({"a":5}))]);
        let set = run(
            "n8n-nodes-base.set",
            &json!({"values":{"string":[{"name":"b","value":"x"}]}}),
            &inputs,
            &context,
        )?;
        assert_eq!(set[0].items[0].json["b"], json!("x"));
        let branch = run(
            "n8n-nodes-base.if",
            &json!({"conditions":{"number":[{"value1":"={{ $json.a }}","operator":{"operation":"gt"},"value2":2}]}}),
            &inputs,
            &context,
        )?;
        assert_eq!(branch[0].items.len(), 1);
        assert_eq!(branch[1].items.len(), 1);
        assert_eq!(branch[0].port, "out");
        assert_eq!(branch[1].port, "out1");
        let merged = run(
            "n8n-nodes-base.merge",
            &json!({"mode":"append"}),
            &inputs,
            &context,
        )?;
        assert_eq!(merged[0].items.len(), 2);
        let noop = run("n8n-nodes-base.noOp", &json!({}), &inputs, &context)?;
        assert_eq!(noop[0].items.len(), 2);
        assert!(
            run(
                "n8n-nodes-base.executeWorkflow",
                &json!({}),
                &inputs,
                &context
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn set_keeps_only_set_values_and_writes_dot_paths() -> Result<()> {
        let inputs = one(vec![item(json!({"a":1,"nested":{"keep":2}}))]);
        let parameters = json!({
            "values":{
                "number":[{"name":"nested.count","value":"={{ $json.a }}"}],
                "boolean":[{"name":"ok","value":true}]
            },
            "options":{"keepOnlySet":true}
        });
        let outputs = run("n8n-nodes-base.set", &parameters, &inputs, &context())?;
        assert_eq!(
            outputs[0].items[0].json,
            json!({"nested":{"count":1},"ok":true})
        );
        Ok(())
    }

    #[test]
    fn set_assigns_array_and_object_buckets_verbatim() -> Result<()> {
        let inputs = one(vec![item(json!({"keep":1}))]);
        let parameters = json!({"values":{
            "array":[{"name":"list","value":[1,{"a":2}]}],
            "object":[{"name":"meta","value":{"k":"v"}}]
        }});
        let outputs = run("n8n-nodes-base.set", &parameters, &inputs, &context())?;
        assert_eq!(
            outputs[0].items[0].json,
            json!({"keep":1,"list":[1,{"a":2}],"meta":{"k":"v"}})
        );
        Ok(())
    }

    #[test]
    fn if_combines_conditions_with_or() -> Result<()> {
        let inputs = one(vec![item(json!({"a":1})), item(json!({"a":9}))]);
        let parameters = json!({"conditions":{"combinator":"or","conditions":[
            {"leftValue":"={{ $json.a }}","rightValue":2,"operator":{"operation":"lt"}},
            {"leftValue":"={{ $json.a }}","rightValue":5,"operator":{"operation":"gt"}}
        ]}});
        let outputs = run("n8n-nodes-base.if", &parameters, &inputs, &context())?;
        assert_eq!(outputs[0].items.len(), 2);
        assert!(outputs[1].items.is_empty());
        Ok(())
    }

    #[test]
    fn switch_routes_to_rule_and_fallback_ports() -> Result<()> {
        let inputs = one(vec![
            item(json!({"a":1})),
            item(json!({"a":9})),
            item(json!({"a":3})),
        ]);
        let parameters = json!({"rules":{"values":[
            {"conditions":{"conditions":[{"leftValue":"={{ $json.a }}","rightValue":2,"operator":{"operation":"lt"}}]}},
            {"conditions":{"conditions":[{"leftValue":"={{ $json.a }}","rightValue":5,"operator":{"operation":"gt"}}]}}
        ]}});
        let outputs = run("n8n-nodes-base.switch", &parameters, &inputs, &context())?;
        let ports: Vec<&str> = outputs.iter().map(|output| output.port.as_str()).collect();
        assert_eq!(ports, ["out", "out1", "out2"]);
        assert_eq!(outputs[0].items[0].json, json!({"a":1}));
        assert_eq!(outputs[1].items[0].json, json!({"a":9}));
        assert_eq!(outputs[2].items[0].json, json!({"a":3}));
        Ok(())
    }

    #[test]
    fn switch_fallback_output_accepts_an_index_or_none() -> Result<()> {
        let inputs = one(vec![item(json!({"a":1})), item(json!({"a":3}))]);
        let rules = json!({"values":[
            {"conditions":{"conditions":[{"leftValue":"={{ $json.a }}","rightValue":2,"operator":{"operation":"lt"}}]}},
            {"conditions":{"conditions":[{"leftValue":"={{ $json.a }}","rightValue":9,"operator":{"operation":"gt"}}]}}
        ]});
        let mut parameters = json!({"rules":rules, "options":{"fallbackOutput":0}});
        let outputs = run("n8n-nodes-base.switch", &parameters, &inputs, &context())?;
        assert_eq!(outputs[0].items.len(), 2);
        assert!(outputs[1].items.is_empty());

        parameters["options"]["fallbackOutput"] = json!("none");
        let outputs = run("n8n-nodes-base.switch", &parameters, &inputs, &context())?;
        assert_eq!(outputs.len(), 3);
        assert_eq!(outputs[0].items.len(), 1);
        assert!(outputs[1].items.is_empty());
        assert!(outputs[2].items.is_empty());
        Ok(())
    }

    #[test]
    fn merge_append_concatenates_ports_in_order() -> Result<()> {
        let inputs = ports(vec![
            ("in", vec![item(json!({"p":1}))]),
            ("in1", vec![item(json!({"p":2}))]),
        ]);
        let outputs = run(
            "n8n-nodes-base.merge",
            &json!({"mode":"append"}),
            &inputs,
            &context(),
        )?;
        assert_eq!(outputs.len(), 1);
        assert_eq!(outputs[0].items[0].json, json!({"p":1}));
        assert_eq!(outputs[0].items[1].json, json!({"p":2}));
        Ok(())
    }

    #[test]
    fn merge_by_fields_combines_matching_items_across_ports() -> Result<()> {
        let inputs = ports(vec![
            (
                "in",
                vec![item(json!({"id":1,"a":"x"})), item(json!({"id":2}))],
            ),
            ("in1", vec![item(json!({"id":1,"b":"y"}))]),
        ]);
        let parameters =
            json!({"mode":"combine","combineBy":"combineByFields","fieldsToMatchString":"id"});
        let outputs = run("n8n-nodes-base.merge", &parameters, &inputs, &context())?;
        assert_eq!(outputs[0].items.len(), 2);
        assert_eq!(outputs[0].items[0].json, json!({"id":1,"a":"x","b":"y"}));
        assert_eq!(outputs[0].items[1].json, json!({"id":2}));
        Ok(())
    }

    #[test]
    fn merge_combines_by_position_and_omits_missing() -> Result<()> {
        let inputs = ports(vec![
            ("in", vec![item(json!({"a":1})), item(json!({"a":2}))]),
            ("in1", vec![item(json!({"b":3}))]),
        ]);
        let parameters = json!({"mode":"combine","combineBy":"combineByPosition"});
        let outputs = run("n8n-nodes-base.merge", &parameters, &inputs, &context())?;
        assert_eq!(outputs[0].items.len(), 2);
        assert_eq!(outputs[0].items[0].json, json!({"a":1,"b":3}));
        assert_eq!(outputs[0].items[1].json, json!({"a":2}));
        Ok(())
    }

    #[test]
    fn merge_choose_branch_picks_the_input_port() -> Result<()> {
        let inputs = ports(vec![
            ("in", vec![item(json!({"p":1}))]),
            ("in1", vec![item(json!({"p":2}))]),
        ]);
        let first = json!({"mode":"chooseBranch","output":"input1"});
        assert_eq!(
            run("n8n-nodes-base.merge", &first, &inputs, &context())?[0].items,
            vec![item(json!({"p":1}))]
        );
        let second = json!({"mode":"chooseBranch","output":"input2"});
        assert_eq!(
            run("n8n-nodes-base.merge", &second, &inputs, &context())?[0].items,
            vec![item(json!({"p":2}))]
        );
        let empty = json!({"mode":"chooseBranch","output":"empty"});
        assert!(
            run("n8n-nodes-base.merge", &empty, &inputs, &context())?[0]
                .items
                .is_empty()
        );
        let missing = json!({"mode":"chooseBranch","output":"input9"});
        assert!(
            run("n8n-nodes-base.merge", &missing, &inputs, &context())?[0]
                .items
                .is_empty()
        );
        assert!(
            run(
                "n8n-nodes-base.merge",
                &json!({"mode":"chooseBranch"}),
                &inputs,
                &context()
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn merge_choose_branch_reads_use_data_of_input() -> Result<()> {
        let inputs = ports(vec![
            ("in", vec![item(json!({"p":1}))]),
            ("in1", vec![item(json!({"p":2}))]),
        ]);
        let second = json!({"mode":"chooseBranch","useDataOfInput":2});
        assert_eq!(
            run("n8n-nodes-base.merge", &second, &inputs, &context())?[0].items,
            vec![item(json!({"p":2}))]
        );
        let string = json!({"mode":"chooseBranch","useDataOfInput":"2"});
        assert_eq!(
            run("n8n-nodes-base.merge", &string, &inputs, &context())?[0].items,
            vec![item(json!({"p":2}))]
        );
        Ok(())
    }

    #[test]
    fn switch_bounds_ports_against_a_huge_fallback_index() -> Result<()> {
        let inputs = one(vec![item(json!({"a":1})), item(json!({"a":9}))]);
        let parameters = json!({
            "rules":{"values":[
                {"conditions":{"conditions":[{"leftValue":"={{ $json.a }}","rightValue":2,"operator":{"operation":"lt"}}]}}
            ]},
            "options":{"fallbackOutput":1_000_000_000}
        });
        let outputs = run("n8n-nodes-base.switch", &parameters, &inputs, &context())?;
        assert_eq!(outputs.len(), 2);
        assert_eq!(outputs[0].items.len(), 1);
        assert_eq!(outputs[1].items.len(), 1);
        let empty = run(
            "n8n-nodes-base.switch",
            &json!({"options":{"fallbackOutput":1_000_000_000}}),
            &inputs,
            &context(),
        )?;
        assert_eq!(empty.len(), 1);
        assert_eq!(empty[0].items.len(), 2);
        Ok(())
    }

    #[test]
    fn merge_without_match_fields_errors() {
        let inputs = one(vec![item(json!({"id":1}))]);
        let parameters = json!({"mode":"combine","combineBy":"combineByFields"});
        assert!(run("n8n-nodes-base.merge", &parameters, &inputs, &context()).is_err());
    }

    #[test]
    fn split_in_batches_advances_with_iteration() -> Result<()> {
        let inputs = one((0..5).map(|index| item(json!({"i":index}))).collect());
        let parameters = json!({"batchSize":2});
        let first = run(
            "n8n-nodes-base.splitInBatches",
            &parameters,
            &inputs,
            &context(),
        )?;
        assert_eq!(first[0].port, "out");
        assert_eq!(first[1].port, "out1");
        assert_eq!(first[1].items.len(), 2);
        assert_eq!(first[0].items.len(), 3);
        let second = run(
            "n8n-nodes-base.splitInBatches",
            &parameters,
            &inputs,
            &RunContext {
                iteration: 1,
                ..context()
            },
        )?;
        assert_eq!(second[1].items[0].json, json!({"i":2}));
        assert_eq!(second[0].items.len(), 1);
        let last = run(
            "n8n-nodes-base.splitInBatches",
            &parameters,
            &inputs,
            &RunContext {
                iteration: 2,
                ..context()
            },
        )?;
        assert_eq!(last[1].items.len(), 1);
        assert!(last[0].items.is_empty());
        Ok(())
    }

    #[test]
    fn condition_loop_is_not_a_native_pass_through() {
        let inputs = one(vec![item(json!({"a":1}))]);
        assert!(run("condition_loop", &json!({}), &inputs, &context()).is_err());
    }

    #[test]
    fn missing_input_port_is_empty() -> Result<()> {
        let outputs = run(
            "n8n-nodes-base.noOp",
            &json!({}),
            &BTreeMap::new(),
            &context(),
        )?;
        assert!(outputs[0].items.is_empty());
        Ok(())
    }

    #[test]
    fn adversarial_parameters_error_instead_of_panicking() {
        let inputs = one(vec![item(json!({"a":1}))]);
        let context = context();
        assert!(
            run(
                "n8n-nodes-base.set",
                &json!({"values":{"number":[{"name":"n","value":"abc"}]}}),
                &inputs,
                &context
            )
            .is_err()
        );
        assert!(
            run(
                "n8n-nodes-base.set",
                &json!({"values":"oops","options":7}),
                &inputs,
                &context
            )
            .is_ok()
        );
        assert!(
            run(
                "n8n-nodes-base.set",
                &json!({"values":{"string":[{"value":"x"}]}}),
                &inputs,
                &context
            )
            .is_err()
        );
        assert!(
            run(
                "n8n-nodes-base.if",
                &json!({"conditions":"oops"}),
                &inputs,
                &context
            )
            .is_ok()
        );
        assert!(run("n8n-nodes-base.if", &json!({"conditions":{"number":[{"value1":"={{ $json.a }}","operator":{"operation":"wat"},"value2":1}]}}), &inputs, &context).is_err());
        assert!(
            run(
                "n8n-nodes-base.if",
                &json!({"conditions":{"conditions":[{"leftValue":"={{ $json.a[0] }}"}]}}),
                &inputs,
                &context
            )
            .is_err()
        );
        assert!(
            run(
                "n8n-nodes-base.switch",
                &json!({"rules":7}),
                &inputs,
                &context
            )
            .is_ok()
        );
        assert!(
            run(
                "n8n-nodes-base.switch",
                &json!({"options":{"fallbackOutput":true}}),
                &inputs,
                &context
            )
            .is_ok()
        );
        assert!(
            run(
                "n8n-nodes-base.merge",
                &json!({"mode":"nonsense"}),
                &inputs,
                &context
            )
            .is_err()
        );
        assert!(
            run(
                "n8n-nodes-base.merge",
                &json!({"mode":"combine","combineBy":"nonsense"}),
                &inputs,
                &context
            )
            .is_err()
        );
        assert!(
            run(
                "n8n-nodes-base.splitInBatches",
                &json!({"batchSize":"x"}),
                &inputs,
                &context
            )
            .is_ok()
        );
        assert!(run("n8n-nodes-base.stickyNote", &json!(null), &inputs, &context).is_ok());
        assert!(run("n8n-nodes-base.unheardOf", &json!({}), &inputs, &context).is_err());
    }

    #[test]
    fn script_expressions_ask_for_the_script_worker() {
        let inputs = one(vec![item(json!({}))]);
        let parameters = json!({"values":{"string":[{"name":"b","value":"={{ $now }}"}]}});
        let error = run("n8n-nodes-base.set", &parameters, &inputs, &context()).err();
        assert!(error.is_some_and(|error| error.to_string().contains("script worker")));
    }
}
