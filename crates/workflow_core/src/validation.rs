use crate::{
    Binding, Edge, EdgeBranch, EdgeKind, Endpoint, GraphV2, Node, Port, PortDirection, PortType,
};
use anyhow::{Context, Result, ensure};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone)]
pub struct Catalog {
    schemas: HashMap<String, HashMap<u32, Vec<Port>>>,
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
        Self { schemas }
    }
}

impl Catalog {
    pub fn register(&mut self, node_type: &str, version: u32, ports: Vec<Port>) -> Result<()> {
        let mut names = HashSet::new();
        ensure!(
            !node_type.trim().is_empty() && version > 0,
            "Specify a node type and positive version"
        );
        for port in &ports {
            ensure!(
                !port.name.trim().is_empty() && names.insert(&port.name),
                "Give {node_type}.{} a unique port name",
                port.name
            );
        }
        let versions = self.schemas.entry(node_type.into()).or_default();
        ensure!(
            !versions.contains_key(&version),
            "Choose a new version for {node_type} v{version}"
        );
        versions.insert(version, ports);
        Ok(())
    }

    fn check(&self, node: &Node) -> Result<()> {
        let schema = self
            .schemas
            .get(&node.node_type)
            .and_then(|versions| versions.get(&node.version))
            .with_context(|| {
                format!("{}: install {} v{}", node.id, node.node_type, node.version)
            })?;
        for port in schema {
            ensure!(
                node.ports.contains(port),
                "{}.{}: restore the declared port type, direction and requirement",
                node.id,
                port.name
            );
        }
        ensure!(
            node.ports.len() == schema.len(),
            "{}: remove undeclared ports",
            node.id
        );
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
    let mut nodes = Nodes::new();
    for node in &graph.nodes {
        ensure!(
            !node.id.trim().is_empty() && nodes.insert(&node.id, node).is_none(),
            "Give node '{}' a unique ID",
            node.id
        );
        catalog.check(node)?;
    }
    let mut producers = Vec::new();
    let mut supplied = HashSet::new();
    for node in &graph.nodes {
        for (name, binding) in &node.bindings {
            let target = Endpoint {
                node: node.id.clone(),
                port: name.clone(),
            };
            let kind = port(&nodes, &target, PortDirection::Input)?;
            let compatible = match binding {
                Binding::Output { source, .. } => {
                    producers.push((source.clone(), target.clone()));
                    *kind != PortType::Flow && port(&nodes, source, PortDirection::Output)? == kind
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
    let loop_edges = check_cycles(&nodes, &graph.edges, &producers)?;
    Ok(ExecutionPlan {
        graph,
        producers,
        loop_edges,
    })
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
