use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::{
    Catalog, CoordinatorRef, Edge, EdgeBranch, EdgeKind, Endpoint, ExecutionPolicy, GraphV2, Node,
    OnError, Port, PortDirection, PortType,
};

pub const WU_KEY: &str = "wu";
/// Node key holding the Wu credential id; n8n files have no place for it, so export drops it.
pub const CREDENTIAL_KEY: &str = "wuCredential";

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

/// Classifies bytes as n8n without building a `Value`: serde_json's recursion
/// limit would reject a deeply nested file that the format probe must still
/// be able to classify.
pub fn looks_like_n8n(bytes: &[u8]) -> Result<bool> {
    use serde::Deserializer;
    use serde::de::{Deserialize, IgnoredAny, MapAccess, SeqAccess, Visitor};
    use std::fmt;

    #[derive(Clone, Copy, PartialEq)]
    enum Want {
        Text,
        Object,
    }

    struct Is(Want);

    impl<'de> Visitor<'de> for Is {
        type Value = bool;

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("any JSON value")
        }

        fn visit_str<E>(self, _: &str) -> Result<bool, E> {
            Ok(self.0 == Want::Text)
        }

        fn visit_bool<E>(self, _: bool) -> Result<bool, E> {
            Ok(false)
        }

        fn visit_i64<E>(self, _: i64) -> Result<bool, E> {
            Ok(false)
        }

        fn visit_u64<E>(self, _: u64) -> Result<bool, E> {
            Ok(false)
        }

        fn visit_f64<E>(self, _: f64) -> Result<bool, E> {
            Ok(false)
        }

        fn visit_unit<E>(self) -> Result<bool, E> {
            Ok(false)
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<bool, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(false)
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(self.0 == Want::Object)
        }
    }

    struct Field(Want);

    impl<'de> serde::de::DeserializeSeed<'de> for Field {
        type Value = bool;

        fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<bool, D::Error> {
            deserializer.deserialize_any(Is(self.0))
        }
    }

    #[derive(Default)]
    struct FirstNode {
        text_type: bool,
        object_parameters: bool,
    }

    impl<'de> Deserialize<'de> for FirstNode {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct NodeVisitor;
            impl<'de> Visitor<'de> for NodeVisitor {
                type Value = FirstNode;

                fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                    formatter.write_str("a node")
                }

                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<FirstNode, A::Error> {
                    let mut node = FirstNode::default();
                    while let Some(key) = map.next_key::<String>()? {
                        match key.as_str() {
                            "type" => node.text_type = map.next_value_seed(Field(Want::Text))?,
                            "parameters" => {
                                node.object_parameters = map.next_value_seed(Field(Want::Object))?
                            }
                            _ => {
                                map.next_value::<IgnoredAny>()?;
                            }
                        }
                    }
                    Ok(node)
                }

                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<FirstNode, A::Error> {
                    while seq.next_element::<IgnoredAny>()?.is_some() {}
                    Ok(FirstNode::default())
                }

                fn visit_bool<E>(self, _: bool) -> Result<FirstNode, E> {
                    Ok(FirstNode::default())
                }

                fn visit_i64<E>(self, _: i64) -> Result<FirstNode, E> {
                    Ok(FirstNode::default())
                }

                fn visit_u64<E>(self, _: u64) -> Result<FirstNode, E> {
                    Ok(FirstNode::default())
                }

                fn visit_f64<E>(self, _: f64) -> Result<FirstNode, E> {
                    Ok(FirstNode::default())
                }

                fn visit_str<E>(self, _: &str) -> Result<FirstNode, E> {
                    Ok(FirstNode::default())
                }

                fn visit_unit<E>(self) -> Result<FirstNode, E> {
                    Ok(FirstNode::default())
                }
            }
            deserializer.deserialize_any(NodeVisitor)
        }
    }

    struct FirstOnly(Option<FirstNode>);

    impl<'de> Deserialize<'de> for FirstOnly {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct ListVisitor;
            impl<'de> Visitor<'de> for ListVisitor {
                type Value = FirstOnly;

                fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                    formatter.write_str("any JSON value")
                }

                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<FirstOnly, A::Error> {
                    let first = seq.next_element::<FirstNode>()?;
                    while seq.next_element::<IgnoredAny>()?.is_some() {}
                    Ok(FirstOnly(first))
                }

                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<FirstOnly, A::Error> {
                    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                    Ok(FirstOnly(None))
                }

                fn visit_bool<E>(self, _: bool) -> Result<FirstOnly, E> {
                    Ok(FirstOnly(None))
                }

                fn visit_i64<E>(self, _: i64) -> Result<FirstOnly, E> {
                    Ok(FirstOnly(None))
                }

                fn visit_u64<E>(self, _: u64) -> Result<FirstOnly, E> {
                    Ok(FirstOnly(None))
                }

                fn visit_f64<E>(self, _: f64) -> Result<FirstOnly, E> {
                    Ok(FirstOnly(None))
                }

                fn visit_str<E>(self, _: &str) -> Result<FirstOnly, E> {
                    Ok(FirstOnly(None))
                }

                fn visit_unit<E>(self) -> Result<FirstOnly, E> {
                    Ok(FirstOnly(None))
                }
            }
            deserializer.deserialize_any(ListVisitor)
        }
    }

    struct Probe {
        first: Option<FirstNode>,
        connections_object: bool,
    }

    impl<'de> Deserialize<'de> for Probe {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct ProbeVisitor;
            impl<'de> Visitor<'de> for ProbeVisitor {
                type Value = Probe;

                fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                    formatter.write_str("a workflow")
                }

                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Probe, A::Error> {
                    let mut probe = Probe {
                        first: None,
                        connections_object: false,
                    };
                    while let Some(key) = map.next_key::<String>()? {
                        match key.as_str() {
                            "nodes" => probe.first = map.next_value::<FirstOnly>()?.0,
                            "connections" => {
                                probe.connections_object =
                                    map.next_value_seed(Field(Want::Object))?
                            }
                            _ => {
                                map.next_value::<IgnoredAny>()?;
                            }
                        }
                    }
                    Ok(probe)
                }
            }
            deserializer.deserialize_map(ProbeVisitor)
        }
    }

    let probe: Probe = serde_json::from_slice(bytes)?;
    Ok(probe.connections_object
        && probe
            .first
            .is_some_and(|node| node.text_type && node.object_parameters))
}

