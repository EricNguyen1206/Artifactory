use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::{
    CoordinatorRef, Edge, EdgeBranch, EdgeKind, Endpoint, ExecutionPolicy, GraphV2, Node, OnError,
    Port, PortDirection, PortType,
};

pub const WU_KEY: &str = "wu";

/// Node types Wu can run; anything else stays unresolved after import.
// shortcut: hardcoded until Task 6's schema catalog can answer this, then
// delegate to it so the two cannot drift.
const KNOWN_NODES: [&str; 19] = [
    "n8n-nodes-base.manualTrigger",
    "n8n-nodes-base.scheduleTrigger",
    "n8n-nodes-base.webhook",
    "n8n-nodes-base.noOp",
    "n8n-nodes-base.set",
    "n8n-nodes-base.if",
    "n8n-nodes-base.switch",
    "n8n-nodes-base.merge",
    "n8n-nodes-base.splitInBatches",
    "n8n-nodes-base.code",
    "n8n-nodes-base.httpRequest",
    "n8n-nodes-base.stickyNote",
    "n8n-nodes-base.executeWorkflow",
    "n8n-nodes-base.filter",
    "context_file",
    "skill",
    "harness_step",
    "db_query",
    "condition_loop",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WuMeta {
    pub id: Uuid,
    pub profile: Uuid,
    #[serde(default)]
    pub workspace: Option<Uuid>,
    pub coordinator: CoordinatorRef,
    pub revision: u64,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowFile {
    #[serde(default)]
    pub name: String,
    pub nodes: Vec<serde_json::Value>,
    pub connections: serde_json::Value,
    #[serde(default)]
    pub settings: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wu: Option<WuMeta>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

pub fn is_n8n(value: &serde_json::Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    let Some(first) = object
        .get("nodes")
        .and_then(|nodes| nodes.as_array())
        .and_then(|nodes| nodes.first())
    else {
        return false;
    };
    first.get("type").is_some_and(serde_json::Value::is_string)
        && first
            .get("parameters")
            .is_some_and(serde_json::Value::is_object)
        && object
            .get("connections")
            .is_some_and(serde_json::Value::is_object)
}

pub fn read(bytes: &[u8]) -> Result<WorkflowFile> {
    let value: serde_json::Value = serde_json::from_slice(bytes)?;
    ensure!(is_n8n(&value), "Not an n8n workflow");
    let file: WorkflowFile = serde_json::from_value(value)?;
    ensure!(
        file.nodes.iter().all(serde_json::Value::is_object),
        "n8n workflow nodes must be objects"
    );
    Ok(file)
}

pub fn write(file: &WorkflowFile) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec_pretty(file)?)
}

pub fn to_graph(file: &WorkflowFile, profile: Uuid) -> Result<GraphV2> {
    ensure!(!profile.is_nil(), "Choose a profile before importing");
    let mut names = HashMap::new();
    let mut ids = HashSet::new();
    let mut nodes = Vec::with_capacity(file.nodes.len());
    for value in &file.nodes {
        let object = value
            .as_object()
            .context("n8n workflow nodes must be objects")?;
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty());
        let id = object
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .or(name)
            .context("Give every n8n node an id")?;
        let name = name.unwrap_or(id);
        ensure!(ids.insert(id.to_owned()), "Duplicate n8n node id: {id}");
        ensure!(
            names.insert(name.to_owned(), id.to_owned()).is_none(),
            "Duplicate n8n node name: {name}"
        );
        let node_type = object
            .get("type")
            .and_then(Value::as_str)
            .context("Give every n8n node a type")?
            .to_owned();
        let type_version = object
            .get("typeVersion")
            .and_then(Value::as_f64)
            .unwrap_or(1.0);
        let on_error = on_error_of(value);
        // n8n stores no output count, so the wired `main` slots are the only
        // signal; `continueErrorOutput` makes the last slot the error branch.
        let slots = main_connections(file, name).len().max(1);
        let (outputs, error) = match on_error {
            OnError::ErrorOutput if slots > 1 => (slots - 1, true),
            _ => (slots, false),
        };
        let mut ports = n8n_ports(&node_type, outputs);
        if error {
            ports.push(flow_port("error", PortDirection::Output));
        }
        let position = object.get("position").and_then(Value::as_array);
        let coordinate = |axis: usize| {
            position
                .and_then(|values| values.get(axis))
                .and_then(Value::as_f64)
                .unwrap_or(0.0) as f32
        };
        nodes.push(Node {
            id: id.to_owned(),
            label: name.to_owned(),
            node_type,
            version: 1,
            type_version,
            parameters: object
                .get("parameters")
                .cloned()
                .unwrap_or_else(|| json!({})),
            on_error,
            retry_on_fail: object
                .get("retryOnFail")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            always_output_data: object
                .get("alwaysOutputData")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            credential: None,
            configuration: Value::Null,
            x: coordinate(0),
            y: coordinate(1),
            ports,
            bindings: Default::default(),
            worker: None,
            policy: ExecutionPolicy::Automatic,
        });
    }

    let mut edge_ids = HashSet::new();
    let mut edges = Vec::new();
    let error_outputs: HashMap<&str, usize> = nodes
        .iter()
        .filter_map(|node| error_output_index(node).map(|index| (node.id.as_str(), index)))
        .collect();
    let connections = file
        .connections
        .as_object()
        .context("n8n connections must be an object")?;
    for (source_name, entry) in connections {
        let source = names
            .get(source_name)
            .with_context(|| format!("Connection source {source_name} is not a node"))?;
        let error_index = error_outputs.get(source.as_str()).copied();
        let Some(main) = entry.get("main").and_then(Value::as_array) else {
            continue;
        };
        for (index, targets) in main.iter().enumerate() {
            let Some(targets) = targets.as_array() else {
                continue;
            };
            for target in targets {
                let target_name =
                    target
                        .get("node")
                        .and_then(Value::as_str)
                        .with_context(|| {
                            format!("Connection from {source_name} needs a target node")
                        })?;
                let target = names.get(target_name).with_context(|| {
                    format!("Connection from {source_name} points at unknown node {target_name}")
                })?;
                let port = match error_index {
                    Some(error) if error == index => "error".to_owned(),
                    _ => output_name(index),
                };
                let id = format!("{source}-{port}-{target}");
                if edge_ids.insert(id.clone()) {
                    edges.push(Edge {
                        id,
                        from: Endpoint {
                            node: source.clone(),
                            port,
                        },
                        to: Endpoint {
                            node: target.clone(),
                            port: "in".into(),
                        },
                        branch: EdgeBranch::Always,
                        kind: EdgeKind::Flow,
                    });
                }
            }
        }
    }

    let wu = file.wu.as_ref();
    Ok(GraphV2 {
        version: 2,
        id: wu.map(|meta| meta.id).unwrap_or_else(Uuid::new_v4),
        name: file.name.clone(),
        description: wu.map(|meta| meta.description.clone()).unwrap_or_default(),
        cwd: wu.and_then(|meta| meta.cwd.clone()),
        profile,
        workspace: wu.and_then(|meta| meta.workspace),
        coordinator: wu
            .map(|meta| meta.coordinator.clone())
            .unwrap_or(CoordinatorRef::Local),
        revision: wu.map(|meta| meta.revision).unwrap_or(1),
        nodes,
        edges,
    })
}

