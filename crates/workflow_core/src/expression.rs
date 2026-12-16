use std::collections::BTreeMap;

use anyhow::{Result, bail, ensure};
use serde_json::Value;

use crate::items::Items;

/// What a `{{ }}` expression may read while evaluating in Rust.
pub struct Scope<'a> {
    pub json: Option<&'a Value>,
    pub nodes: &'a BTreeMap<String, &'a Items>,
    pub parameters: &'a Value,
    pub now_ms: i64,
    pub execution_id: &'a str,
    pub workflow_name: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathStep {
    Key(String),
    Index(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    Text(String),
    /// The root is the first step (`$json` or `$node`, then name and `json`) so
    /// errors can name the expression the user wrote.
    Path(Vec<PathStep>),
    Script(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Compiled {
    Value(Value),
    Template(Vec<Segment>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Value(Value),
    NeedsScript(Vec<String>),
}

pub fn compile(raw: &Value) -> Result<Compiled> {
    let Some(text) = raw.as_str() else {
        return Ok(Compiled::Value(raw.clone()));
    };
    let mut segments = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        if start > 0 {
            let text_segment = &rest[..start];
            ensure!(
                !text_segment.contains("}}"),
                "Unbalanced `}}}}` in expression `{text}`"
            );
            segments.push(Segment::Text(text_segment.to_string()));
        }
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            bail!("Unbalanced `{{{{` in expression `{text}`");
        };
        let source = after[..end].trim();
        ensure!(!source.is_empty(), "Empty expression in `{text}`");
        segments.push(match parse_path(source) {
            Some(steps) => Segment::Path(steps),
            None => Segment::Script(source.to_string()),
        });
        rest = &after[end + 2..];
    }
    ensure!(
        !rest.contains("}}"),
        "Unbalanced `}}}}` in expression `{text}`"
    );
    if segments.is_empty() {
        return Ok(Compiled::Value(raw.clone()));
    }
    if !rest.is_empty() {
        segments.push(Segment::Text(rest.to_string()));
    }
    Ok(Compiled::Template(segments))
}

pub fn evaluate(compiled: &Compiled, scope: &Scope) -> Result<Outcome> {
    let segments = match compiled {
        Compiled::Value(value) => return Ok(Outcome::Value(value.clone())),
        Compiled::Template(segments) => segments,
    };
    let scripts: Vec<String> = segments
        .iter()
        .filter_map(|segment| match segment {
            Segment::Script(source) => Some(source.clone()),
            _ => None,
        })
        .collect();
    if !scripts.is_empty() {
        return Ok(Outcome::NeedsScript(scripts));
    }
    if let [Segment::Path(steps)] = segments.as_slice() {
        return Ok(Outcome::Value(resolve(steps, scope)?));
    }
    let mut rendered = String::new();
    for segment in segments {
        match segment {
            Segment::Text(text) => rendered.push_str(text),
            Segment::Path(steps) => rendered.push_str(&as_text(&resolve(steps, scope)?)),
            Segment::Script(source) => {
                bail!("Expression `{source}` needs the script sandbox")
            }
        }
    }
    Ok(Outcome::Value(Value::String(rendered)))
}

/// `script_results` are the values the sandbox returned, in the order
/// `evaluate` reported the script sources.
pub fn render(compiled: &Compiled, scope: &Scope, script_results: &[Value]) -> Result<Value> {
    let segments = match compiled {
        Compiled::Value(value) => return Ok(value.clone()),
        Compiled::Template(segments) => segments,
    };
    if let [segment] = segments.as_slice() {
        return match segment {
            Segment::Text(text) => Ok(Value::String(text.clone())),
            Segment::Path(steps) => resolve(steps, scope),
            Segment::Script(source) => script_results
                .first()
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("No script result for expression `{source}`")),
        };
    }
    let mut rendered = String::new();
    let mut script_index = 0;
    for segment in segments {
        match segment {
            Segment::Text(text) => rendered.push_str(text),
            Segment::Path(steps) => rendered.push_str(&as_text(&resolve(steps, scope)?)),
            Segment::Script(source) => {
                let result = script_results
                    .get(script_index)
                    .ok_or_else(|| anyhow::anyhow!("No script result for expression `{source}`"))?;
                rendered.push_str(&as_text(result));
                script_index += 1;
            }
        }
    }
    Ok(Value::String(rendered))
}

fn resolve(steps: &[PathStep], scope: &Scope) -> Result<Value> {
    let expression = format_path(steps);
    let null = Value::Null;
    let (mut current, consumed) = match steps {
        [PathStep::Key(root), ..] if root == "$json" => (scope.json.unwrap_or(&null), 1),
        [
            PathStep::Key(root),
            PathStep::Key(name),
            PathStep::Key(_),
            ..,
        ] if root == "$node" => {
            let json = scope
                .nodes
                .get(name)
                .and_then(|items| items.first())
                .map_or(&null, |item| &item.json);
            (json, 3)
        }
        _ => bail!("Expression `{expression}` is not a supported path"),
    };
    for step in &steps[consumed..] {
        current = match step {
            PathStep::Key(key) => current.get(key).unwrap_or(&null),
            PathStep::Index(index) => match current {
                Value::Array(items) => items.get(*index).unwrap_or(&null),
                _ => bail!("Expression `{expression}`: index applied to a non-array"),
            },
        };
    }
    Ok(current.clone())
}

fn parse_path(source: &str) -> Option<Vec<PathStep>> {
    let mut steps = Vec::new();
    let mut rest = if let Some(rest) = source.strip_prefix("$json") {
        steps.push(PathStep::Key("$json".to_string()));
        rest
    } else if let Some(rest) = source.strip_prefix("$node") {
        let rest = rest.strip_prefix('[')?.strip_prefix('"')?;
        let (name, rest) = parse_quoted(rest)?;
        let rest = rest.strip_prefix(']')?.strip_prefix(".json")?;
        steps.extend([
            PathStep::Key("$node".to_string()),
            PathStep::Key(name),
            PathStep::Key("json".to_string()),
        ]);
        rest
    } else {
        return None;
    };

    loop {
        if rest.is_empty() {
            return Some(steps);
        }
        if let Some(after) = rest.strip_prefix('.') {
            let key_len = after
                .find(|character: char| {
                    !(character.is_alphanumeric() || character == '_' || character == '$')
                })
                .unwrap_or(after.len());
            if key_len == 0 {
                return None;
            }
            steps.push(PathStep::Key(after[..key_len].to_string()));
            rest = &after[key_len..];
        } else if let Some(after) = rest.strip_prefix('[') {
            if let Some(after) = after.strip_prefix('"') {
                let (key, after) = parse_quoted(after)?;
                steps.push(PathStep::Key(key));
                rest = after.strip_prefix(']')?;
            } else {
                let end = after.find(']')?;
                let index = after[..end].parse().ok()?;
                steps.push(PathStep::Index(index));
                rest = &after[end + 1..];
            }
        } else {
            return None;
        }
    }
}

/// `input` starts after the opening quote.
fn parse_quoted(input: &str) -> Option<(String, &str)> {
    let mut value = String::new();
    let mut escaped = false;
    for (index, character) in input.char_indices() {
        if escaped {
            value.push(character);
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else if character == '"' {
            return Some((value, &input[index + 1..]));
        } else {
            value.push(character);
        }
    }
    None
}

fn format_path(steps: &[PathStep]) -> String {
    let node = matches!(steps.first(), Some(PathStep::Key(root)) if root == "$node");
    let mut out = String::new();
    for (position, step) in steps.iter().enumerate() {
        match (position, step) {
            (0, PathStep::Key(root)) => out.push_str(root),
            (1, PathStep::Key(name)) if node => out.push_str(&format!("[\"{name}\"]")),
            (2, PathStep::Key(_)) if node => out.push_str(".json"),
            (_, PathStep::Key(key)) => {
                out.push('.');
                out.push_str(key);
            }
            (_, PathStep::Index(index)) => out.push_str(&format!("[{index}]")),
        }
    }
    out
}

fn as_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        value => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::items::item;
    use serde_json::json;

    #[test]
    fn expressions_resolve_paths_and_defer_scripts() -> Result<()> {
        let read = vec![item(json!({"rows":[{"id":7}]}))];
        let nodes = BTreeMap::from([("Read".to_string(), &read)]);
        let scope = Scope {
            json: Some(&json!({"a":{"b":[1,2]}})),
            nodes: &nodes,
            parameters: &json!({}),
            now_ms: 0,
            execution_id: "e",
            workflow_name: "W",
        };
        assert_eq!(
            evaluate(&compile(&json!("{{ $json.a.b[1] }}"))?, &scope)?,
            Outcome::Value(json!(2))
        );
        assert_eq!(
            evaluate(
                &compile(&json!("x={{ $node[\"Read\"].json.rows[0].id }}"))?,
                &scope
            )?,
            Outcome::Value(json!("x=7"))
        );
        assert_eq!(
            evaluate(&compile(&json!("{{ $now.toISO() }}"))?, &scope)?,
            Outcome::NeedsScript(vec!["$now.toISO()".into()])
        );
        assert!(compile(&json!("{{ unterminated ")).is_err());
        Ok(())
    }

    #[test]
    fn render_substitutes_script_results_in_order() -> Result<()> {
        let compiled = compile(&json!("{{ $now }} and {{ $today }}"))?;
        let nodes = BTreeMap::new();
        let scope = Scope {
            json: None,
            nodes: &nodes,
            parameters: &json!({}),
            now_ms: 0,
            execution_id: "e",
            workflow_name: "W",
        };
        assert_eq!(
            render(&compiled, &scope, &[json!(1), json!(2)])?,
            json!("1 and 2")
        );
        Ok(())
    }

    #[test]
    fn errors_name_the_expression() -> Result<()> {
        let nodes = BTreeMap::new();
        let scope = Scope {
            json: Some(&json!({"a":1})),
            nodes: &nodes,
            parameters: &json!({}),
            now_ms: 0,
            execution_id: "e",
            workflow_name: "W",
        };
        let message = evaluate(&compile(&json!("{{ $json.a[0] }}"))?, &scope)
            .err()
            .map(|error| error.to_string());
        assert!(message.is_some_and(|message| message.contains("$json.a[0]")));
        assert!(compile(&json!("{{ }}")).is_err());
        assert!(compile(&json!("a }} b")).is_err());
        assert!(compile(&json!("a }} b {{ $json }}")).is_err());
        Ok(())
    }

    #[test]
    fn render_interleaves_paths_and_scripts() -> Result<()> {
        let compiled = compile(&json!("{{ $json.a }} and {{ $now }} on {{ $json.b }}"))?;
        let nodes = BTreeMap::new();
        let json = json!({"a":1,"b":2});
        let scope = Scope {
            json: Some(&json),
            nodes: &nodes,
            parameters: &json!({}),
            now_ms: 0,
            execution_id: "e",
            workflow_name: "W",
        };
        assert_eq!(
            render(&compiled, &scope, &[json!(42)])?,
            json!("1 and 42 on 2")
        );
        Ok(())
    }
}