/// Largest workflow file `read` accepts, so a pasted or hostile file cannot exhaust memory.
pub const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;

pub fn read(bytes: &[u8]) -> Result<WorkflowFile> {
    ensure!(
        bytes.len() <= MAX_FILE_BYTES,
        "n8n workflow is {} bytes; the import limit is {MAX_FILE_BYTES} bytes",
        bytes.len()
    );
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
    check_connection_bounds(&file.connections)?;
    let mut names = HashMap::new();
    let mut ids = HashSet::new();
    let mut nodes = Vec::with_capacity(file.nodes.len());
    let mut error_slots: HashMap<String, usize> = HashMap::new();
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
        // signal, except that a known type's error branch is the slot after its
        // regular outputs. An unknown type's error branch cannot be told apart
        // from a regular one, so it stays an ordinary output.
        let wired = main_connections(file, name).len();
        let parameters = object.get("parameters").unwrap_or(&Value::Null);
        let error_slot = known_output_count(&node_type, parameters)
            .filter(|count| on_error == OnError::ErrorOutput && wired <= count + 1);
        let outputs = match error_slot {
            Some(count) => count,
            None => wired.max(1),
        };
        if let Some(slot) = error_slot {
            error_slots.insert(id.to_owned(), slot);
        }
        let mut ports = n8n_ports(&node_type, outputs);
        // An upgraded legacy node keeps its declared schema, which has ports n8n cannot store.
        if crate::Catalog::default().has_schema(&node_type) {
            for port in crate::migrated_ports(&node_type) {
                if !ports.contains(&port) {
                    ports.push(port);
                }
            }
        }
        if on_error == OnError::ErrorOutput {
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
            credential: object
                .get(CREDENTIAL_KEY)
                .and_then(Value::as_str)
                .and_then(|id| Uuid::parse_str(id).ok()),
            configuration: Value::Null,
            x: coordinate(0),
            y: coordinate(1),
            ports,
            bindings: Default::default(),
            worker: None,
            policy: ExecutionPolicy::Automatic,
            source: Some(value.clone()),
        });
    }

    let mut edge_ids = HashSet::new();
    let mut edges = Vec::new();
    let mut inputs: HashMap<String, usize> = HashMap::new();
    let connections = file
        .connections
        .as_object()
        .context("n8n connections must be an object")?;
    for (source_name, entry) in connections {
        let source = names
            .get(source_name)
            .with_context(|| format!("Connection source {source_name} is not a node"))?;
        // Only `main` edges run; other connection types stay in `source`.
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
                let input = target
                    .get("index")
                    .and_then(Value::as_u64)
                    .unwrap_or_default() as usize;
                let target = names.get(target_name).with_context(|| {
                    format!("Connection from {source_name} points at unknown node {target_name}")
                })?;
                let port = match error_slots.get(source) {
                    Some(slot) if *slot == index => "error".to_owned(),
                    _ => output_name(index),
                };
                let id = if input == 0 {
                    format!("{source}-{port}-{target}")
                } else {
                    format!("{source}-{port}-{target}-{}", input_name(input))
                };
                if edge_ids.insert(id.clone()) {
                    edges.push(Edge {
                        id,
                        from: Endpoint {
                            node: source.clone(),
                            port,
                        },
                        to: Endpoint {
                            node: target.clone(),
                            port: input_name(input),
                        },
                        branch: EdgeBranch::Always,
                        kind: EdgeKind::Flow,
                    });
                }
                let slot = inputs.entry(target.clone()).or_insert(0);
                *slot = (*slot).max(input);
            }
        }
    }
    for node in &mut nodes {
        if let Some(inputs) = inputs.get(&node.id).filter(|inputs| **inputs > 0) {
            let extra =
                (1..=*inputs).map(|index| flow_port(&input_name(index), PortDirection::Input));
            node.ports.splice(1..1, extra);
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
        source: Some(file_source(file)),
    })
}