pub fn from_graph(graph: &GraphV2) -> Result<WorkflowFile> {
    ensure!(!graph.profile.is_nil(), "Choose a profile before exporting");
    let mut used = HashSet::new();
    let mut names = HashMap::new();
    for node in &graph.nodes {
        ensure!(
            !node.id.trim().is_empty() && !names.contains_key(&node.id),
            "Give node '{}' a unique ID",
            node.id
        );
        let label = node.label.trim();
        let name = if !label.is_empty() && !used.contains(label) {
            label.to_owned()
        } else {
            node.id.clone()
        };
        ensure!(used.insert(name.clone()), "Duplicate node name: {name}");
        names.insert(node.id.clone(), name);
    }

    let mut nodes = Vec::with_capacity(graph.nodes.len());
    let mut error_indices = HashMap::new();
    for node in &graph.nodes {
        let name = names
            .get(&node.id)
            .with_context(|| format!("{}: name the node", node.id))?;
        let mut object = Map::new();
        object.insert("id".into(), json!(node.id));
        object.insert("name".into(), json!(name));
        object.insert("type".into(), json!(node.node_type));
        object.insert(
            "typeVersion".into(),
            json!(if node.type_version > 0.0 {
                node.type_version
            } else {
                1.0
            }),
        );
        object.insert(
            "parameters".into(),
            if node.parameters.is_null() {
                json!({})
            } else {
                ensure!(
                    node.parameters.is_object(),
                    "{}: n8n parameters must be an object",
                    node.id
                );
                node.parameters.clone()
            },
        );
        object.insert(
            "position".into(),
            Value::Array(vec![coordinate_value(node.x), coordinate_value(node.y)]),
        );
        match node.on_error {
            OnError::Stop => {}
            OnError::Continue => {
                object.insert("onError".into(), json!("continueRegularOutput"));
            }
            OnError::ErrorOutput => {
                object.insert("onError".into(), json!("continueErrorOutput"));
            }
        }
        if node.retry_on_fail {
            object.insert("retryOnFail".into(), json!(true));
        }
        if node.always_output_data {
            object.insert("alwaysOutputData".into(), json!(true));
        }
        if let Some(index) = error_output_index(node) {
            ensure!(
                node.on_error == OnError::ErrorOutput,
                "{}.error: set onError to continueErrorOutput before exporting",
                node.id
            );
            error_indices.insert(node.id.clone(), index);
        }
        nodes.push(Value::Object(object));
    }

    let mut connections: BTreeMap<String, Vec<Vec<Value>>> = BTreeMap::new();
    let mut seen = HashSet::new();
    for edge in &graph.edges {
        ensure!(
            edge.kind == EdgeKind::Flow,
            "{}: only flow edges export to n8n",
            edge.id
        );
        let index = match edge.from.port.as_str() {
            "error" => *error_indices.get(&edge.from.node).with_context(|| {
                format!(
                    "{}.error: add an error output before exporting",
                    edge.from.node
                )
            })?,
            port => match port.strip_prefix("out") {
                Some("") => 0,
                Some(digits) => {
                    let index = digits.parse::<usize>().with_context(|| {
                        format!(
                            "{}.{port}: rename the output to out or outN",
                            edge.from.node
                        )
                    })?;
                    ensure!(
                        index > 0,
                        "{}.{port}: rename the output to out or outN",
                        edge.from.node
                    );
                    index
                }
                None => anyhow::bail!(
                    "{}.{}: rename the output to out, outN or error",
                    edge.from.node,
                    edge.from.port
                ),
            },
        };
        let source = names
            .get(&edge.from.node)
            .with_context(|| format!("{}: add the source node", edge.id))?;
        let target = names
            .get(&edge.to.node)
            .with_context(|| format!("{}: add the target node", edge.id))?;
        ensure!(
            seen.insert((source.clone(), index, target.clone())),
            "{}: remove the duplicate connection",
            edge.id
        );
        let slots = connections.entry(source.clone()).or_default();
        if slots.len() <= index {
            slots.resize(index + 1, Vec::new());
        }
        slots[index].push(json!({"node": target, "type": "main", "index": 0}));
    }
    let connections = Value::Object(
        connections
            .into_iter()
            .map(|(source, main)| (source, json!({"main": main})))
            .collect(),
    );

    Ok(WorkflowFile {
        name: graph.name.clone(),
        nodes,
        connections,
        settings: json!({}),
        wu: Some(WuMeta {
            id: graph.id,
            profile: graph.profile,
            workspace: graph.workspace,
            coordinator: graph.coordinator.clone(),
            revision: graph.revision,
            cwd: graph.cwd.clone(),
            description: graph.description.clone(),
        }),
        extra: Map::new(),
    })
}

