use crate::{
    Binding, Edge, EdgeBranch, EdgeKind, Endpoint, GraphV2, Node, OnError, Port, PortDirection,
    PortType,
};
use anyhow::{Context, Result, ensure};
use std::collections::{HashMap, HashSet};
use std::ops::RangeInclusive;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialFieldKind {
    Text,
    Secret,
    Url,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialField {
    pub name: String,
    pub kind: CredentialFieldKind,
    pub required: bool,
}

/// How a broker injects a credential into an outbound request. Lives here so
/// `workflow_core` never depends on runtime transport types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Injection {
    Header(String),
    Bearer,
    Basic,
    Query(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialType {
    pub name: String,
    pub fields: Vec<CredentialField>,
    pub inject: Injection,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NodeSchema {
    pub node_type: String,
    pub versions: RangeInclusive<u32>,
    pub ports: Vec<Port>,
    pub credentials: Vec<String>,
    pub error_output: bool,
    /// Accepts any extra `outN`/`inN` ports beside the declared minimum.
    pub variable_ports: bool,
}

#[derive(Debug, Clone)]
pub struct Catalog {
    schemas: HashMap<String, HashMap<u32, Vec<Port>>>,
    nodes: HashMap<String, NodeSchema>,
}

impl Default for Catalog {
    fn default() -> Self {
        let schemas = [
            "context_file",
            "skill",
            "harness_step",
            "db_query",
            "condition_loop",
        ]
        .into_iter()
        .map(|name| {
            (
                name.into(),
                HashMap::from([(1, crate::migrated_ports(name))]),
            )
        })
        .collect();
        Self {
            schemas,
            nodes: HashMap::new(),
        }
    }
}

fn unique_ports(node_type: &str, ports: &[Port]) -> Result<()> {
    let mut names = HashSet::new();
    for port in ports {
        ensure!(
            !port.name.trim().is_empty() && names.insert(&port.name),
            "Give {node_type}.{} a unique port name",
            port.name
        );
    }
    Ok(())
}

impl Catalog {
    pub fn has_schema(&self, node_type: &str) -> bool {
        self.schemas.contains_key(node_type)
    }

    pub fn register(&mut self, node_type: &str, version: u32, ports: Vec<Port>) -> Result<()> {
        ensure!(
            !node_type.trim().is_empty() && version > 0,
            "Specify a node type and positive version"
        );
        unique_ports(node_type, &ports)?;
        let versions = self.schemas.entry(node_type.into()).or_default();
        ensure!(
            !versions.contains_key(&version),
            "Choose a new version for {node_type} v{version}"
        );
        versions.insert(version, ports);
        Ok(())
    }

    pub fn register_node(&mut self, schema: NodeSchema) -> Result<()> {
        ensure!(
            !schema.node_type.trim().is_empty()
                && *schema.versions.start() > 0
                && schema.versions.start() <= schema.versions.end(),
            "Specify a node type and a positive version range"
        );
        unique_ports(&schema.node_type, &schema.ports)?;
        ensure!(
            !self.nodes.contains_key(&schema.node_type),
            "Choose a new version range for {}",
            schema.node_type
        );
        self.nodes.insert(schema.node_type.clone(), schema);
        Ok(())
    }

    fn in_range(versions: &RangeInclusive<u32>, version: f64) -> bool {
        // n8n stores fractional typeVersions (4.2); a range of majors accepts
        // every minor of its last major.
        *versions.start() as f64 <= version && version < *versions.end() as f64 + 1.0
    }

    pub fn node_schemas(&self) -> impl Iterator<Item = &NodeSchema> {
        self.nodes.values()
    }

    pub fn resolve_version(&self, node_type: &str, version: f64) -> Option<&NodeSchema> {
        self.nodes
            .get(node_type)
            .filter(|schema| Self::in_range(&schema.versions, version))
    }

    pub fn schema(&self, node: &Node) -> Option<&NodeSchema> {
        self.resolve_version(&node.node_type, node.type_version)
    }

    /// Whether the catalog can run this node. An unknown type or an
    /// out-of-range `typeVersion` is unresolved, not invalid: the node is
    /// blocked instead of failing the workflow.
    pub fn resolves(&self, node: &Node) -> bool {
        match self.nodes.get(&node.node_type) {
            Some(schema) => Self::in_range(&schema.versions, node.type_version),
            None => self.schemas.contains_key(&node.node_type),
        }
    }

    fn check(&self, node: &Node) -> Result<()> {
        let (schema, error_output, variable): (&[Port], bool, bool) =
            match self.nodes.get(&node.node_type) {
                Some(schema) => {
                    let (start, end) = (*schema.versions.start(), *schema.versions.end());
                    ensure!(
                        Self::in_range(&schema.versions, node.type_version),
                        "{}.{}: set typeVersion to {start}..={end}",
                        node.id,
                        node.node_type
                    );
                    (&schema.ports, schema.error_output, schema.variable_ports)
                }
                None => (
                    self.schemas
                        .get(&node.node_type)
                        .and_then(|versions| versions.get(&node.version))
                        .with_context(|| {
                            format!("{}: install {} v{}", node.id, node.node_type, node.version)
                        })?,
                    false,
                    false,
                ),
            };
        for port in schema {
            ensure!(
                node.ports.contains(port),
                "{}.{}: restore the declared port type, direction and requirement",
                node.id,
                port.name
            );
        }
        let has_error = node
            .ports
            .iter()
            .any(|port| port.name == "error" && port.direction == PortDirection::Output);
        if error_output && node.on_error == OnError::ErrorOutput {
            ensure!(
                has_error,
                "{}.error: keep the declared error output",
                node.id
            );
        }
        // An imported error port on a schema without error support stays as
        // user data instead of failing validation.
        let extra = has_error && !schema.iter().any(|port| port.name == "error");
        if variable {
            let family = |port: &Port| {
                let digits = port
                    .name
                    .strip_prefix(match port.direction {
                        PortDirection::Output => "out",
                        PortDirection::Input => "in",
                    })
                    .unwrap_or_default();
                port.kind == PortType::Flow
                    && !digits.is_empty()
                    && digits.bytes().all(|byte| byte.is_ascii_digit())
            };
            ensure!(
                node.ports.iter().all(|port| schema.contains(port)
                    || family(port)
                    || (extra && port.name == "error")),
                "{}: remove undeclared ports",
                node.id
            );
        } else {
            ensure!(
                node.ports.len() == schema.len() + usize::from(extra),
                "{}: remove undeclared ports",
                node.id
            );
        }
        if node.node_type == "condition_loop" {
            ensure!(
                node.configuration
                    .get("max_iterations")
                    .and_then(|limit| limit.as_u64())
                    .is_some_and(|value| u32::try_from(value).is_ok()),
                "{}.true: set max_iterations to a nonnegative 32-bit integer",
                node.id
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct ExecutionPlan {
    pub graph: GraphV2,
    pub producers: Vec<(Endpoint, Endpoint)>,
    pub loop_edges: HashSet<String>,
    /// Node ids whose type and version the catalog cannot resolve.
    pub blocked: HashSet<String>,
    /// The subset of `blocked` that is a `splitInBatches` node on a cycle.
    pub loop_blocked: HashSet<String>,
}

pub fn validate(graph: &GraphV2, catalog: &Catalog) -> Result<ExecutionPlan> {
    compile(graph.clone(), catalog, true)
}

pub fn try_connect(graph: &mut GraphV2, edge: Edge, catalog: &Catalog) -> Result<()> {
    let mut candidate = graph.clone();
    if let Some(original) = candidate
        .edges
        .iter_mut()
        .find(|original| original.id == edge.id)
    {
        *original = edge;
    } else {
        candidate.edges.push(edge);
    }
    *graph = compile(candidate, catalog, false)?.graph;
    Ok(())
}

type Nodes<'a> = HashMap<&'a str, &'a Node>;

fn port<'a>(
    nodes: &Nodes<'a>,
    endpoint: &Endpoint,
    direction: PortDirection,
) -> Result<&'a PortType> {
    nodes
        .get(endpoint.node.as_str())
        .and_then(|node| {
            node.ports
                .iter()
                .find(|port| port.name == endpoint.port && port.direction == direction)
        })
        .map(|port| &port.kind)
        .with_context(|| {
            format!(
                "{}.{}: choose an existing {direction:?} port",
                endpoint.node, endpoint.port
            )
        })
}

fn compile(graph: GraphV2, catalog: &Catalog, require_inputs: bool) -> Result<ExecutionPlan> {
    ensure!(graph.version == 2, "Open a version 2 workflow");
    let mut graph = graph;
    let mut blocked = HashSet::new();
    // The error output belongs to the declared schema; materialize or drop it
    // here so the plan — and what try_connect persists — matches on_error. A
    // port the schema itself declares is never dropped.
    for node in &mut graph.nodes {
        let schema = catalog.schema(node);
        let declares_error = schema.is_some_and(|schema| schema.error_output);
        let in_schema =
            schema.is_some_and(|schema| schema.ports.iter().any(|port| port.name == "error"));
        let has_error = node
            .ports
            .iter()
            .any(|port| port.name == "error" && port.direction == PortDirection::Output);
        if node.on_error == OnError::ErrorOutput {
            if declares_error && !in_schema && !has_error {
                node.ports.push(Port {
                    name: "error".into(),
                    direction: PortDirection::Output,
                    kind: PortType::Flow,
                    required: false,
                });
            }
        } else if declares_error && !in_schema {
            node.ports
                .retain(|port| !(port.name == "error" && port.direction == PortDirection::Output));
        }
    }
    // No loop state exists yet, so a batch loop can only be blocked, not run once.
    let loop_blocked = batch_loops(&graph);
    blocked.extend(loop_blocked.iter().cloned());
    let mut ids = HashSet::new();
    for node in &graph.nodes {
        ensure!(
            !node.id.trim().is_empty() && ids.insert(node.id.clone()),
            "Give node '{}' a unique ID",
            node.id
        );
        if blocked.contains(&node.id) {
            continue;
        }
        if catalog.resolves(node) {
            catalog.check(node)?;
        } else {
            blocked.insert(node.id.clone());
        }
    }
    let nodes: Nodes = graph
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node))
        .collect();
    let mut producers = Vec::new();
    let mut supplied = HashSet::new();
    for node in &graph.nodes {
        if blocked.contains(&node.id) {
            continue;
        }
        for (name, binding) in &node.bindings {
            let target = Endpoint {
                node: node.id.clone(),
                port: name.clone(),
            };
            let kind = port(&nodes, &target, PortDirection::Input)?;
            let compatible = match binding {
                Binding::Output { source, .. } => {
                    if blocked.contains(&source.node) {
                        true
                    } else {
                        producers.push((source.clone(), target.clone()));
                        *kind != PortType::Flow
                            && port(&nodes, source, PortDirection::Output)? == kind
                    }
                }
                Binding::Static(value) => {
                    *kind == PortType::Json || (*kind == PortType::Text && value.is_string())
                }
                Binding::Task | Binding::ThreadSummary => *kind == PortType::Text,
                Binding::Iteration => matches!(kind, PortType::Json | PortType::Text),
            };
            ensure!(
                compatible,
                "{}.{name}: bind a compatible {kind:?} value",
                node.id
            );
            supplied.insert(target);
        }
    }
    let mut ids = HashSet::new();
    let mut connections = HashSet::new();
    for edge in &graph.edges {
        let from = &edge.from;
        let to = &edge.to;
        ensure!(
            !edge.id.trim().is_empty() && ids.insert(&edge.id),
            "{}.{}: assign a unique edge ID",
            from.node,
            from.port
        );
        ensure!(
            connections.insert((from, to)),
            "{}.{}: remove duplicate connection to {}.{}",
            from.node,
            from.port,
            to.node,
            to.port
        );
        // Edges touching an unresolved node are kept in the graph but left
        // out of the plan: nothing can verify their ports or drive them.
        if blocked.contains(&from.node) || blocked.contains(&to.node) {
            if blocked.contains(&from.node) {
                // An input fed only by a blocked producer is not a missing
                // connection; it is blocked downstream.
                supplied.insert(to.clone());
            }
            continue;
        }
        let output = port(&nodes, from, PortDirection::Output)?;
        let input = port(&nodes, to, PortDirection::Input)?;
        ensure!(
            output == input && (matches!(edge.kind, EdgeKind::Data) == (*output != PortType::Flow)),
            "{}.{}: choose a compatible output for {}.{} ({input:?})",
            from.node,
            from.port,
            to.node,
            to.port
        );
        let branch = match from.port.as_str() {
            "true" if *output == PortType::Flow => EdgeBranch::OnTrue,
            "false" if *output == PortType::Flow => EdgeBranch::OnFalse,
            _ => EdgeBranch::Always,
        };
        ensure!(
            edge.branch == branch
                && (edge.branch == EdgeBranch::Always || edge.kind == EdgeKind::Flow),
            "{}.{}: use the matching flow branch",
            from.node,
            from.port
        );
        match &edge.kind {
            EdgeKind::Data => {
                ensure!(
                    !supplied.contains(to),
                    "{}.{}: keep only one input source",
                    to.node,
                    to.port
                );
                producers.push((from.clone(), to.clone()));
            }
            EdgeKind::Bidi {
                initiator,
                max_turns,
                timeout_ms,
            } => {
                ensure!(
                    from.node != to.node
                        && (initiator == &from.node || initiator == &to.node)
                        && *max_turns > 0
                        && *timeout_ms > 0,
                    "{}.{}: choose one of two distinct endpoints as initiator and set positive turn and timeout limits",
                    from.node,
                    from.port
                );
            }
            EdgeKind::Flow | EdgeKind::Async => {}
        }
        supplied.insert(to.clone());
    }
    if require_inputs {
        for node in &graph.nodes {
            if blocked.contains(&node.id) {
                continue;
            }
            for input in node
                .ports
                .iter()
                .filter(|port| port.required && port.direction == PortDirection::Input)
            {
                ensure!(
                    supplied.contains(&Endpoint {
                        node: node.id.clone(),
                        port: input.name.clone()
                    }),
                    "{}.{}: connect or bind this required input",
                    node.id,
                    input.name
                );
            }
        }
    }
    // Cycle detection runs over the full edge set so loop_edges always agrees
    // with plan.graph.edges, including back-edges behind a blocked node.
    let loop_edges = check_cycles(&nodes, &graph.edges, &producers, &blocked)?;
    Ok(ExecutionPlan {
        graph,
        producers,
        loop_edges,
        blocked,
        loop_blocked,
    })
}

pub const LOOP_BLOCKED_REASON: &str = "loops over batches are not supported yet";

fn batch_loops(graph: &GraphV2) -> HashSet<String> {
    let mut links = Links::new();
    for edge in graph
        .edges
        .iter()
        .filter(|edge| edge.kind != EdgeKind::Data)
    {
        links
            .entry(&edge.from.node)
            .or_default()
            .push(&edge.to.node);
    }
    graph
        .nodes
        .iter()
        .filter(|node| node.node_type == "n8n-nodes-base.splitInBatches")
        .filter(|node| {
            links
                .get(node.id.as_str())
                .into_iter()
                .flatten()
                .any(|child| reachable(&links, child, &node.id))
        })
        .map(|node| node.id.clone())
        .collect()
}

type Links<'a> = HashMap<&'a str, Vec<&'a str>>;

fn reachable(links: &Links<'_>, start: &str, end: &str) -> bool {
    let mut stack = vec![start];
    let mut seen = HashSet::new();
    while let Some(current) = stack.pop() {
        if current == end {
            return true;
        }
        if seen.insert(current)
            && let Some(children) = links.get(current)
        {
            stack.extend(children);
        }
    }
    false
}

fn check_cycles(
    nodes: &Nodes<'_>,
    edges: &[Edge],
    producers: &[(Endpoint, Endpoint)],
    blocked: &HashSet<String>,
) -> Result<HashSet<String>> {
    let mut flow = Links::new();
    for edge in edges.iter().filter(|edge| edge.kind == EdgeKind::Flow) {
        flow.entry(&edge.from.node).or_default().push(&edge.to.node);
    }
    // Only remove gate branches that actually return via flow. A data or async
    // dependency cannot turn an ordinary forward branch into legal feedback.
    let mut loop_edges = HashSet::new();
    let mut links = Links::new();
    let mut dependencies = Vec::new();
    for edge in edges {
        if edge.kind == EdgeKind::Flow
            && edge.branch == EdgeBranch::OnTrue
            && nodes
                .get(edge.from.node.as_str())
                .is_some_and(|node| node.node_type == "condition_loop")
            && reachable(&flow, &edge.to.node, &edge.from.node)
        {
            loop_edges.insert(edge.id.clone());
        } else if let EdgeKind::Bidi { initiator, .. } = &edge.kind
            && initiator == &edge.to.node
        {
            dependencies.push((&edge.to, &edge.from));
        } else if edge.kind != EdgeKind::Data {
            dependencies.push((&edge.from, &edge.to));
        }
    }
    dependencies.extend(producers.iter().map(|(source, target)| (source, target)));
    let mut incoming = HashMap::<&str, usize>::new();
    for (source, target) in &dependencies {
        links.entry(&source.node).or_default().push(&target.node);
        *incoming.entry(&target.node).or_default() += 1;
    }
    let mut ready: Vec<_> = nodes
        .keys()
        .copied()
        .filter(|id| !incoming.contains_key(id))
        .collect();
    while let Some(id) = ready.pop() {
        for child in links.get(id).into_iter().flatten() {
            if let Some(count) = incoming.get_mut(child) {
                *count -= 1;
                if *count == 0 {
                    ready.push(child);
                }
            }
        }
    }
    if let Some((source, target)) = dependencies.into_iter().find(|(source, target)| {
        incoming
            .get(source.node.as_str())
            .is_some_and(|count| *count > 0)
            && reachable(&links, &target.node, &source.node)
            // A cycle through an unresolved node can never run; the run
            // finishes Blocked instead of the whole graph failing to validate.
            && !links.keys().any(|node| {
                blocked.contains(*node)
                    && reachable(&links, &target.node, node)
                    && reachable(&links, node, &source.node)
            })
    }) {
        anyhow::bail!(
            "{}.{}: remove the circular dependency on {}.{} or route feedback through a bounded loop gate",
            target.node,
            target.port,
            source.node,
            source.port
        );
    }
    Ok(loop_edges)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WorkflowGraph;
    use uuid::Uuid;

    fn endpoint(node: &str, port: &str) -> Endpoint {
        Endpoint {
            node: node.into(),
            port: port.into(),
        }
    }

    fn edge(from: &str, to: &str, kind: EdgeKind) -> Edge {
        Edge {
            id: format!("{from}-{to}"),
            from: endpoint(from, "out"),
            to: endpoint(to, "in"),
            branch: EdgeBranch::Always,
            kind,
        }
    }

    fn fixture() -> Result<(GraphV2, Catalog)> {
        let mut graph = WorkflowGraph::template_db_to_ai_graph().to_v2(Uuid::new_v4())?;
        graph.edges.clear();
        let mut catalog = Catalog::default();
        let consumer = graph.nodes.last_mut().context("Missing consumer")?;
        consumer.node_type = "consumer".into();
        consumer.ports.push(Port {
            name: "prompt".into(),
            kind: PortType::Text,
            direction: PortDirection::Input,
            required: true,
        });
        catalog.register("consumer", 1, consumer.ports.clone())?;
        Ok((graph, catalog))
    }

    #[test]
    fn validate_connections_inputs() -> Result<()> {
        let (mut graph, catalog) = fixture()?;
        try_connect(
            &mut graph,
            edge("agents_md", "analyze", EdgeKind::Flow),
            &catalog,
        )?;
        let error = validate(&graph, &catalog)
            .expect_err("missing input")
            .to_string();
        assert!(error.contains("analyze") && error.contains("prompt"));
        let source = endpoint("db_fetch", "output");
        let target = endpoint("analyze", "prompt");
        let consumer = graph.nodes.last_mut().context("consumer")?;
        consumer
            .bindings
            .insert("prompt".into(), Binding::Static("context".into()));
        assert!(validate(&graph, &catalog)?.producers.is_empty());
        graph.nodes.last_mut().context("consumer")?.bindings.insert(
            "prompt".into(),
            Binding::Output {
                source: source.clone(),
                revision: 1,
            },
        );
        assert_eq!(
            validate(&graph, &catalog)?.producers,
            vec![(source.clone(), target.clone())]
        );
        graph.nodes.last_mut().context("consumer")?.bindings.clear();
        let data = Edge {
            from: source.clone(),
            to: target.clone(),
            ..edge("db_fetch", "analyze", EdgeKind::Data)
        };
        try_connect(&mut graph, data, &catalog)?;
        assert_eq!(
            validate(&graph, &catalog)?.producers,
            vec![(source, target)]
        );
        assert!(
            try_connect(
                &mut graph,
                edge("analyze", "db_fetch", EdgeKind::Flow),
                &catalog
            )
            .is_err()
        );
        graph.nodes.last_mut().context("consumer")?.version = 2;
        assert!(validate(&graph, &catalog).is_err());
        Ok(())
    }

    #[test]
    fn validate_connections_atomic() -> Result<()> {
        let catalog = Catalog::default();
        let mut graph = WorkflowGraph::template_db_to_ai_graph().to_v2(Uuid::new_v4())?;
        validate(&graph, &catalog)?;
        let original = graph.clone();
        let mut bad_rewire = edge("agents_md", "db_fetch", EdgeKind::Flow);
        bad_rewire.id = "e1".into();
        bad_rewire.from.port = "output".into();
        for invalid in [
            bad_rewire,
            edge("db_fetch", "analyze", EdgeKind::Flow),
            edge("analyze", "agents_md", EdgeKind::Flow),
            edge("missing", "analyze", EdgeKind::Async),
        ] {
            assert!(try_connect(&mut graph, invalid, &catalog).is_err());
            assert_eq!(graph, original);
        }
        let mut replacement = edge("agents_md", "db_fetch", EdgeKind::Async);
        replacement.id = "e1".into();
        try_connect(&mut graph, replacement.clone(), &catalog)?;
        assert_eq!(graph.edges.len(), 2);
        assert_eq!(graph.edges.first(), Some(&replacement));
        Ok(())
    }

    #[test]
    fn validate_connections_bidi() -> Result<()> {
        let catalog = Catalog::default();
        let mut graph = WorkflowGraph::template_db_to_ai_graph().to_v2(Uuid::new_v4())?;
        graph.edges.clear();
        for (initiator, max_turns, timeout_ms, valid) in [
            ("agents_md", 2, 200, true),
            ("analyze", 2, 200, true),
            ("db_fetch", 2, 200, false),
            ("agents_md", 0, 200, false),
            ("agents_md", 2, 0, false),
        ] {
            let exchange = edge(
                "agents_md",
                "analyze",
                EdgeKind::Bidi {
                    initiator: initiator.into(),
                    max_turns,
                    timeout_ms,
                },
            );
            graph.edges = vec![exchange.clone()];
            let result = validate(&graph, &catalog);
            if valid {
                assert_eq!(result?.graph.edges, vec![exchange]);
            } else {
                assert!(result.is_err());
            }
        }
        Ok(())
    }

    #[test]
    fn validate_connections_schema() -> Result<()> {
        let catalog = Catalog::default();
        let mut graph = WorkflowGraph::template_db_to_ai_graph().to_v2(Uuid::new_v4())?;
        graph.edges.first_mut().context("flow")?.branch = EdgeBranch::OnTrue;
        assert!(validate(&graph, &catalog).is_err());
        graph.edges.clear();
        graph.nodes.first_mut().context("source")?.ports.clear();
        assert!(validate(&graph, &catalog).is_err());
        Ok(())
    }

    fn graph_with_node(node_type: &str, type_version: f64) -> GraphV2 {
        GraphV2 {
            version: 2,
            id: Uuid::new_v4(),
            name: "graph".into(),
            description: String::new(),
            cwd: None,
            profile: Uuid::new_v4(),
            workspace: None,
            coordinator: crate::CoordinatorRef::Local,
            revision: 1,
            nodes: vec![Node {
                id: node_type.into(),
                label: node_type.into(),
                node_type: node_type.into(),
                version: 1,
                type_version,
                parameters: serde_json::json!({}),
                on_error: OnError::Stop,
                retry_on_fail: false,
                always_output_data: false,
                credential: None,
                configuration: serde_json::Value::Null,
                x: 0.0,
                y: 0.0,
                ports: crate::n8n::n8n_ports(node_type, 1),
                bindings: Default::default(),
                worker: None,
                policy: crate::ExecutionPolicy::Automatic,
                source: None,
            }],
            edges: Vec::new(),
            source: None,
        }
    }

    fn error_ports(graph: &GraphV2) -> usize {
        graph
            .nodes
            .iter()
            .flat_map(|node| node.ports.iter())
            .filter(|port| port.name == "error")
            .count()
    }

    fn n8n_catalog(types: &[(&str, u32)]) -> Result<Catalog> {
        let mut catalog = Catalog::default();
        for (node_type, last) in types {
            catalog.register_node(NodeSchema {
                node_type: (*node_type).into(),
                versions: 1..=*last,
                ports: crate::n8n::n8n_ports(node_type, 1),
                credentials: Vec::new(),
                error_output: false,
                variable_ports: true,
            })?;
        }
        Ok(catalog)
    }

    #[test]
    fn split_in_batches_on_a_cycle_is_blocked_and_other_cycles_still_fail() -> Result<()> {
        let catalog = n8n_catalog(&[
            ("n8n-nodes-base.manualTrigger", 1),
            ("n8n-nodes-base.splitInBatches", 3),
            ("n8n-nodes-base.set", 3),
            ("n8n-nodes-base.noOp", 1),
        ])?;
        let loop_file = crate::n8n::read(
            br#"{"name":"Loop","nodes":[
            {"parameters":{},"type":"n8n-nodes-base.manualTrigger","typeVersion":1,"position":[0,0],"id":"t","name":"T"},
            {"parameters":{"batchSize":2},"type":"n8n-nodes-base.splitInBatches","typeVersion":3,"position":[0,0],"id":"b","name":"B"},
            {"parameters":{},"type":"n8n-nodes-base.set","typeVersion":3,"position":[0,0],"id":"body","name":"Body"},
            {"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[0,0],"id":"done","name":"Done"}],
            "connections":{"T":{"main":[[{"node":"B","type":"main","index":0}]]},
            "B":{"main":[[{"node":"Done","type":"main","index":0}],[{"node":"Body","type":"main","index":0}]]},
            "Body":{"main":[[{"node":"B","type":"main","index":0}]]}}}"#,
        )?;
        let graph = crate::n8n::to_graph(&loop_file, Uuid::new_v4())?;
        let plan = validate(&graph, &catalog)?;
        assert_eq!(plan.loop_blocked, HashSet::from(["b".to_string()]));
        assert!(plan.blocked.contains("b") && !plan.blocked.contains("body"));

        let cycle_file = crate::n8n::read(
            br#"{"name":"Cycle","nodes":[
            {"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[0,0],"id":"a","name":"A"},
            {"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[0,0],"id":"c","name":"C"}],
            "connections":{"A":{"main":[[{"node":"C","type":"main","index":0}]]},
            "C":{"main":[[{"node":"A","type":"main","index":0}]]}}}"#,
        )?;
        let graph = crate::n8n::to_graph(&cycle_file, Uuid::new_v4())?;
        assert!(validate(&graph, &catalog).is_err());
        Ok(())
    }

    #[test]
    fn validate_versions_and_error_outputs() -> Result<()> {
        let mut catalog = Catalog::default();
        catalog.register_node(NodeSchema {
            node_type: "n8n-nodes-base.httpRequest".into(),
            versions: 3..=4,
            ports: crate::n8n::n8n_ports("httpRequest", 1),
            credentials: vec!["httpHeaderAuth".into()],
            error_output: true,
            variable_ports: false,
        })?;
        let mut graph = graph_with_node("n8n-nodes-base.httpRequest", 4.0);
        graph.nodes[0].on_error = OnError::ErrorOutput;
        assert!(validate(&graph, &catalog)?.blocked.is_empty());
        let plan = validate(&graph, &catalog)?;
        assert!(
            plan.graph.nodes[0]
                .ports
                .iter()
                .any(|port| port.name == "error")
        );
        graph.nodes[0].type_version = 2.0;
        assert_eq!(
            validate(&graph, &catalog)?.blocked,
            HashSet::from(["n8n-nodes-base.httpRequest".to_string()])
        );
        graph.nodes[0].type_version = 4.0;
        graph.nodes[0].ports.retain(|port| port.name != "in");
        assert!(
            validate(&graph, &catalog).is_err(),
            "in-range node still checks ports"
        );
        Ok(())
    }

    #[test]
    fn validate_resolves_versions_and_blocks_unresolved() -> Result<()> {
        let mut catalog = Catalog::default();
        let ports = vec![
            Port {
                name: "in".into(),
                direction: PortDirection::Input,
                kind: PortType::Json,
                required: false,
            },
            Port {
                name: "output".into(),
                direction: PortDirection::Output,
                kind: PortType::Json,
                required: false,
            },
        ];
        catalog.register_node(NodeSchema {
            node_type: "known".into(),
            versions: 2..=3,
            ports: ports.clone(),
            credentials: Vec::new(),
            error_output: false,
            variable_ports: false,
        })?;
        assert_eq!(
            catalog
                .resolve_version("known", 2.5)
                .context("inside range")?
                .versions,
            2..=3
        );
        assert!(catalog.resolve_version("known", 4.0).is_none());
        assert!(catalog.resolve_version("unknown", 1.0).is_none());

        let mut graph = graph_with_node("unknown", 1.0);
        graph.nodes[0].id = "source".into();
        graph.nodes[0].ports = ports.clone();
        graph.nodes.push(Node {
            id: "target".into(),
            label: "target".into(),
            ..graph.nodes[0].clone()
        });
        graph.nodes[1].node_type = "known".into();
        graph.nodes[1].type_version = 2.0;
        graph.edges.push(Edge {
            from: endpoint("source", "output"),
            to: endpoint("target", "in"),
            ..edge("source", "target", EdgeKind::Data)
        });
        let plan = validate(&graph, &catalog)?;
        assert_eq!(plan.blocked, HashSet::from(["source".to_string()]));
        assert!(plan.producers.is_empty());
        assert_eq!(plan.graph.edges.len(), 1);

        graph.nodes[0].node_type = "known".into();
        graph.nodes[0].type_version = 3.0;
        let plan = validate(&graph, &catalog)?;
        assert!(plan.blocked.is_empty());
        assert_eq!(
            plan.producers,
            vec![(endpoint("source", "output"), endpoint("target", "in"))]
        );
        Ok(())
    }

    #[test]
    fn validate_adds_error_output_once() -> Result<()> {
        let mut catalog = Catalog::default();
        catalog.register_node(NodeSchema {
            node_type: "http".into(),
            versions: 1..=1,
            ports: crate::n8n::n8n_ports("http", 1),
            credentials: Vec::new(),
            error_output: true,
            variable_ports: false,
        })?;
        let mut graph = graph_with_node("http", 1.0);
        graph.nodes[0].on_error = OnError::ErrorOutput;
        let plan = validate(&graph, &catalog)?;
        assert_eq!(error_ports(&plan.graph), 1);
        let again = validate(&plan.graph, &catalog)?;
        assert_eq!(error_ports(&again.graph), 1);
        let sink_port = Port {
            name: "in".into(),
            direction: PortDirection::Input,
            kind: PortType::Flow,
            required: false,
        };
        catalog.register("sink", 1, vec![sink_port.clone()])?;
        let mut stored = again.graph.clone();
        stored.nodes.push(Node {
            id: "sink".into(),
            label: "sink".into(),
            node_type: "sink".into(),
            ports: vec![sink_port],
            ..stored.nodes[0].clone()
        });
        try_connect(
            &mut stored,
            Edge {
                from: endpoint("http", "error"),
                to: endpoint("sink", "in"),
                ..edge("http", "sink", EdgeKind::Flow)
            },
            &catalog,
        )?;
        assert_eq!(error_ports(&stored), 1);
        Ok(())
    }

    #[test]
    fn validate_accepts_schema_declaring_the_error_port() -> Result<()> {
        let mut catalog = Catalog::default();
        let mut ports = crate::n8n::n8n_ports("http", 1);
        ports.push(Port {
            name: "error".into(),
            direction: PortDirection::Output,
            kind: PortType::Flow,
            required: false,
        });
        catalog.register_node(NodeSchema {
            node_type: "http".into(),
            versions: 1..=1,
            ports: ports.clone(),
            credentials: Vec::new(),
            error_output: true,
            variable_ports: false,
        })?;
        let mut graph = graph_with_node("http", 1.0);
        graph.nodes[0].on_error = OnError::ErrorOutput;
        graph.nodes[0].ports = ports;
        let plan = validate(&graph, &catalog)?;
        assert_eq!(error_ports(&plan.graph), 1);
        Ok(())
    }

    #[test]
    fn validate_skips_blocked_binding_sources() -> Result<()> {
        let mut catalog = Catalog::default();
        let ports = vec![
            Port {
                name: "in".into(),
                direction: PortDirection::Input,
                kind: PortType::Json,
                required: false,
            },
            Port {
                name: "output".into(),
                direction: PortDirection::Output,
                kind: PortType::Json,
                required: false,
            },
        ];
        catalog.register_node(NodeSchema {
            node_type: "known".into(),
            versions: 1..=1,
            ports: ports.clone(),
            credentials: Vec::new(),
            error_output: false,
            variable_ports: false,
        })?;
        let mut graph = graph_with_node("unknown", 1.0);
        graph.nodes[0].id = "source".into();
        // No output port on the blocked source: only the short-circuit keeps
        // this valid.
        graph.nodes[0].ports = vec![ports[0].clone()];
        graph.nodes.push(Node {
            id: "consumer".into(),
            label: "consumer".into(),
            node_type: "known".into(),
            type_version: 1.0,
            ports,
            bindings: std::collections::BTreeMap::from([(
                "in".to_string(),
                Binding::Output {
                    source: endpoint("source", "output"),
                    revision: 1,
                },
            )]),
            ..graph.nodes[0].clone()
        });
        let plan = validate(&graph, &catalog)?;
        assert_eq!(plan.blocked, HashSet::from(["source".to_string()]));
        assert!(plan.producers.is_empty());
        Ok(())
    }

    #[test]
    fn validate_treats_blocked_suppliers_as_connected() -> Result<()> {
        let mut catalog = Catalog::default();
        let ports = vec![
            Port {
                name: "in".into(),
                direction: PortDirection::Input,
                kind: PortType::Json,
                required: true,
            },
            Port {
                name: "output".into(),
                direction: PortDirection::Output,
                kind: PortType::Json,
                required: false,
            },
        ];
        catalog.register_node(NodeSchema {
            node_type: "known".into(),
            versions: 1..=1,
            ports: ports.clone(),
            credentials: Vec::new(),
            error_output: false,
            variable_ports: false,
        })?;
        let mut graph = graph_with_node("unknown", 1.0);
        graph.nodes[0].id = "source".into();
        graph.nodes[0].ports = ports.clone();
        graph.nodes.push(Node {
            id: "consumer".into(),
            label: "consumer".into(),
            node_type: "known".into(),
            type_version: 1.0,
            ports,
            ..graph.nodes[0].clone()
        });
        graph.edges.push(Edge {
            from: endpoint("source", "output"),
            to: endpoint("consumer", "in"),
            ..edge("source", "consumer", EdgeKind::Data)
        });
        let plan = validate(&graph, &catalog)?;
        assert_eq!(plan.blocked, HashSet::from(["source".to_string()]));
        assert!(plan.producers.is_empty());
        Ok(())
    }

    #[test]
    fn validate_drops_error_output_when_on_error_changes() -> Result<()> {
        let mut catalog = Catalog::default();
        catalog.register_node(NodeSchema {
            node_type: "http".into(),
            versions: 1..=1,
            ports: crate::n8n::n8n_ports("http", 1),
            credentials: Vec::new(),
            error_output: true,
            variable_ports: false,
        })?;
        let mut graph = graph_with_node("http", 1.0);
        graph.nodes[0].on_error = OnError::ErrorOutput;
        let plan = validate(&graph, &catalog)?;
        assert_eq!(error_ports(&plan.graph), 1);
        let mut stored = plan.graph;
        stored.nodes[0].on_error = OnError::Stop;
        let plan = validate(&stored, &catalog)?;
        assert_eq!(error_ports(&plan.graph), 0);
        assert_eq!(plan.graph.nodes[0].ports, crate::n8n::n8n_ports("http", 1));
        Ok(())
    }

    #[test]
    fn validate_accepts_fractional_type_versions() -> Result<()> {
        let mut catalog = Catalog::default();
        catalog.register_node(NodeSchema {
            node_type: "http".into(),
            versions: 4..=4,
            ports: crate::n8n::n8n_ports("http", 1),
            credentials: Vec::new(),
            error_output: false,
            variable_ports: false,
        })?;
        assert!(catalog.resolve_version("http", 4.2).is_some());
        assert!(catalog.resolve_version("http", 5.0).is_none());
        let mut graph = graph_with_node("http", 4.2);
        validate(&graph, &catalog)?;
        graph.nodes[0].type_version = 5.0;
        assert_eq!(validate(&graph, &catalog)?.blocked.len(), 1);
        Ok(())
    }

    #[test]
    fn validate_connections_loop() -> Result<()> {
        let catalog = Catalog::default();
        let mut graph = WorkflowGraph::template_agents_skill_loop().to_v2(Uuid::new_v4())?;
        assert_eq!(
            validate(&graph, &catalog)?.loop_edges,
            HashSet::from(["e4".to_string()])
        );
        assert!(
            try_connect(
                &mut graph,
                edge("review", "implement", EdgeKind::Flow),
                &catalog
            )
            .is_err()
        );
        graph.nodes.last_mut().context("gate")?.configuration["max_iterations"] = 0.into();
        validate(&graph, &catalog)?;
        graph.nodes.last_mut().context("gate")?.configuration["max_iterations"] = (-1).into();
        assert!(validate(&graph, &catalog).is_err());
        Ok(())
    }
}