const MAX_CONNECTION_INDEX: u64 = 255;

/// A hostile file must not make `to_graph` allocate a port per claimed index.
fn check_connection_bounds(connections: &Value) -> Result<()> {
    let Some(connections) = connections.as_object() else {
        return Ok(());
    };
    for (source, entry) in connections {
        let Some(main) = entry.get("main").and_then(Value::as_array) else {
            continue;
        };
        ensure!(
            main.len() as u64 <= MAX_CONNECTION_INDEX + 1,
            "{source} has more than {} main outputs",
            MAX_CONNECTION_INDEX + 1
        );
        for target in main.iter().filter_map(Value::as_array).flatten() {
            let index = target.get("index").and_then(Value::as_u64).unwrap_or(0);
            ensure!(
                index <= MAX_CONNECTION_INDEX,
                "A connection from {source} uses input {index}; the limit is {MAX_CONNECTION_INDEX}"
            );
        }
    }
    Ok(())
}

/// The regular `main` outputs of a node type whose output count is known; the
/// error branch of such a node is the slot at this index.
fn known_output_count(node_type: &str, parameters: &Value) -> Option<usize> {
    match node_type.strip_prefix("n8n-nodes-base.")? {
        "if" | "filter" | "splitInBatches" => Some(2),
        "switch" => Some(crate::nodes::switch_output_count(parameters)),
        "manualTrigger" | "scheduleTrigger" | "webhook" | "noOp" | "stickyNote" | "set"
        | "merge" | "httpRequest" | "code" => Some(1),
        _ => None,
    }
}