pub fn unresolved(graph: &GraphV2) -> Vec<String> {
    graph
        .nodes
        .iter()
        .filter(|node| !KNOWN_NODES.contains(&node.node_type.as_str()))
        .map(|node| node.id.clone())
        .collect()
}

pub fn n8n_ports(_node_type: &str, outputs: usize) -> Vec<Port> {
    let mut ports = vec![flow_port("in", PortDirection::Input)];
    ports.extend((0..outputs).map(|index| flow_port(&output_name(index), PortDirection::Output)));
    ports
}

fn flow_port(name: &str, direction: PortDirection) -> Port {
    Port {
        name: name.into(),
        direction,
        kind: PortType::Flow,
        required: false,
    }
}

/// n8n stores canvas positions as whole numbers in practice; keep them that
/// way so an exported file diffs cleanly against the imported original.
fn coordinate_value(value: f32) -> Value {
    match value.fract() {
        0.0 => json!(value as i64),
        _ => json!(value),
    }
}

fn output_name(index: usize) -> String {
    if index == 0 {
        "out".to_owned()
    } else {
        format!("out{index}")
    }
}

/// n8n routes the error branch through the last `main` slot when `onError` is
/// `continueErrorOutput`, so that slot's index is the count of regular outputs.
fn error_output_index(node: &Node) -> Option<usize> {
    node.ports
        .iter()
        .any(|port| port.direction == PortDirection::Output && port.name == "error")
        .then(|| {
            node.ports
                .iter()
                .filter(|port| port.direction == PortDirection::Output && port.name != "error")
                .count()
        })
}

