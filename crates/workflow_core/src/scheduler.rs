use crate::{EdgeBranch, EdgeKind, ExecutionPlan, ExecutionPolicy};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    pub id: Uuid,
    pub node: String,
    pub iteration: BTreeMap<String, u32>,
    pub number: u32,
    pub inputs: BTreeMap<String, OutputRef>,
    pub exchanges: Vec<Exchange>,
    pub async_parents: Vec<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exchange {
    pub caller: Uuid,
    pub edge: String,
    pub max_turns: u32,
    pub timeout_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputRef {
    pub id: Uuid,
    pub port: String,
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunEvent {
    Start,
    Poll,
    Pause,
    Resume,
    Cancel,
    StartNode(Uuid),
    Approve(Uuid),
    Reject(Uuid),
    Succeeded {
        attempt: Uuid,
        condition: Option<bool>,
        outputs: Vec<OutputRef>,
    },
    Failed(Uuid),
    Retry(Uuid),
    Turn {
        attempt: Uuid,
        edge: String,
    },
    Tick(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunStatus {
    Succeeded,
    Failed,
    Canceled,
    Rejected,
    Blocked,
    TimedOut,
    TurnLimit,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    Dispatch(Attempt),
    AwaitApproval(Attempt),
    AwaitStart(Attempt),
    Cancel(Uuid),
    Skipped(Uuid),
    Reply {
        caller: Uuid,
        attempt: Uuid,
        outputs: Vec<OutputRef>,
    },
    Finish(RunStatus),
}

#[derive(Clone, Serialize, Deserialize)]
enum Dependency {
    Control(EdgeBranch),
    Async,
    Data {
        port: String,
        target: String,
        required: bool,
        revision: u64,
    },
    Exchange {
        edge: String,
        max_turns: u32,
        timeout_ms: u64,
    },
}

#[derive(Clone, Serialize, Deserialize)]
enum State {
    Pending,
    Waiting,
    Ready,
    Running,
    Skipped,
    Failed,
    Done {
        condition: Option<bool>,
        outputs: Vec<OutputRef>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
struct Step {
    attempt: Attempt,
    policy: ExecutionPolicy,
    limit: Option<u32>,
    has_negative: bool,
    dependencies: Vec<(Uuid, Dependency)>,
    state: State,
    started: u64,
    turns: BTreeMap<String, u32>,
}

impl Step {
    fn create_attempt(&mut self, run: Uuid, number: u32) {
        self.attempt.number = number;
        let mut identity = number.to_be_bytes().to_vec();
        identity.extend_from_slice(&(self.attempt.node.len() as u64).to_be_bytes());
        identity.extend_from_slice(self.attempt.node.as_bytes());
        for (gate, count) in &self.attempt.iteration {
            identity.extend_from_slice(&(gate.len() as u64).to_be_bytes());
            identity.extend_from_slice(gate.as_bytes());
            identity.extend_from_slice(&count.to_be_bytes());
        }
        self.attempt.id = Uuid::new_v5(&run, &identity);
        self.turns.clear();
        self.state = State::Pending;
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Scheduler {
    run: Uuid,
    started: bool,
    paused: bool,
    finished: bool,
    child_failed: bool,
    now: u64,
    capacity: usize,
    steps: BTreeMap<Uuid, Step>,
    order: Vec<Uuid>,
}

impl Scheduler {
    pub fn new(run: Uuid, plan: ExecutionPlan) -> Result<Self> {
        let mut dependencies: BTreeMap<String, Vec<(String, Dependency)>> = BTreeMap::new();
        let mut successors: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        let mut exchanges = std::collections::HashSet::new();
        for edge in &plan.graph.edges {
            if plan.loop_edges.contains(&edge.id) {
                continue;
            }
            let (mut source, mut target) = (&edge.from.node, &edge.to.node);
            let dependency = match &edge.kind {
                EdgeKind::Data => continue,
                EdgeKind::Flow => Dependency::Control(edge.branch),
                EdgeKind::Async => Dependency::Async,
                EdgeKind::Bidi {
                    initiator,
                    max_turns,
                    timeout_ms,
                } => {
                    if initiator == target {
                        std::mem::swap(&mut source, &mut target);
                    }
                    ensure!(
                        exchanges.insert((source, target)),
                        "Duplicate exchange between {source} and {target}"
                    );
                    Dependency::Exchange {
                        edge: edge.id.clone(),
                        max_turns: *max_turns,
                        timeout_ms: *timeout_ms,
                    }
                }
            };
            dependencies
                .entry(target.clone())
                .or_default()
                .push((source.clone(), dependency));
            successors.entry(source).or_default().push(target);
        }
        for (source, target) in &plan.producers {
            let node = plan
                .graph
                .nodes
                .iter()
                .find(|node| node.id == target.node)
                .context("Unknown consumer")?;
            let required = node
                .ports
                .iter()
                .any(|port| port.name == target.port && port.required);
            let revision = match node.bindings.get(&target.port) {
                Some(crate::Binding::Output { revision, .. }) => *revision,
                _ => plan.graph.revision,
            };
            dependencies.entry(target.node.clone()).or_default().push((
                source.node.clone(),
                Dependency::Data {
                    port: source.port.clone(),
                    target: target.port.clone(),
                    required,
                    revision,
                },
            ));
        }

        // A gate's exit and its descendants belong to the enclosing iteration.
        let mut scopes = BTreeMap::<&str, BTreeMap<String, u32>>::new();
        for edge in plan
            .graph
            .edges
            .iter()
            .filter(|edge| plan.loop_edges.contains(&edge.id))
        {
            let gate = edge.from.node.as_str();
            let mut seen = std::collections::HashSet::new();
            let mut exits: Vec<_> = plan
                .graph
                .edges
                .iter()
                .filter(|edge| edge.from.node == gate && edge.branch == EdgeBranch::OnFalse)
                .map(|edge| edge.to.node.as_str())
                .collect();
            while let Some(node) = exits.pop() {
                if seen.insert(node) {
                    exits.extend(successors.get(node).into_iter().flatten().copied());
                }
            }
            let mut body = vec![gate, edge.to.node.as_str()];
            while let Some(node) = body.pop() {
                if seen.insert(node) {
                    scopes.entry(node).or_default().insert(gate.to_owned(), 0);
                    body.extend(successors.get(node).into_iter().flatten().copied());
                }
            }
        }
        let mut steps = BTreeMap::new();
        let mut order = vec![];
        let mut ids = BTreeMap::new();
        for node in &plan.graph.nodes {
            let limit = if node.node_type == "condition_loop" {
                Some(serde_json::from_value(
                    node.configuration["max_iterations"].clone(),
                )?)
            } else {
                None
            };
            let mut step =
                Step {
                    attempt: Attempt {
                        id: Uuid::nil(),
                        node: node.id.clone(),
                        number: 1,
                        iteration: scopes.remove(node.id.as_str()).unwrap_or_default(),
                        inputs: BTreeMap::new(),
                        exchanges: vec![],
                        async_parents: vec![],
                    },
                    policy: node.policy,
                    limit,
                    has_negative: plan.graph.edges.iter().any(|edge| {
                        edge.from.node == node.id && edge.branch == EdgeBranch::OnFalse
                    }),
                    dependencies: vec![],
                    state: State::Pending,
                    started: 0,
                    turns: BTreeMap::new(),
                };
            step.create_attempt(run, 1);
            ids.insert(node.id.clone(), step.attempt.id);
            order.push(step.attempt.id);
            steps.insert(step.attempt.id, step);
        }
        for step in steps.values_mut() {
            for (source, dependency) in dependencies.remove(&step.attempt.node).unwrap_or_default()
            {
                step.dependencies
                    .push((*ids.get(&source).context("Unknown producer")?, dependency));
            }
        }
        Ok(Self {
            run,
            started: false,
            paused: false,
            finished: false,
            child_failed: false,
            now: 0,
            capacity: 0,
            steps,
            order,
        })
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn advance(&mut self, event: RunEvent, capacity: usize) -> Result<Vec<Command>> {
        let commands = self.apply(event, capacity)?;
        self.capacity = capacity;
        Ok(commands)
    }

    fn apply(&mut self, event: RunEvent, capacity: usize) -> Result<Vec<Command>> {
        if self.finished {
            return Ok(vec![]);
        }
        ensure!(
            self.started || event == RunEvent::Start,
            "Start the run first"
        );
        let mut commands = vec![];
        match event {
            RunEvent::Start => {
                ensure!(!self.started, "Already started");
                self.started = true;
            }
            RunEvent::Pause => self.paused = true,
            RunEvent::Resume => self.paused = false,
            RunEvent::Poll => {}
            RunEvent::Cancel => return Ok(self.stop(RunStatus::Canceled)),
            RunEvent::StartNode(id) | RunEvent::Approve(id) | RunEvent::Reject(id) => {
                let step = self.steps.get_mut(&id).context("Unknown attempt")?;
                ensure!(
                    matches!(step.state, State::Waiting),
                    "Attempt is not waiting"
                );
                ensure!(
                    (step.policy == ExecutionPolicy::Manual)
                        == matches!(event, RunEvent::StartNode(_)),
                    "Wrong action for policy"
                );
                if matches!(event, RunEvent::Reject(_)) {
                    if !step.has_negative {
                        return Ok(self.stop(RunStatus::Rejected));
                    }
                    step.state = State::Done {
                        condition: Some(false),
                        outputs: vec![],
                    };
                } else {
                    step.state = State::Ready;
                }
            }
            RunEvent::Tick(now) => {
                ensure!(now >= self.now, "Time moved backwards");
                self.now = now;
                if self.steps.values().any(|step| {
                    matches!(step.state, State::Running)
                        && step
                            .attempt
                            .exchanges
                            .iter()
                            .any(|exchange| now - step.started >= exchange.timeout_ms)
                }) {
                    return Ok(self.stop(RunStatus::TimedOut));
                }
            }
            RunEvent::Turn { attempt, edge } => {
                let step = self.running(attempt)?;
                let exchange = step
                    .attempt
                    .exchanges
                    .iter()
                    .find(|exchange| exchange.edge == edge)
                    .context("Unknown exchange")?;
                let count = step.turns.entry(edge).or_default();
                *count += 1;
                if *count >= exchange.max_turns {
                    return Ok(self.stop(RunStatus::TurnLimit));
                }
            }
            RunEvent::Failed(id) => {
                let step = self.running(id)?;
                step.state = State::Failed;
                if step.attempt.async_parents.is_empty() {
                    return Ok(self.stop(RunStatus::Failed));
                }
                self.child_failed = true;
            }
            RunEvent::Retry(id) => {
                let run = self.run;
                let step = self.running(id)?;
                let number = step
                    .attempt
                    .number
                    .checked_add(1)
                    .context("Attempt overflow")?;
                step.create_attempt(run, number);
                let replacement = step.clone();
                self.replace(vec![(id, replacement)], false);
            }
            RunEvent::Succeeded {
                attempt,
                mut condition,
                outputs,
            } => {
                let step = self.running(attempt)?;
                let gate = step.attempt.node.clone();
                let count = step.attempt.iteration.get(&gate).copied();
                if let Some(limit) = step.limit {
                    condition = Some(
                        condition.context("Missing gate condition")?
                            && count.unwrap_or_default() < limit,
                    );
                }
                for exchange in &step.attempt.exchanges {
                    commands.push(Command::Reply {
                        caller: exchange.caller,
                        attempt,
                        outputs: outputs.clone(),
                    });
                }
                step.state = State::Done { condition, outputs };
                if condition == Some(true)
                    && let Some(count) = count
                {
                    let frame = step.attempt.iteration.clone();
                    self.repeat(&gate, &frame, count + 1);
                }
            }
        }
        self.schedule(capacity, &mut commands);
        Ok(commands)
    }

    fn running(&mut self, id: Uuid) -> Result<&mut Step> {
        let step = self
            .steps
            .get_mut(&id)
            .context("Unknown or stale attempt")?;
        ensure!(
            matches!(step.state, State::Running),
            "Attempt is not running"
        );
        Ok(step)
    }

    fn stop(&mut self, status: RunStatus) -> Vec<Command> {
        self.finished = true;
        self.order
            .iter()
            .filter(|id| {
                self.steps
                    .get(id)
                    .is_some_and(|step| matches!(step.state, State::Running))
            })
            .map(|id| Command::Cancel(*id))
            .chain([Command::Finish(status)])
            .collect()
    }

    fn repeat(&mut self, gate: &str, frame: &BTreeMap<String, u32>, count: u32) {
        let mut replacements = vec![];
        let mut included = std::collections::HashSet::new();
        for id in &self.order {
            let Some(step) = self.steps.get(id) else {
                continue;
            };
            if !frame
                .iter()
                .all(|(name, value)| step.attempt.iteration.get(name) == Some(value))
                || !included.insert(&step.attempt.node)
            {
                continue;
            }
            let mut next = step.clone();
            for (name, value) in &mut next.attempt.iteration {
                if name == gate {
                    *value = count;
                } else if !frame.contains_key(name) {
                    *value = 0;
                }
            }
            next.create_attempt(self.run, 1);
            replacements.push((*id, next));
        }
        let retain_frame = replacements.iter().any(|(id, _)| {
            self.steps.get(id).is_some_and(|step| {
                !matches!(
                    step.state,
                    State::Skipped | State::Failed | State::Done { .. }
                )
            })
        });
        self.replace(replacements, retain_frame);
    }

    fn replace(&mut self, replacements: Vec<(Uuid, Step)>, retain_frame: bool) {
        let ids: BTreeMap<_, _> = replacements
            .iter()
            .map(|(old, new)| (*old, new.attempt.id))
            .collect();
        // Async descendants still need their original producers after the next iteration starts.
        let mut retained = Vec::new();
        for (old, new) in replacements {
            if retain_frame {
                retained.push(old);
            } else {
                self.steps.remove(&old);
            }
            self.steps.insert(new.attempt.id, new);
        }
        for id in &mut self.order {
            if let Some(next) = ids.get(id) {
                *id = *next;
            }
        }
        self.order.extend(retained);
        for step in self.steps.values_mut() {
            if retain_frame && ids.contains_key(&step.attempt.id) {
                continue;
            }
            for (source, _) in &mut step.dependencies {
                if let Some(next) = ids.get(source) {
                    *source = *next;
                }
            }
        }
    }

    fn schedule(&mut self, capacity: usize, commands: &mut Vec<Command>) {
        let mut available = capacity.saturating_sub(
            self.steps
                .values()
                .filter(|step| matches!(step.state, State::Running))
                .count(),
        );
        loop {
            let mut propagated = false;
            for id in &self.order {
                let Some(step) = self.steps.get(id) else {
                    continue;
                };
                if matches!(step.state, State::Pending) {
                    let Some(ready) = self.ready(step) else {
                        continue;
                    };
                    let Some(step) = self.steps.get_mut(id) else {
                        continue;
                    };
                    let Some(attempt) = ready else {
                        step.state = State::Skipped;
                        commands.push(Command::Skipped(*id));
                        propagated = true;
                        continue;
                    };
                    step.attempt = attempt;
                    step.state = match step.policy {
                        ExecutionPolicy::Automatic => State::Ready,
                        policy => {
                            commands.push(if policy == ExecutionPolicy::Manual {
                                Command::AwaitStart(step.attempt.clone())
                            } else {
                                Command::AwaitApproval(step.attempt.clone())
                            });
                            State::Waiting
                        }
                    };
                }
                if !self.paused
                    && available > 0
                    && let Some(step) = self.steps.get_mut(id)
                    && matches!(step.state, State::Ready)
                {
                    step.state = State::Running;
                    step.started = self.now;
                    commands.push(Command::Dispatch(step.attempt.clone()));
                    available -= 1;
                }
            }
            if !propagated {
                break;
            }
        }
        if self.steps.values().all(|step| {
            matches!(
                step.state,
                State::Done { .. } | State::Skipped | State::Failed | State::Pending
            )
        }) {
            let blocked = self
                .steps
                .values()
                .any(|step| matches!(step.state, State::Pending));
            self.finished = true;
            commands.push(Command::Finish(if self.child_failed {
                RunStatus::Failed
            } else if blocked {
                RunStatus::Blocked
            } else {
                RunStatus::Succeeded
            }));
        }
    }

    fn ready(&self, step: &Step) -> Option<Option<Attempt>> {
        let mut attempt = step.attempt.clone();
        attempt.inputs.clear();
        attempt.exchanges.clear();
        attempt.async_parents.clear();
        let mut controls = 0;
        let mut taken = 0;
        let mut missing = false;
        for (id, dependency) in &step.dependencies {
            let source = self.steps.get(id)?;
            if matches!(source.state, State::Failed) {
                return Some(None);
            }
            if matches!(dependency, Dependency::Data { .. })
                && !matches!(source.state, State::Done { .. } | State::Skipped)
            {
                missing = true;
                continue;
            }
            let result = match &source.state {
                State::Skipped => None,
                State::Done { condition, outputs } => Some((*condition, outputs)),
                _ => return None,
            };
            match dependency {
                Dependency::Async => {
                    controls += 1;
                    if let Some((condition, _)) = result
                        && condition != Some(false)
                    {
                        taken += 1;
                        attempt.async_parents.push(*id);
                    }
                }
                Dependency::Control(branch) => {
                    controls += 1;
                    if let Some((condition, _)) = result
                        && match branch {
                            EdgeBranch::Always => condition != Some(false),
                            EdgeBranch::OnTrue => condition == Some(true),
                            EdgeBranch::OnFalse => condition == Some(false),
                        }
                    {
                        taken += 1;
                    }
                }
                Dependency::Exchange {
                    edge,
                    max_turns,
                    timeout_ms,
                } => {
                    controls += 1;
                    if let Some((condition, _)) = result
                        && condition != Some(false)
                    {
                        taken += 1;
                        attempt.exchanges.push(Exchange {
                            caller: *id,
                            edge: edge.clone(),
                            max_turns: *max_turns,
                            timeout_ms: *timeout_ms,
                        });
                    }
                }
                Dependency::Data {
                    port,
                    target,
                    required,
                    revision,
                } => {
                    if let Some(output) = result.and_then(|(_, outputs)| {
                        outputs
                            .iter()
                            .find(|output| output.port == *port && output.revision == *revision)
                    }) {
                        attempt.inputs.insert(target.clone(), output.clone());
                    } else {
                        missing |= *required;
                    }
                }
            }
        }
        if controls > 0 && taken == 0 {
            return Some(None);
        }
        if missing {
            return None;
        }
        Some(Some(attempt))
    }
}
#[cfg(test)]
mod schedule_branches {
    use super::*;
    use crate::{
        Catalog, ConditionOperator, GraphV2, NodeKind, WorkflowEdge, WorkflowGraph, WorkflowNode,
        validate,
    };
    use EdgeBranch::{Always, OnFalse, OnTrue};

    fn graph(nodes: &[&str], edges: &[(&str, &str, EdgeBranch)]) -> Result<GraphV2> {
        WorkflowGraph {
            id: Uuid::new_v4(),
            name: String::new(),
            description: String::new(),
            cwd: None,
            nodes: nodes
                .iter()
                .map(|name| WorkflowNode {
                    id: name.to_string(),
                    label: name.to_string(),
                    x: 0.,
                    y: 0.,
                    kind: if name.starts_with("gate") {
                        NodeKind::ConditionLoop {
                            operator: ConditionOperator::Always,
                            pattern: String::new(),
                            max_iterations: 1,
                        }
                    } else {
                        NodeKind::ContextFile {
                            path: String::new(),
                        }
                    },
                })
                .collect(),
            edges: edges
                .iter()
                .enumerate()
                .map(|(index, (from, to, branch))| WorkflowEdge {
                    id: index.to_string(),
                    from: from.to_string(),
                    to: to.to_string(),
                    branch: *branch,
                })
                .collect(),
        }
        .to_v2(Uuid::new_v4())
    }

    fn scheduler(graph: &GraphV2) -> Result<Scheduler> {
        Scheduler::new(Uuid::from_u128(1), validate(graph, &Catalog::default())?)
    }

    fn dispatch(commands: &[Command], name: &str) -> Result<Uuid> {
        commands
            .iter()
            .find_map(|command| match command {
                Command::Dispatch(attempt) if attempt.node == name => Some(attempt.id),
                _ => None,
            })
            .with_context(|| format!("missing {name} in {commands:?}"))
    }
    fn success(attempt: Uuid) -> RunEvent {
        RunEvent::Succeeded {
            attempt,
            condition: Some(true),
            outputs: vec![],
        }
    }

    #[test]
    fn capacity_and_join_after_taken_inputs() -> Result<()> {
        let graph = graph(
            &["gate", "a", "b", "c", "unused", "join"],
            &[
                ("gate", "a", OnTrue),
                ("gate", "b", OnTrue),
                ("gate", "c", OnTrue),
                ("gate", "unused", OnFalse),
                ("a", "join", Always),
                ("b", "join", Always),
                ("c", "join", Always),
                ("unused", "join", Always),
            ],
        )?;
        let mut run = scheduler(&graph)?;
        let gate = dispatch(&run.advance(RunEvent::Start, 2)?, "gate")?;
        let first = run.advance(success(gate), 2)?;
        assert_eq!(
            first
                .iter()
                .filter(|command| matches!(command, Command::Dispatch(_)))
                .count(),
            2
        );
        assert!(
            first
                .iter()
                .any(|command| matches!(command, Command::Skipped(_)))
        );
        let third = dispatch(&run.advance(success(dispatch(&first, "a")?), 2)?, "c")?;
        assert!(run.advance(success(third), 2)?.is_empty());
        let join = run.advance(success(dispatch(&first, "b")?), 2)?;
        assert_eq!(join.len(), 1);
        assert_eq!(
            run.advance(success(dispatch(&join, "join")?), 2)?,
            [Command::Finish(RunStatus::Succeeded)]
        );
        Ok(())
    }

    #[test]
    fn nested_loop_resets_and_true_limit_exits() -> Result<()> {
        for limit in [0, 3] {
            let mut graph = graph(
                &["body", "gate_inner", "gate_outer", "exit"],
                &[
                    ("body", "gate_inner", Always),
                    ("gate_inner", "body", OnTrue),
                    ("gate_inner", "gate_outer", OnFalse),
                    ("gate_outer", "body", OnTrue),
                    ("gate_outer", "exit", OnFalse),
                ],
            )?;
            graph
                .nodes
                .iter_mut()
                .find(|node| node.id == "gate_inner")
                .context("inner")?
                .configuration["max_iterations"] = limit.into();
            let mut run = scheduler(&graph)?;
            let mut commands = run.advance(RunEvent::Start, 1)?;
            for outer in 0..=1 {
                for inner in 0..=limit {
                    let [Command::Dispatch(attempt)] = commands.as_slice() else {
                        anyhow::bail!("missing body")
                    };
                    assert_eq!(attempt.node, "body");
                    assert_eq!(attempt.iteration.get("gate_inner"), Some(&inner));
                    assert_eq!(attempt.iteration.get("gate_outer"), Some(&outer));
                    commands = run.advance(success(attempt.id), 1)?;
                    commands = run.advance(success(dispatch(&commands, "gate_inner")?), 1)?;
                }
                commands = run.advance(success(dispatch(&commands, "gate_outer")?), 1)?;
            }
            dispatch(&commands, "exit")?;
        }
        Ok(())
    }

    #[test]
    fn async_failure_and_cancellation() -> Result<()> {
        let mut graph = graph(
            &["source", "child", "parent"],
            &[("source", "child", Always), ("source", "parent", Always)],
        )?;
        graph.edges.first_mut().context("async")?.kind = EdgeKind::Async;
        for cancel in [false, true] {
            let mut run = scheduler(&graph)?;
            let source = dispatch(&run.advance(RunEvent::Start, 2)?, "source")?;
            let children = run.advance(success(source), 2)?;
            let child = dispatch(&children, "child")?;
            let parent = dispatch(&children, "parent")?;
            let mut early_failure = run.clone();
            assert!(
                early_failure
                    .advance(RunEvent::Failed(child), 2)?
                    .is_empty()
            );
            assert_eq!(
                early_failure.advance(success(parent), 2)?,
                [Command::Finish(RunStatus::Failed)]
            );
            if cancel {
                let canceled = run.advance(RunEvent::Cancel, 2)?;
                assert!(
                    canceled.contains(&Command::Cancel(child))
                        && canceled.contains(&Command::Cancel(parent))
                );
                assert!(run.advance(success(child), 2)?.is_empty());
            } else {
                assert!(run.advance(success(parent), 2)?.is_empty());
                assert_eq!(
                    run.advance(RunEvent::Failed(child), 2)?,
                    [Command::Finish(RunStatus::Failed)]
                );
            }
        }
        Ok(())
    }

    #[test]
    fn bidi_stops_at_cap_timeout_or_reply() -> Result<()> {
        let mut graph = graph(&["peer", "caller"], &[("peer", "caller", Always)])?;
        graph.edges.first_mut().context("bidi")?.kind = EdgeKind::Bidi {
            initiator: "caller".into(),
            max_turns: 2,
            timeout_ms: 10,
        };
        for status in [
            RunStatus::TimedOut,
            RunStatus::TurnLimit,
            RunStatus::Succeeded,
        ] {
            let mut run = scheduler(&graph)?;
            let caller = dispatch(&run.advance(RunEvent::Start, 1)?, "caller")?;
            let peer = dispatch(&run.advance(success(caller), 1)?, "peer")?;
            let turn = RunEvent::Turn {
                attempt: peer,
                edge: "0".into(),
            };
            assert!(run.advance(turn.clone(), 1)?.is_empty());
            let commands = run.advance(
                match status {
                    RunStatus::TimedOut => RunEvent::Tick(10),
                    RunStatus::TurnLimit => turn,
                    _ => success(peer),
                },
                1,
            )?;
            assert_eq!(commands.last(), Some(&Command::Finish(status)));
            if status == RunStatus::Succeeded {
                assert_eq!(
                    commands.first(),
                    Some(&Command::Reply {
                        caller,
                        attempt: peer,
                        outputs: vec![]
                    })
                );
            } else {
                assert!(commands.contains(&Command::Cancel(peer)));
            }
        }
        Ok(())
    }

    #[test]
    fn manual_pause_and_rejection() -> Result<()> {
        let mut graph = graph(
            &["manual", "gate", "yes", "no", "peer"],
            &[
                ("manual", "gate", Always),
                ("gate", "yes", OnTrue),
                ("gate", "no", OnFalse),
                ("gate", "peer", Always),
            ],
        )?;
        graph.edges.last_mut().context("peer")?.kind = EdgeKind::Bidi {
            initiator: "gate".into(),
            max_turns: 1,
            timeout_ms: 10,
        };
        graph.nodes.first_mut().context("manual")?.policy = ExecutionPolicy::Manual;
        graph.nodes.get_mut(1).context("gate")?.policy = ExecutionPolicy::Approval;
        let mut run = scheduler(&graph)?;
        let commands = run.advance(RunEvent::Start, 1)?;
        let [Command::AwaitStart(manual)] = commands.as_slice() else {
            anyhow::bail!("manual")
        };
        assert!(run.advance(RunEvent::Approve(manual.id), 1).is_err());
        run.advance(RunEvent::Pause, 1)?;
        assert!(run.advance(RunEvent::StartNode(manual.id), 1)?.is_empty());
        let id = dispatch(&run.advance(RunEvent::Resume, 1)?, "manual")?;
        let commands = run.advance(success(id), 1)?;
        let [Command::AwaitApproval(gate)] = commands.as_slice() else {
            anyhow::bail!("approval")
        };
        let commands = run.advance(RunEvent::Reject(gate.id), 1)?;
        let negative = dispatch(&commands, "no")?;
        assert_eq!(
            run.advance(success(negative), 1)?,
            [Command::Finish(RunStatus::Succeeded)]
        );
        assert!(dispatch(&commands, "yes").is_err());
        Ok(())
    }
    #[test]
    fn overlapping_async_iteration_preserves_inflight_and_pending_children() -> Result<()> {
        let mut graph = graph(
            &["body", "gate", "child", "grandchild"],
            &[
                ("body", "gate", Always),
                ("gate", "body", OnTrue),
                ("body", "child", Always),
                ("child", "grandchild", Always),
            ],
        )?;
        graph.edges.get_mut(2).context("async")?.kind = EdgeKind::Async;
        let mut run = scheduler(&graph)?;
        let body = dispatch(&run.advance(RunEvent::Start, 2)?, "body")?;
        let first = run.advance(success(body), 2)?;
        let next = run.advance(success(dispatch(&first, "gate")?), 2)?;
        dispatch(&next, "body")?;
        let resumed = run.advance(success(dispatch(&first, "child")?), 2)?;
        dispatch(&resumed, "grandchild")?;
        Ok(())
    }

    #[test]
    fn checkpoint_retry_preserves_capacity_and_fences_stale_attempts() -> Result<()> {
        let graph = graph(&["a", "b"], &[("a", "b", Always)])?;
        let mut run = scheduler(&graph)?;
        let first = dispatch(&run.advance(RunEvent::Start, 1)?, "a")?;
        let mut restored: Scheduler = serde_json::from_slice(&serde_json::to_vec(&run)?)?;
        assert_eq!(restored.capacity(), 1);
        let retry = run.advance(RunEvent::Retry(first), 1)?;
        assert_eq!(restored.advance(RunEvent::Retry(first), 1)?, retry);
        let second = dispatch(&retry, "a")?;
        assert_ne!(first, second);
        assert!(run.advance(success(first), 10).is_err());
        assert_eq!(serde_json::to_vec(&run)?, serde_json::to_vec(&restored)?);
        dispatch(&run.advance(success(second), 1)?, "b")?;
        Ok(())
    }

    #[test]
    fn data_by_revision_or_blocked() -> Result<()> {
        let mut graph = graph(&["source", "consumer"], &[])?;
        let node = graph.nodes.last_mut().context("consumer")?;
        node.node_type = "consume".into();
        node.ports.push(crate::Port {
            name: "text".into(),
            direction: crate::PortDirection::Input,
            kind: crate::PortType::Text,
            required: true,
        });
        node.bindings.insert(
            "text".into(),
            crate::Binding::Output {
                source: crate::Endpoint {
                    node: "source".into(),
                    port: "output".into(),
                },
                revision: 4,
            },
        );
        let mut catalog = Catalog::default();
        catalog.register("consume", 1, node.ports.clone())?;
        for revision in [3, 4] {
            let mut run = Scheduler::new(Uuid::new_v4(), validate(&graph, &catalog)?)?;
            let first = run.advance(RunEvent::Start, 2)?;
            assert_eq!(first.len(), 1);
            let output = OutputRef {
                id: Uuid::new_v4(),
                port: "output".into(),
                revision,
            };
            let commands = run.advance(
                RunEvent::Succeeded {
                    attempt: dispatch(&first, "source")?,
                    condition: None,
                    outputs: vec![output.clone()],
                },
                2,
            )?;
            if revision == 4 {
                let [Command::Dispatch(attempt)] = commands.as_slice() else {
                    anyhow::bail!("consumer")
                };
                assert_eq!(attempt.inputs.get("text"), Some(&output));
            } else {
                assert_eq!(commands, [Command::Finish(RunStatus::Blocked)]);
            }
        }
        Ok(())
    }

    #[test]
    fn gate_always_path_runs_once_per_true_iteration() -> Result<()> {
        let graph = graph(
            &["body", "gate", "audit", "exit"],
            &[
                ("body", "gate", Always),
                ("gate", "body", OnTrue),
                ("gate", "audit", Always),
                ("gate", "exit", OnFalse),
            ],
        )?;
        let mut run = scheduler(&graph)?;
        let body = dispatch(&run.advance(RunEvent::Start, 2)?, "body")?;
        let gate = dispatch(&run.advance(success(body), 2)?, "gate")?;
        let next = run.advance(success(gate), 2)?;
        let audit = dispatch(&next, "audit")?;
        let gate = dispatch(&run.advance(success(dispatch(&next, "body")?), 2)?, "gate")?;
        let exit = run.advance(success(gate), 2)?;
        assert!(dispatch(&exit, "audit").is_err());
        assert!(
            run.advance(success(dispatch(&exit, "exit")?), 2)?
                .is_empty()
        );
        assert_eq!(
            run.advance(success(audit), 2)?,
            [Command::Finish(RunStatus::Succeeded)]
        );
        Ok(())
    }

    #[test]
    fn reject_without_negative_branch_stops_and_approve_dispatches() -> Result<()> {
        let mut graph = graph(&["write"], &[])?;
        graph.nodes.first_mut().context("write")?.policy = ExecutionPolicy::Approval;
        let mut run = scheduler(&graph)?;
        let commands = run.advance(RunEvent::Start, 1)?;
        let [Command::AwaitApproval(approval)] = commands.as_slice() else {
            anyhow::bail!("approval")
        };
        let mut reject = run.clone();
        assert_eq!(
            reject.advance(RunEvent::Reject(approval.id), 1)?,
            [Command::Finish(RunStatus::Rejected)]
        );
        assert_eq!(
            run.advance(RunEvent::Approve(approval.id), 1)?,
            [Command::Dispatch(approval.clone())]
        );
        Ok(())
    }
}