/// Everything in the file that survives an export, so `from_graph` can put
/// back the keys Wu does not model.
fn file_source(file: &WorkflowFile) -> Value {
    let mut source = file.extra.clone();
    if !file.settings.is_null() {
        source.insert("settings".into(), file.settings.clone());
    }
    source.insert("connections".into(), file.connections.clone());
    Value::Object(source)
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
    let mut error_slots: HashMap<String, usize> = HashMap::new();
    for node in &graph.nodes {
        ensure!(
            is_n8n_type(&node.node_type),
            "{}: {} is not an n8n node type",
            node.id,
            node.node_type
        );
        let name = names
            .get(&node.id)
            .with_context(|| format!("{}: name the node", node.id))?;
        let mut object = match node.source.as_ref().and_then(Value::as_object) {
            Some(source) => source.clone(),
            None => Map::new(),
        };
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
        object.insert("parameters".into(), export_parameters(node)?);
        object.insert(
            "position".into(),
            Value::Array(vec![coordinate_value(node.x), coordinate_value(node.y)]),
        );
        object.remove("continueOnFail");
        match node.credential {
            Some(credential) => {
                object.insert(CREDENTIAL_KEY.into(), json!(credential));
            }
            None => {
                object.remove(CREDENTIAL_KEY);
            }
        }
        match node.on_error {
            OnError::Stop => {
                object.remove("onError");
            }
            OnError::Continue => {
                object.insert("onError".into(), json!("continueRegularOutput"));
            }
            OnError::ErrorOutput => {
                object.insert("onError".into(), json!("continueErrorOutput"));
            }
        }
        set_flag(&mut object, "retryOnFail", node.retry_on_fail);
        set_flag(&mut object, "alwaysOutputData", node.always_output_data);
        if error_port(node).is_some() {
            ensure!(
                node.on_error == OnError::ErrorOutput,
                "{}.error: set onError to continueErrorOutput before exporting",
                node.id
            );
            let regular = node
                .ports
                .iter()
                .filter(|port| port.direction == PortDirection::Output && port.name != "error")
                .count();
            error_slots.insert(node.id.clone(), regular);
        }
        nodes.push(Value::Object(object));
    }

    let mut connections = match graph
        .source
        .as_ref()
        .and_then(|source| source.get("connections"))
        .and_then(Value::as_object)
    {
        Some(connections) => connections.clone(),
        None => Map::new(),
    };
    // `main` is rebuilt from the graph; other connection types re-emit verbatim.
    connections.retain(|_, entry| match entry.as_object_mut() {
        Some(entry) => {
            entry.remove("main");
            !entry.is_empty()
        }
        None => true,
    });

    let mut built: BTreeMap<String, Vec<Vec<Value>>> = BTreeMap::new();
    let mut seen = HashSet::new();
    for edge in &graph.edges {
        ensure!(
            edge.kind == EdgeKind::Flow,
            "{}: only flow edges export to n8n",
            edge.id
        );
        ensure!(
            edge.branch == EdgeBranch::Always,
            "{}: only always branches export to n8n",
            edge.id
        );
        let source = names
            .get(&edge.from.node)
            .with_context(|| format!("{}: add the source node", edge.id))?;
        let target = names
            .get(&edge.to.node)
            .with_context(|| format!("{}: add the target node", edge.id))?;
        let index = match edge.from.port.as_str() {
            "error" => *error_slots.get(&edge.from.node).with_context(|| {
                format!(
                    "{}.error: add an error output before exporting",
                    edge.from.node
                )
            })?,
            port => output_index(port).with_context(|| {
                format!(
                    "{}.{port}: rename the output to out, outN or error",
                    edge.from.node
                )
            })?,
        };
        let input = input_index(&edge.to.port).with_context(|| {
            format!(
                "{}.{}: rename the input to in or inN",
                edge.to.node, edge.to.port
            )
        })?;
        ensure!(
            seen.insert((source.clone(), index, target.clone(), input)),
            "{}: remove the duplicate connection",
            edge.id
        );
        let slots = built.entry(source.clone()).or_default();
        if slots.len() <= index {
            slots.resize(index + 1, Vec::new());
        }
        slots[index].push(json!({"node": target, "type": "main", "index": input}));
    }
    for (source, main) in built {
        let main = Value::Array(main.into_iter().map(Value::Array).collect());
        match connections.entry(source) {
            serde_json::map::Entry::Occupied(mut entry) => {
                let entry = entry
                    .get_mut()
                    .as_object_mut()
                    .context("n8n connections must be objects")?;
                entry.insert("main".into(), main);
            }
            serde_json::map::Entry::Vacant(entry) => {
                entry.insert(json!({"main": main}));
            }
        }
    }

    let mut file = match graph.source.as_ref().and_then(Value::as_object) {
        Some(source) => source.clone(),
        None => Map::new(),
    };
    file.remove("wu");
    file.insert("name".into(), json!(graph.name));
    file.insert("nodes".into(), Value::Array(nodes));
    file.insert("connections".into(), Value::Object(connections));
    file.entry("settings").or_insert_with(|| json!({}));
    file.insert(
        WU_KEY.into(),
        serde_json::to_value(WuMeta {
            id: graph.id,
            profile: graph.profile,
            workspace: graph.workspace,
            coordinator: graph.coordinator.clone(),
            revision: graph.revision,
            cwd: graph.cwd.clone(),
            description: graph.description.clone(),
        })?,
    );
    Ok(serde_json::from_value(Value::Object(file))?)
}