fn on_error_of(node: &Value) -> OnError {
    match node.get("onError").and_then(Value::as_str) {
        Some("continueRegularOutput") => OnError::Continue,
        Some("continueErrorOutput") => OnError::ErrorOutput,
        _ if node.get("continueOnFail").and_then(Value::as_bool) == Some(true) => OnError::Continue,
        _ => OnError::Stop,
    }
}

fn main_connections<'a>(file: &'a WorkflowFile, name: &str) -> &'a [Value] {
    file.connections
        .get(name)
        .and_then(|entry| entry.get("main"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EdgeKind, WorkflowGraph};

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
        assert_eq!(
            again["nodes"][0]["unknownNodeKey"]["keep"],
            serde_json::json!(true)
        );
        Ok(())
    }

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

    #[test]
    fn n8n_round_trip_keeps_error_output_and_settings() -> Result<()> {
        let source = br#"{"name":"W","nodes":[
        {"parameters":{"url":"u"},"type":"n8n-nodes-base.httpRequest","typeVersion":4.2,"position":[0,0],"id":"h","name":"HTTP","onError":"continueErrorOutput","retryOnFail":true},
        {"parameters":{"a":1},"type":"community.unknown","typeVersion":3,"position":[100,0],"id":"u","name":"U"},
        {"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[200,0],"id":"n","name":"N"}],
      "connections":{"HTTP":{"main":[[{"node":"N","type":"main","index":0}],[{"node":"U","type":"main","index":0}]]},"U":{"main":[[{"node":"N","type":"main","index":0}]]}}}"#;
        let graph = to_graph(&read(source)?, Uuid::new_v4())?;
        let http = graph
            .nodes
            .iter()
            .find(|node| node.id == "h")
            .expect("http");
        assert_eq!(
            http.ports
                .iter()
                .map(|port| port.name.as_str())
                .collect::<Vec<_>>(),
            ["in", "out", "error"]
        );
        assert_eq!(http.on_error, OnError::ErrorOutput);
        assert!(http.retry_on_fail);
        let error = graph
            .edges
            .iter()
            .find(|edge| edge.from.port == "error")
            .expect("error edge");
        assert_eq!(
            (error.from.node.as_str(), error.to.node.as_str()),
            ("h", "u")
        );
        let exported = serde_json::to_value(from_graph(&graph)?)?;
        let original: Value = serde_json::from_slice(source)?;
        for key in [
            "parameters",
            "typeVersion",
            "onError",
            "retryOnFail",
            "position",
        ] {
            assert_eq!(
                exported["nodes"][0][key], original["nodes"][0][key],
                "{key}"
            );
        }
        for source in ["HTTP", "U"] {
            assert_eq!(
                exported["connections"][source],
                original["connections"][source]
            );
        }
        Ok(())
    }

    #[test]
    fn n8n_detected_by_shape_not_version() -> Result<()> {
        let bytes = br#"{"nodes":[{"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[0,0],"id":"a"}],"connections":{}}"#;
        assert!(matches!(
            crate::read_document(bytes)?,
            crate::Document::N8n(_)
        ));
        Ok(())
    }
}