/// Wu's own node types, which export their `configuration` as n8n parameters.
const WU_NODES: [&str; 5] = [
    "context_file",
    "skill",
    "harness_step",
    "db_query",
    "condition_loop",
];

/// Core n8n nodes, community packages (`package.Node`) and Wu's own types can
/// export; anything else would produce a node n8n cannot read.
fn is_n8n_type(node_type: &str) -> bool {
    node_type.starts_with("n8n-nodes-base.")
        || node_type.contains('.')
        || WU_NODES.contains(&node_type)
}

fn export_parameters(node: &Node) -> Result<Value> {
    let parameters = match &node.parameters {
        Value::Null => node.configuration.clone(),
        Value::Object(object) if object.is_empty() && node.configuration.is_object() => {
            node.configuration.clone()
        }
        parameters => parameters.clone(),
    };
    let parameters = if parameters.is_null() {
        json!({})
    } else {
        parameters
    };
    ensure!(
        parameters.is_object(),
        "{}: n8n parameters must be an object",
        node.id
    );
    Ok(parameters)
}

fn set_flag(object: &mut Map<String, Value>, key: &str, set: bool) {
    if set {
        object.insert(key.into(), json!(true));
    } else {
        object.remove(key);
    }
}

/// `out` is 0, `outN` is N; anything else is not a regular output.
fn output_index(port: &str) -> Option<usize> {
    match port.strip_prefix("out")? {
        "" => Some(0),
        digits => {
            let index = digits.parse::<usize>().ok()?;
            (index > 0).then_some(index)
        }
    }
}

fn input_index(port: &str) -> Option<usize> {
    match port.strip_prefix("in")? {
        "" => Some(0),
        digits => {
            let index = digits.parse::<usize>().ok()?;
            (index > 0).then_some(index)
        }
    }
}

/// Same predicate as `ExecutionPlan::blocked`, so the badge and the run agree.
pub fn unresolved(graph: &GraphV2, catalog: &Catalog) -> Vec<String> {
    graph
        .nodes
        .iter()
        .filter(|node| !catalog.resolves(node))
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

fn input_name(index: usize) -> String {
    if index == 0 {
        "in".to_owned()
    } else {
        format!("in{index}")
    }
}

/// The error port is declared, never inferred from wired slots.
fn error_port(node: &Node) -> Option<()> {
    node.ports
        .iter()
        .any(|port| port.direction == PortDirection::Output && port.name == "error")
        .then_some(())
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
        let mut graph = to_graph(&file, Uuid::new_v4())?;
        assert_eq!(graph.nodes.len(), 3);
        let unknown = graph.nodes.iter().find(|n| n.id == "u").expect("node");
        assert_eq!(unknown.type_version, 3.0);
        assert_eq!(unknown.parameters["weird"]["x"], serde_json::json!(1));
        assert_eq!(graph.edges.len(), 2);
        assert!(graph.edges.iter().all(|e| e.kind == EdgeKind::Flow));
        let mut catalog = Catalog::default();
        for node_type in ["n8n-nodes-base.manualTrigger", "n8n-nodes-base.noOp"] {
            catalog.register_node(crate::validation::NodeSchema {
                node_type: node_type.into(),
                versions: 1..=1,
                ports: n8n_ports(node_type, 1),
                credentials: Vec::new(),
                error_output: false,
                variable_ports: true,
            })?;
        }
        assert_eq!(unresolved(&graph, &catalog), vec!["u".to_string()]);
        assert_eq!(
            crate::validate(&graph, &catalog)?.blocked,
            HashSet::from(["u".to_string()])
        );
        graph.nodes[0].type_version = 2.0;
        assert_eq!(
            unresolved(&graph, &catalog),
            vec!["t".to_string(), "u".to_string()]
        );
        assert_eq!(
            crate::validate(&graph, &catalog)?.blocked,
            HashSet::from(["t".to_string(), "u".to_string()])
        );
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
    fn hostile_imports_are_rejected_before_allocating() -> Result<()> {
        let hostile = br#"{"name":"W","nodes":[
        {"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[0,0],"id":"a","name":"A"},
        {"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[0,0],"id":"b","name":"B"}],
        "connections":{"A":{"main":[[{"node":"B","type":"main","index":4000000000}]]}}}"#;
        let started = std::time::Instant::now();
        let error = to_graph(&read(hostile)?, Uuid::new_v4()).expect_err("huge input index");
        assert!(error.to_string().contains("4000000000"));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));

        let mut slots = String::from(r#"{"A":{"main":["#);
        slots.push_str(&"[],".repeat(300));
        slots.push_str(r#"[]]}}"#);
        let wide = format!(
            r#"{{"name":"W","nodes":[{{"parameters":{{}},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[0,0],"id":"a","name":"A"}}],"connections":{slots}}}"#
        );
        assert!(to_graph(&read(wide.as_bytes())?, Uuid::new_v4()).is_err());

        let oversized = vec![b' '; MAX_FILE_BYTES + 1];
        let error = read(&oversized).expect_err("oversized file");
        assert!(error.to_string().contains("import limit"));
        Ok(())
    }

    #[test]
    fn imported_error_branch_maps_to_the_error_port_and_exports_to_the_same_slot() -> Result<()> {
        for (node, regular, error_slot) in [
            (
                r#"{"parameters":{"url":"u"},"type":"n8n-nodes-base.httpRequest","typeVersion":4.2,"position":[0,0],"id":"h","name":"H","onError":"continueErrorOutput"}"#,
                1,
                1,
            ),
            (
                r#"{"parameters":{},"type":"n8n-nodes-base.if","typeVersion":2,"position":[0,0],"id":"h","name":"H","onError":"continueErrorOutput"}"#,
                2,
                2,
            ),
        ] {
            let mut main = vec!["[]".to_owned(); error_slot + 1];
            main[0] = r#"[{"node":"N","type":"main","index":0}]"#.into();
            main[error_slot] = r#"[{"node":"R","type":"main","index":0}]"#.into();
            let source = format!(
                r#"{{"name":"W","nodes":[{node},
                {{"parameters":{{}},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[1,0],"id":"N","name":"N"}},
                {{"parameters":{{}},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[2,0],"id":"R","name":"R"}}],
                "connections":{{"H":{{"main":[{}]}}}}}}"#,
                main.join(",")
            );
            let graph = to_graph(&read(source.as_bytes())?, Uuid::new_v4())?;
            let ports: Vec<&str> = graph.nodes[0]
                .ports
                .iter()
                .map(|port| port.name.as_str())
                .collect();
            assert_eq!(ports.len(), regular + 2, "{ports:?}");
            assert!(
                graph
                    .edges
                    .iter()
                    .any(|edge| edge.from.port == "error" && edge.to.node == "R")
            );
            assert_eq!(graph.edges.len(), 2);
            let exported = serde_json::to_value(from_graph(&graph)?)?;
            let original: Value = serde_json::from_str(&source)?;
            assert_eq!(exported["connections"]["H"], original["connections"]["H"]);
        }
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
        let second = graph
            .edges
            .iter()
            .find(|edge| edge.from.port == "error")
            .expect("error branch");
        assert_eq!(
            (second.from.node.as_str(), second.to.node.as_str()),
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
    fn n8n_round_trip_keeps_unmodelled_keys() -> Result<()> {
        let source = br##"{"name":"W","nodes":[
        {"parameters":{"a":1},"type":"n8n-nodes-base.noOp","typeVersion":2,"position":[0,0],"id":"a","name":"A","disabled":true,"credentials":{"http":{"id":"c1","name":"creds"}},"notes":"keep me","webhookId":"wh","color":"#ff0000"},
        {"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[100,0],"id":"b","name":"B"}],
      "connections":{"A":{"main":[[{"node":"B","type":"main","index":0}]]}},
      "settings":{"executionOrder":"v1"},"pinData":{"A":[{"json":{}}]},"versionId":"v1","meta":{"x":1}}"##;
        let graph = to_graph(&read(source)?, Uuid::new_v4())?;
        let exported = serde_json::to_value(from_graph(&graph)?)?;
        let original: Value = serde_json::from_slice(source)?;
        for key in [
            "disabled",
            "credentials",
            "notes",
            "webhookId",
            "color",
            "parameters",
        ] {
            assert_eq!(
                exported["nodes"][0][key], original["nodes"][0][key],
                "{key}"
            );
        }
        for key in ["settings", "pinData", "versionId", "meta"] {
            assert_eq!(exported[key], original[key], "{key}");
        }
        Ok(())
    }

    #[test]
    fn credential_choice_survives_a_write_and_read() -> Result<()> {
        let source = br#"{"name":"W","nodes":[{"parameters":{},"type":"n8n-nodes-base.httpRequest","typeVersion":4,"position":[0,0],"id":"a","name":"A"}],"connections":{}}"#;
        let mut graph = to_graph(&read(source)?, Uuid::new_v4())?;
        let chosen = Uuid::new_v4();
        graph.nodes[0].credential = Some(chosen);
        let stored = write(&from_graph(&graph)?)?;
        let reread = to_graph(&read(&stored)?, graph.profile)?;
        assert_eq!(reread.nodes[0].credential, Some(chosen));
        reread_clears(&reread)?;
        Ok(())
    }

    fn reread_clears(graph: &GraphV2) -> Result<()> {
        let mut cleared = graph.clone();
        cleared.nodes[0].credential = None;
        let object = serde_json::to_value(from_graph(&cleared)?)?;
        assert!(object["nodes"][0].get(CREDENTIAL_KEY).is_none());
        Ok(())
    }

    #[test]
    fn n8n_round_trip_keeps_non_main_connections() -> Result<()> {
        let source = br#"{"name":"AI","nodes":[
        {"parameters":{},"type":"n8n-nodes-base.manualTrigger","typeVersion":1,"position":[0,0],"id":"t","name":"T"},
        {"parameters":{"model":"m"},"type":"@n8n/n8n-nodes-langchain.lmChatOpenAi","typeVersion":1,"position":[0,200],"id":"m","name":"Model"}],
      "connections":{"Model":{"ai_languageModel":[[{"node":"t","type":"ai_languageModel","index":0}]]}}}"#;
        let graph = to_graph(&read(source)?, Uuid::new_v4())?;
        assert!(graph.edges.is_empty());
        let exported = serde_json::to_value(from_graph(&graph)?)?;
        let original: Value = serde_json::from_slice(source)?;
        assert_eq!(
            exported["connections"]["Model"],
            original["connections"]["Model"]
        );
        Ok(())
    }

    #[test]
    fn n8n_import_keeps_both_branches_of_an_if_node() -> Result<()> {
        let source = br#"{"name":"W","nodes":[
        {"parameters":{},"type":"n8n-nodes-base.if","typeVersion":1,"position":[0,0],"id":"i","name":"If","onError":"continueErrorOutput"},
        {"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[100,0],"id":"a","name":"A"},
        {"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[100,100],"id":"b","name":"B"}],
      "connections":{"If":{"main":[[{"node":"A","type":"main","index":0}],[{"node":"B","type":"main","index":0}]]}}}"#;
        let graph = to_graph(&read(source)?, Uuid::new_v4())?;
        let node = graph.nodes.iter().find(|node| node.id == "i").expect("if");
        assert_eq!(
            node.ports
                .iter()
                .map(|port| port.name.as_str())
                .collect::<Vec<_>>(),
            ["in", "out", "out1", "error"]
        );
        let mut ports = graph
            .edges
            .iter()
            .map(|edge| edge.from.port.as_str())
            .collect::<Vec<_>>();
        ports.sort_unstable();
        assert_eq!(ports, ["out", "out1"]);
        let exported = serde_json::to_value(from_graph(&graph)?)?;
        let original: Value = serde_json::from_slice(source)?;
        assert_eq!(exported["connections"]["If"], original["connections"]["If"]);
        Ok(())
    }

    #[test]
    fn n8n_round_trip_keeps_target_input_index() -> Result<()> {
        let source = br#"{"name":"W","nodes":[
        {"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[0,0],"id":"a","name":"A"},
        {"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[0,100],"id":"b","name":"B"},
        {"parameters":{},"type":"n8n-nodes-base.merge","typeVersion":3,"position":[200,0],"id":"m","name":"M"}],
      "connections":{"A":{"main":[[{"node":"M","type":"main","index":0}]]},"B":{"main":[[{"node":"M","type":"main","index":1}]]}}}"#;
        let graph = to_graph(&read(source)?, Uuid::new_v4())?;
        let merge = graph
            .nodes
            .iter()
            .find(|node| node.id == "m")
            .expect("merge");
        assert_eq!(
            merge
                .ports
                .iter()
                .map(|port| port.name.as_str())
                .collect::<Vec<_>>(),
            ["in", "in1", "out"]
        );
        let exported = serde_json::to_value(from_graph(&graph)?)?;
        let original: Value = serde_json::from_slice(source)?;
        for source in ["A", "B"] {
            assert_eq!(
                exported["connections"][source],
                original["connections"][source]
            );
        }
        Ok(())
    }

    #[test]
    fn n8n_export_refuses_nodes_it_cannot_express() -> Result<()> {
        let file = read(br#"{"name":"W","nodes":[
        {"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[0,0],"id":"a","name":"A"},
        {"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[100,0],"id":"b","name":"B"}],
      "connections":{"A":{"main":[[{"node":"B","type":"main","index":0}]]}}}"#)?;
        let graph = to_graph(&file, Uuid::new_v4())?;
        let mut unknown = graph.clone();
        unknown.nodes[0].node_type = "absent-plugin".into();
        let error = from_graph(&unknown).expect_err("unknown type");
        assert!(error.to_string().contains("absent-plugin"));
        assert!(error.to_string().contains("a:"));
        let mut branched = graph;
        branched.edges[0].branch = EdgeBranch::OnTrue;
        let error = from_graph(&branched).expect_err("branch");
        assert!(error.to_string().contains(&branched.edges[0].id));
        Ok(())
    }

    #[test]
    fn n8n_export_maps_wu_configuration_to_parameters() -> Result<()> {
        let graph = WorkflowGraph::template_agents_skill_loop().to_v2(Uuid::new_v4())?;
        let mut graph = graph;
        graph.edges.retain(|edge| edge.branch == EdgeBranch::Always);
        let exported = serde_json::to_value(from_graph(&graph)?)?;
        assert_eq!(
            exported["nodes"][0]["parameters"]["path"],
            serde_json::json!("AGENTS.md")
        );
        Ok(())
    }

    #[test]
    fn n8n_v2_json_without_type_version_defaults_to_one() -> Result<()> {
        let bytes = br#"{"version":2,"id":"00000000-0000-0000-0000-000000000000","name":"W","cwd":null,"profile":"11111111-1111-1111-1111-111111111111","workspace":null,"coordinator":"local","revision":1,"nodes":[{"id":"a","label":"A","node_type":"n8n-nodes-base.noOp","version":1,"configuration":null,"x":0.0,"y":0.0,"ports":[],"bindings":{},"worker":null,"policy":"automatic"}],"edges":[]}"#;
        let graph: GraphV2 = serde_json::from_slice(bytes)?;
        assert_eq!(graph.nodes[0].type_version, 1.0);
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
