use crate::{EdgeBranch, EdgeKind, ExecutionPlan, ExecutionPolicy, OnError, PortDirection};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteIntent {
    pub profile: Uuid,
    pub revision: u64,
    pub attempt: Uuid,
    pub target: String,
    pub digest: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub intent: WriteIntent,
    pub revoked: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AuthorizationError {
    Denied,
    Retest,
}

impl std::fmt::Display for AuthorizationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Denied => "Approval is invalid for this request",
            Self::Retest => "Artifact changed. Repeat tests and obtain fresh approval",
        })
    }
}
impl std::error::Error for AuthorizationError {}

pub fn authorize(grant: &Approval, request: &WriteIntent) -> Result<()> {
    let approved = &grant.intent;
    ensure!(
        !grant.revoked
            && !request.profile.is_nil()
            && !request.attempt.is_nil()
            && !request.target.trim().is_empty()
            && approved.profile == request.profile
            && approved.attempt == request.attempt
            && approved.revision == request.revision
            && approved.target == request.target,
        AuthorizationError::Denied
    );
    ensure!(
        approved.digest == request.digest,
        AuthorizationError::Retest
    );
    Ok(())
}

pub fn repair_scope(plan: &ExecutionPlan, changed: &[Uuid]) -> Result<Vec<Uuid>> {
    let nodes = plan
        .graph
        .nodes
        .iter()
        .map(|node| Uuid::parse_str(&node.id))
        .collect::<Result<BTreeSet<_>, _>>()?;
    ensure!(
        !changed.is_empty() && changed.iter().all(|id| nodes.contains(id)),
        "Select a known node"
    );
    let mut children = BTreeMap::<Uuid, Vec<Uuid>>::new();
    for edge in &plan.graph.edges {
        let from = Uuid::parse_str(&edge.from.node)?;
        let to = Uuid::parse_str(&edge.to.node)?;
        children.entry(from).or_default().push(to);
        if matches!(edge.kind, EdgeKind::Bidi { .. }) {
            children.entry(to).or_default().push(from);
        }
    }
    for (source, target) in &plan.producers {
        children
            .entry(Uuid::parse_str(&source.node)?)
            .or_default()
            .push(Uuid::parse_str(&target.node)?);
    }
    let mut queue = VecDeque::from(changed.to_vec());
    let mut invalid = BTreeSet::new();
    let mut order = Vec::new();
    while let Some(node) = queue.pop_front() {
        if invalid.insert(node) {
            order.push(node);
            queue.extend(children.remove(&node).unwrap_or_default());
        }
    }
    Ok(order)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    pub id: Uuid,
    pub node: String,
    pub iteration: BTreeMap<String, u32>,
    pub number: u32,
    pub inputs: BTreeMap<String, OutputRef>,
    #[serde(default)]
    pub flow_inputs: BTreeMap<String, OutputRef>,
    pub exchanges: Vec<Exchange>,
    pub async_parents: Vec<Uuid>,
    #[serde(default)]
    pub output_ports: Vec<String>,
}

impl Attempt {
    pub fn iteration_limit_reached(&self, limit: u32) -> bool {
        self.iteration.get(&self.node).copied().unwrap_or_default() >= limit
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exchange {
    pub caller: Uuid,
    pub edge: String,
    pub max_turns: u32,
    pub timeout_ms: u64,
}

const MAX_ATTEMPTS: u32 = 3;

/// `out` selects output 0 and `outN` output N; an error output has no index.
pub fn port_branch(port: &str) -> Option<u32> {
    match port.strip_prefix("out")? {
        "" => Some(0),
        digits => {
            let index = digits.parse::<u32>().ok()?;
            (index > 0).then_some(index)
        }
    }
}

/// n8n edges route by port name and are ref-driven: a port is taken when the
/// attempt produced a ref for it. `errored` additionally takes the `error` edge for
/// callers that only set the flag, but never suppresses refs that were produced, so
/// an attempt can feed `out` and `error` at once. Legacy Wu flow edges carry no
/// produced port, so an attempt that reports none keeps the condition-based routing
/// unless it errored.
fn port_taken(port: &str, outputs: &[OutputRef], declared: &[String], errored: bool) -> bool {
    if port == "error" {
        return errored || outputs.iter().any(|output| output.port == "error");
    }
    let Some(index) = port_branch(port) else {
        return !errored;
    };
    let produced = outputs
        .iter()
        .filter_map(|output| port_branch(&output.port))
        .collect::<BTreeSet<_>>();
    // Migrated Wu nodes always declare `out` beside a text `output`, so `out`
    // alone cannot tell them from n8n nodes; only they may omit output refs.
    let legacy = declared.iter().any(|name| name == "output");
    produced.contains(&index) || (produced.is_empty() && legacy && !errored)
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
        /// The attempt failed, but the node's `on_error` allowed the run to
        /// continue and route to its error output.
        #[serde(default)]
        error: bool,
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
    Control {
        branch: EdgeBranch,
        port: String,
        #[serde(default)]
        to: String,
    },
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
    Excluded,
    Failed,
    Done {
        condition: Option<bool>,
        outputs: Vec<OutputRef>,
        /// The attempt failed and its error output was taken.
        #[serde(default)]
        error: bool,
    },
}

#[derive(Clone, Serialize, Deserialize)]
struct Step {
    attempt: Attempt,
    policy: ExecutionPolicy,
    #[serde(default)]
    on_error: OnError,
    #[serde(default)]
    retry_on_fail: bool,
    limit: Option<u32>,
    has_negative: bool,
    dependencies: Vec<(Uuid, Dependency)>,
    state: State,
    started: Option<u64>,
    remaining: usize,
    successors: Vec<(Uuid, bool)>,
    remaining_controls: usize,
    dependency_failed: bool,
    owners: Vec<Uuid>,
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
        if number == 1 {
            self.turns.clear();
            self.started = None;
        }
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
    /// The plan holds nodes the catalog cannot resolve. A fork copies steps
    /// without their pending count, so the flag keeps the run reporting
    /// `Blocked` instead of `Succeeded`.
    #[serde(default)]
    blocked: bool,
    steps: BTreeMap<Uuid, Step>,
    members: BTreeMap<Uuid, Vec<Uuid>>,
    pending: usize,
    candidates: VecDeque<Uuid>,
    ready: VecDeque<Uuid>,
    running: BTreeSet<Uuid>,
    waiting: BTreeSet<Uuid>,
    deadlines: BTreeMap<Uuid, u64>,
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
                EdgeKind::Flow => Dependency::Control {
                    branch: edge.branch,
                    port: edge.from.port.clone(),
                    to: edge.to.port.clone(),
                },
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
                        flow_inputs: BTreeMap::new(),
                        exchanges: vec![],
                        async_parents: vec![],
                        output_ports: node
                            .ports
                            .iter()
                            .filter(|port| port.direction == PortDirection::Output)
                            .map(|port| port.name.clone())
                            .collect(),
                    },
                    policy: node.policy,
                    on_error: node.on_error,
                    retry_on_fail: node.retry_on_fail,
                    limit,
                    has_negative: plan.graph.edges.iter().any(|edge| {
                        edge.from.node == node.id && edge.branch == EdgeBranch::OnFalse
                    }),
                    dependencies: vec![],
                    state: State::Pending,
                    started: None,
                    remaining: 0,
                    successors: vec![],
                    remaining_controls: 0,
                    dependency_failed: false,
                    owners: vec![],
                    turns: BTreeMap::new(),
                };
            step.create_attempt(run, 1);
            if plan.blocked.contains(&node.id) {
                // An unresolved node never runs. It keeps its pending count so
                // the run reports `Blocked`; its consumers are skipped.
                step.state = State::Excluded;
            }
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
        let mut scheduler = Self {
            run,
            started: false,
            paused: false,
            finished: false,
            child_failed: false,
            now: 0,
            capacity: 0,
            blocked: !plan.blocked.is_empty(),
            steps,
            members: BTreeMap::new(),
            pending: 0,
            candidates: VecDeque::new(),
            ready: VecDeque::new(),
            running: BTreeSet::new(),
            waiting: BTreeSet::new(),
            deadlines: BTreeMap::new(),
        };
        for id in order {
            let step = scheduler.steps.get_mut(&id).context("Unknown node")?;
            for gate in step.attempt.iteration.keys() {
                let owner = *ids.get(gate).context("Unknown loop gate")?;
                step.owners.push(owner);
                scheduler.members.entry(owner).or_default().push(id);
            }
            scheduler.register(id);
        }
        Ok(scheduler)
    }

    pub fn waiting(&self) -> impl Iterator<Item = (&Attempt, ExecutionPolicy)> {
        self.waiting
            .iter()
            .filter_map(|id| self.steps.get(id))
            .map(|step| (&step.attempt, step.policy))
    }

    pub fn fork(&self, run: Uuid, plan: ExecutionPlan, changed: &[Uuid]) -> Result<Self> {
        let invalid = repair_scope(&plan, changed)?
            .into_iter()
            .map(|id| id.to_string())
            .collect::<BTreeSet<_>>();
        let revision = plan.graph.revision;
        let mut fork = Self::new(run, plan)?;
        let ids = fork
            .steps
            .iter()
            .map(|(id, step)| (step.attempt.node.clone(), *id))
            .collect::<BTreeMap<_, _>>();
        for previous in self.steps.values() {
            if invalid.contains(&previous.attempt.node) {
                continue;
            }
            let id = ids
                .get(&previous.attempt.node)
                .context("Missing checkpoint node")?;
            let step = fork
                .steps
                .get_mut(id)
                .context("Missing checkpoint attempt")?;
            ensure!(
                matches!(step.state, State::Pending | State::Excluded),
                "Overlapping loop checkpoints cannot be reused"
            );
            // Later repairs must distinguish an inactive branch from unfinished
            // work that was outside the confirmed scope.
            step.state = match &previous.state {
                State::Done {
                    condition,
                    outputs,
                    error,
                } => State::Done {
                    condition: *condition,
                    outputs: outputs
                        .iter()
                        .map(|output| OutputRef {
                            revision,
                            ..output.clone()
                        })
                        .collect(),
                    error: *error,
                },
                State::Skipped => State::Skipped,
                _ => State::Excluded,
            };
            fork.pending -= 1;
        }
        fork.candidates.clear();
        for (node, id) in ids {
            if invalid.contains(&node) {
                let step = fork.steps.get(&id).context("Missing repair attempt")?;
                for (source, _) in &step.dependencies {
                    let producer = fork.steps.get(source).context("Missing prerequisite")?;
                    ensure!(
                        !matches!(producer.state, State::Excluded),
                        "Include unfinished prerequisite {} in the repair",
                        producer.attempt.node
                    );
                }
                fork.count_remaining(id);
            } else {
                ensure!(
                    fork.steps
                        .get(&id)
                        .is_some_and(|step| !matches!(step.state, State::Pending)),
                    "Unconfirmed node in repair"
                );
            }
        }
        Ok(fork)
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
                self.waiting.remove(&id);
                if matches!(event, RunEvent::Reject(_)) {
                    if !step.has_negative {
                        return Ok(self.stop(RunStatus::Rejected));
                    }
                    step.state = State::Done {
                        condition: Some(false),
                        outputs: vec![],
                        error: false,
                    };
                    self.resolve(id);
                } else {
                    step.state = State::Ready;
                    self.ready.push_back(id);
                }
            }
            RunEvent::Tick(now) => {
                ensure!(now >= self.now, "Time moved backwards");
                self.now = now;
                if self.deadlines.values().any(|deadline| now >= *deadline) {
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
                if let Some(stop) = self.fail(id)? {
                    return Ok(stop);
                }
            }
            RunEvent::Retry(id) => self.retry(id)?,
            RunEvent::Succeeded {
                attempt,
                mut condition,
                outputs,
                error,
            } => {
                let step = self.running(attempt)?;
                if error && step.retry_on_fail && step.attempt.number < MAX_ATTEMPTS {
                    self.retry(attempt)?;
                } else if error && step.on_error == OnError::Stop {
                    if let Some(stop) = self.fail(attempt)? {
                        return Ok(stop);
                    }
                } else {
                    let step = self.running(attempt)?;
                    let gate = step.attempt.node.clone();
                    let count = step.attempt.iteration.get(&gate).copied();
                    if let Some(limit) = step.limit {
                        condition = Some(
                            condition.context("Missing gate condition")?
                                && !step.attempt.iteration_limit_reached(limit),
                        );
                    }
                    for exchange in &step.attempt.exchanges {
                        commands.push(Command::Reply {
                            caller: exchange.caller,
                            attempt,
                            outputs: outputs.clone(),
                        });
                    }
                    step.state = State::Done {
                        condition,
                        outputs,
                        error,
                    };
                    if condition == Some(true)
                        && let Some(count) = count
                    {
                        let frame = step.attempt.iteration.clone();
                        self.repeat(attempt, &gate, &frame, count + 1);
                    }
                    self.resolve(attempt);
                }
            }
        }
        self.schedule(capacity, &mut commands);
        Ok(commands)
    }

    /// Fails the attempt, re-dispatching it when the node asked for retries.
    /// Returns the stop commands when the whole run must end.
    fn fail(&mut self, id: Uuid) -> Result<Option<Vec<Command>>> {
        let step = self.running(id)?;
        if step.retry_on_fail && step.attempt.number < MAX_ATTEMPTS {
            self.retry(id)?;
            return Ok(None);
        }
        let step = self.running(id)?;
        if step.on_error != OnError::Stop {
            step.state = State::Done {
                condition: None,
                outputs: vec![],
                error: true,
            };
            self.resolve(id);
            return Ok(None);
        }
        step.state = State::Failed;
        let independent = step.attempt.async_parents.is_empty();
        self.resolve(id);
        if independent {
            return Ok(Some(self.stop(RunStatus::Failed)));
        }
        self.child_failed = true;
        Ok(None)
    }

    fn retry(&mut self, id: Uuid) -> Result<()> {
        let run = self.run;
        let step = self.running(id)?;
        let number = step
            .attempt
            .number
            .checked_add(1)
            .context("Attempt overflow")?;
        step.create_attempt(run, number);
        let replacement = step.clone();
        self.running.remove(&id);
        if let Some(deadline) = self.deadlines.remove(&id) {
            self.deadlines.insert(replacement.attempt.id, deadline);
        }
        self.replace(vec![(id, replacement)], false);
        Ok(())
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
        self.running
            .iter()
            .map(|id| Command::Cancel(*id))
            .chain([Command::Finish(status)])
            .collect()
    }

    fn repeat(&mut self, owner: Uuid, gate: &str, frame: &BTreeMap<String, u32>, count: u32) {
        let mut replacements = vec![];
        for id in self.members.get(&owner).into_iter().flatten() {
            let Some(step) = self.steps.get(id) else {
                continue;
            };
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
        // Rewire only the boundary of the replaced frame. An overlapping async
        // child keeps the old producers until its own descendants have drained.
        let mut boundary = BTreeSet::new();
        let mut enclosing = BTreeSet::new();
        for (old, step) in &replacements {
            for (source, _) in &step.dependencies {
                if !retain_frame
                    && !ids.contains_key(source)
                    && let Some(producer) = self.steps.get_mut(source)
                {
                    producer.successors.retain(|(id, _)| id != old);
                }
            }
            for owner in &step.owners {
                if !ids.contains_key(owner) {
                    enclosing.insert(*owner);
                }
            }
            if let Some(previous) = self.steps.get_mut(old) {
                previous.successors.retain(|(target, _)| {
                    if ids.contains_key(target) {
                        true
                    } else {
                        boundary.insert(*target);
                        false
                    }
                });
            }
        }
        for owner in enclosing {
            if let Some(members) = self.members.get_mut(&owner) {
                for id in members {
                    if let Some(next) = ids.get(id) {
                        *id = *next;
                    }
                }
            }
        }
        let mut created = vec![];
        for (old, mut step) in replacements {
            if !retain_frame {
                self.steps.remove(&old);
            }
            if let Some(mut members) = self.members.remove(&old) {
                if retain_frame {
                    self.members.insert(old, members.clone());
                }
                for id in &mut members {
                    if let Some(next) = ids.get(id) {
                        *id = *next;
                    } else if let Some(member) = self.steps.get_mut(id) {
                        for owner in &mut member.owners {
                            if *owner == old {
                                *owner = step.attempt.id;
                            }
                        }
                    }
                }
                self.members.insert(step.attempt.id, members);
            }
            for owner in &mut step.owners {
                if let Some(next) = ids.get(owner) {
                    *owner = *next;
                }
            }
            for (source, _) in &mut step.dependencies {
                if let Some(next) = ids.get(source) {
                    *source = *next;
                }
            }
            step.successors.clear();
            created.push(step.attempt.id);
            self.steps.insert(step.attempt.id, step);
        }
        for id in created {
            self.register(id);
        }
        for id in boundary {
            let Some(consumer) = self.steps.get_mut(&id) else {
                continue;
            };
            let mut changed = vec![];
            for (source, dependency) in &mut consumer.dependencies {
                if let Some(next) = ids.get(source) {
                    changed.push((*next, !matches!(dependency, Dependency::Data { .. })));
                    *source = *next;
                }
            }
            for (source, control) in changed {
                if let Some(step) = self.steps.get_mut(&source) {
                    step.successors.push((id, control));
                }
            }
            self.count_remaining(id);
        }
    }

    fn register(&mut self, id: Uuid) {
        let Some(step) = self.steps.get(&id) else {
            return;
        };
        let sources: Vec<_> = step
            .dependencies
            .iter()
            .map(|(source, dependency)| (*source, !matches!(dependency, Dependency::Data { .. })))
            .collect();
        for (source, control) in sources {
            if let Some(step) = self.steps.get_mut(&source) {
                step.successors.push((id, control));
            }
        }
        self.pending += 1;
        self.count_remaining(id);
    }

    fn count_remaining(&mut self, id: Uuid) {
        let Some(step) = self.steps.get(&id) else {
            return;
        };
        let mut remaining = 0;
        let mut controls = 0;
        let mut remaining_controls = 0;
        let mut dependency_failed = false;
        for (source, dependency) in &step.dependencies {
            let control = !matches!(dependency, Dependency::Data { .. });
            controls += usize::from(control);
            match self.steps.get(source).map(|producer| &producer.state) {
                Some(State::Failed) => dependency_failed = true,
                // An excluded prerequisite is resolved: it was never going to
                // run, so it must not hold or fail its consumers.
                Some(State::Done { .. } | State::Skipped | State::Excluded) => {}
                _ => {
                    remaining += 1;
                    remaining_controls += usize::from(control);
                }
            }
        }
        if let Some(step) = self.steps.get_mut(&id)
            && matches!(step.state, State::Pending)
        {
            step.remaining = remaining;
            step.remaining_controls = remaining_controls;
            step.dependency_failed = dependency_failed;
            if dependency_failed || remaining == 0 || (controls > 0 && remaining_controls == 0) {
                self.candidates.push_back(id);
            }
        }
    }

    fn resolve(&mut self, id: Uuid) {
        self.running.remove(&id);
        self.deadlines.remove(&id);
        let Some(step) = self.steps.get(&id) else {
            return;
        };
        let failed = matches!(step.state, State::Failed);
        for (target, control) in step.successors.clone() {
            if let Some(consumer) = self.steps.get_mut(&target)
                && matches!(consumer.state, State::Pending)
                && consumer.remaining > 0
            {
                consumer.remaining -= 1;
                if control {
                    consumer.remaining_controls -= 1;
                }
                consumer.dependency_failed |= failed;
                if failed
                    || consumer.remaining == 0
                    || (control && consumer.remaining_controls == 0)
                {
                    self.candidates.push_back(target);
                }
            }
        }
    }

    fn schedule(&mut self, capacity: usize, commands: &mut Vec<Command>) {
        while let Some(id) = self.candidates.pop_front() {
            let Some(step) = self.steps.get(&id) else {
                continue;
            };
            if !matches!(step.state, State::Pending) {
                continue;
            }
            let Some(ready) = self.ready(step) else {
                continue;
            };
            let Some(step) = self.steps.get_mut(&id) else {
                continue;
            };
            self.pending -= 1;
            let Some(attempt) = ready else {
                step.state = State::Skipped;
                commands.push(Command::Skipped(id));
                self.resolve(id);
                continue;
            };
            step.attempt = attempt;
            if step.policy == ExecutionPolicy::Automatic {
                step.state = State::Ready;
                self.ready.push_back(id);
            } else {
                step.state = State::Waiting;
                self.waiting.insert(id);
                commands.push(if step.policy == ExecutionPolicy::Manual {
                    Command::AwaitStart(step.attempt.clone())
                } else {
                    Command::AwaitApproval(step.attempt.clone())
                });
            }
        }
        while !self.paused
            && self.running.len() < capacity
            && let Some(id) = self.ready.pop_front()
        {
            let Some(step) = self.steps.get_mut(&id) else {
                continue;
            };
            step.state = State::Running;
            self.running.insert(id);
            let start = *step.started.get_or_insert(self.now);
            if let Some(timeout) = step
                .attempt
                .exchanges
                .iter()
                .map(|exchange| exchange.timeout_ms)
                .min()
            {
                self.deadlines.insert(id, start.saturating_add(timeout));
            }
            commands.push(Command::Dispatch(step.attempt.clone()));
        }
        if self.ready.is_empty() && self.waiting.is_empty() && self.running.is_empty() {
            self.finished = true;
            commands.push(Command::Finish(if self.child_failed {
                RunStatus::Failed
            } else if self.pending > 0 || self.blocked {
                RunStatus::Blocked
            } else {
                RunStatus::Succeeded
            }));
        }
    }

    fn ready(&self, step: &Step) -> Option<Option<Attempt>> {
        if step.dependency_failed {
            return Some(None);
        }
        if step.remaining_controls > 0 {
            return None;
        }
        let mut attempt = step.attempt.clone();
        attempt.inputs.clear();
        attempt.flow_inputs.clear();
        attempt.exchanges.clear();
        attempt.async_parents.clear();
        let mut controls = 0;
        let mut taken = 0;
        let mut missing = false;
        for (id, dependency) in &step.dependencies {
            let source = self.steps.get(id)?;
            if matches!(dependency, Dependency::Data { .. })
                && !matches!(
                    source.state,
                    State::Done { .. } | State::Skipped | State::Excluded
                )
            {
                missing = true;
                continue;
            }
            let result = match &source.state {
                State::Skipped | State::Excluded => None,
                State::Done {
                    condition,
                    outputs,
                    error,
                } => Some((*condition, outputs, *error)),
                _ => return None,
            };
            let previously_taken = taken;
            match dependency {
                Dependency::Async => {
                    controls += 1;
                    if let Some((condition, _, error)) = result
                        && condition != Some(false)
                        && !error
                    {
                        taken += 1;
                        attempt.async_parents.push(*id);
                    }
                }
                Dependency::Control { branch, port, to } => {
                    controls += 1;
                    if let Some((condition, outputs, error)) = result
                        && match branch {
                            EdgeBranch::OnTrue => condition == Some(true),
                            EdgeBranch::OnFalse => condition == Some(false),
                            EdgeBranch::Always => {
                                condition != Some(false)
                                    && port_taken(
                                        port,
                                        outputs,
                                        &source.attempt.output_ports,
                                        error,
                                    )
                            }
                        }
                    {
                        taken += 1;
                        // n8n edges carry the items of the produced port to the
                        // consumer's input port; legacy `output` refs stay untouched.
                        // Last writer wins when two edges feed one input port.
                        if (port_branch(port).is_some() || port == "error")
                            && !to.is_empty()
                            && let Some(output) = outputs.iter().find(|output| output.port == *port)
                        {
                            attempt.inputs.insert(to.clone(), output.clone());
                        }
                    }
                }
                Dependency::Exchange {
                    edge,
                    max_turns,
                    timeout_ms,
                } => {
                    controls += 1;
                    if let Some((condition, _, error)) = result
                        && condition != Some(false)
                        && !error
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
                    if let Some(output) = result.and_then(|(_, outputs, _)| {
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
            if taken > previously_taken {
                // Keep the exact activating output when parallel loop frames overlap.
                if matches!(dependency, Dependency::Control { .. } | Dependency::Async)
                    && let Some((_, outputs, _)) = result
                    && let Some(output) = outputs.iter().find(|output| output.port == "output")
                {
                    attempt
                        .flow_inputs
                        .insert(source.attempt.node.clone(), output.clone());
                }
                attempt
                    .async_parents
                    .extend_from_slice(&source.attempt.async_parents);
            }
        }
        attempt.async_parents.sort_unstable();
        attempt.async_parents.dedup();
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
            error: false,
        }
    }

    fn attempt_number(commands: &[Command]) -> Result<u32> {
        commands
            .iter()
            .find_map(|command| match command {
                Command::Dispatch(attempt) => Some(attempt.number),
                _ => None,
            })
            .context("missing dispatch")
    }

    fn error_plan(on_error: OnError, error_edge: bool) -> Result<ExecutionPlan> {
        error_plan_with_retry(on_error, error_edge, false)
    }

    fn error_plan_with_retry(
        on_error: OnError,
        error_edge: bool,
        retry_on_fail: bool,
    ) -> Result<ExecutionPlan> {
        let mut graph = graph(
            &["http", "success", "recover"],
            &[("http", "success", Always)],
        )?;
        let http = graph.nodes.first_mut().context("http")?;
        http.node_type = "http".into();
        http.on_error = on_error;
        http.retry_on_fail = retry_on_fail;
        http.ports = crate::n8n::n8n_ports("http", 1);
        if error_edge {
            graph.edges.push(crate::Edge {
                id: "recover".into(),
                from: crate::Endpoint {
                    node: "http".into(),
                    port: "error".into(),
                },
                to: crate::Endpoint {
                    node: "recover".into(),
                    port: "in".into(),
                },
                branch: Always,
                kind: EdgeKind::Flow,
            });
        } else {
            graph.nodes.retain(|node| node.id != "recover");
        }
        let mut catalog = Catalog::default();
        catalog.register_node(crate::validation::NodeSchema {
            node_type: "http".into(),
            versions: 1..=1,
            ports: crate::n8n::n8n_ports("http", 1),
            credentials: vec![],
            error_output: true,
            variable_ports: false,
        })?;
        validate(&graph, &catalog)
    }

    fn plan_with_error_output() -> Result<ExecutionPlan> {
        error_plan(OnError::ErrorOutput, true)
    }

    fn plan_with_error_output_stop() -> Result<ExecutionPlan> {
        error_plan(OnError::Stop, false)
    }

    fn plan_with_retry() -> Result<ExecutionPlan> {
        let mut graph = graph(&["http"], &[])?;
        graph.nodes.first_mut().context("http")?.retry_on_fail = true;
        validate(&graph, &Catalog::default())
    }

    fn failed_attempt(attempt: Uuid) -> RunEvent {
        RunEvent::Succeeded {
            attempt,
            condition: None,
            outputs: vec![],
            error: true,
        }
    }

    #[test]
    fn error_output_continues_and_routes() -> Result<()> {
        let mut scheduler = Scheduler::new(Uuid::new_v4(), plan_with_error_output()?)?;
        let dispatched = scheduler.advance(RunEvent::Start, 4)?;
        let first = dispatch(&dispatched, "http")?;
        let commands = scheduler.advance(failed_attempt(first), 4)?;
        assert!(commands.iter().any(
            |command| matches!(command, Command::Dispatch(attempt) if attempt.node == "recover")
        ));
        assert!(!commands.iter().any(
            |command| matches!(command, Command::Dispatch(attempt) if attempt.node == "success")
        ));
        Ok(())
    }

    fn output_ref(port: &str) -> OutputRef {
        OutputRef {
            id: Uuid::new_v4(),
            port: port.into(),
            revision: 1,
        }
    }

    #[test]
    fn error_edge_delivers_the_error_ref_as_input() -> Result<()> {
        let mut scheduler = Scheduler::new(Uuid::new_v4(), plan_with_error_output()?)?;
        let dispatched = scheduler.advance(RunEvent::Start, 4)?;
        let first = dispatch(&dispatched, "http")?;
        let error = output_ref("error");
        let commands = scheduler.advance(
            RunEvent::Succeeded {
                attempt: first,
                condition: None,
                outputs: vec![error.clone()],
                error: true,
            },
            4,
        )?;
        let recover = commands
            .iter()
            .find_map(|command| match command {
                Command::Dispatch(attempt) if attempt.node == "recover" => Some(attempt),
                _ => None,
            })
            .context("recover")?;
        assert_eq!(recover.inputs.get("in"), Some(&error));
        Ok(())
    }

    #[test]
    fn mixed_success_and_error_refs_activate_both_branches() -> Result<()> {
        let mut scheduler = Scheduler::new(Uuid::new_v4(), plan_with_error_output()?)?;
        let dispatched = scheduler.advance(RunEvent::Start, 4)?;
        let first = dispatch(&dispatched, "http")?;
        let (out, error) = (output_ref("out"), output_ref("error"));
        let commands = scheduler.advance(
            RunEvent::Succeeded {
                attempt: first,
                condition: None,
                outputs: vec![out.clone(), error.clone()],
                error: true,
            },
            4,
        )?;
        let input_of = |node: &str| {
            commands.iter().find_map(|command| match command {
                Command::Dispatch(attempt) if attempt.node == node => {
                    Some(attempt.inputs.get("in").cloned())
                }
                _ => None,
            })
        };
        assert_eq!(input_of("success"), Some(Some(out)));
        assert_eq!(input_of("recover"), Some(Some(error)));
        Ok(())
    }

    #[test]
    fn error_flag_without_refs_takes_only_the_error_edge() -> Result<()> {
        let mut scheduler = Scheduler::new(Uuid::new_v4(), plan_with_error_output()?)?;
        let first = dispatch(&scheduler.advance(RunEvent::Start, 4)?, "http")?;
        let commands = scheduler.advance(failed_attempt(first), 4)?;
        let dispatched: Vec<_> = commands
            .iter()
            .filter_map(|command| match command {
                Command::Dispatch(attempt) => Some(attempt.node.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(dispatched, ["recover"]);
        Ok(())
    }

    #[test]
    fn error_ref_without_the_flag_still_takes_the_error_edge() -> Result<()> {
        let mut scheduler = Scheduler::new(Uuid::new_v4(), plan_with_error_output()?)?;
        let first = dispatch(&scheduler.advance(RunEvent::Start, 4)?, "http")?;
        let commands = scheduler.advance(
            RunEvent::Succeeded {
                attempt: first,
                condition: None,
                outputs: vec![output_ref("error")],
                error: false,
            },
            4,
        )?;
        assert!(commands.iter().any(
            |command| matches!(command, Command::Dispatch(attempt) if attempt.node == "recover")
        ));
        Ok(())
    }

    #[test]
    fn two_producers_into_one_port_keep_the_last_writer() -> Result<()> {
        let graph = graph(&["a", "b", "c"], &[("a", "c", Always), ("b", "c", Always)])?;
        let mut scheduler = scheduler(&graph)?;
        let started = scheduler.advance(RunEvent::Start, 4)?;
        let (first, second) = (output_ref("out"), output_ref("out"));
        scheduler.advance(
            RunEvent::Succeeded {
                attempt: dispatch(&started, "a")?,
                condition: None,
                outputs: vec![first],
                error: false,
            },
            4,
        )?;
        let commands = scheduler.advance(
            RunEvent::Succeeded {
                attempt: dispatch(&started, "b")?,
                condition: None,
                outputs: vec![second.clone()],
                error: false,
            },
            4,
        )?;
        let join = commands
            .iter()
            .find_map(|command| match command {
                Command::Dispatch(attempt) if attempt.node == "c" => Some(attempt),
                _ => None,
            })
            .context("join")?;
        assert_eq!(join.inputs.get("in"), Some(&second));
        Ok(())
    }

    #[test]
    fn stop_on_error_fails_run() -> Result<()> {
        let mut scheduler = Scheduler::new(Uuid::new_v4(), plan_with_error_output_stop()?)?;
        let dispatched = scheduler.advance(RunEvent::Start, 4)?;
        let first = dispatch(&dispatched, "http")?;
        let commands = scheduler.advance(failed_attempt(first), 4)?;
        assert!(matches!(
            commands.last(),
            Some(Command::Finish(RunStatus::Failed))
        ));
        Ok(())
    }

    #[test]
    fn retry_on_fail_redispatches_up_to_three() -> Result<()> {
        let mut scheduler = Scheduler::new(Uuid::new_v4(), plan_with_retry()?)?;
        let mut attempt = dispatch(&scheduler.advance(RunEvent::Start, 4)?, "http")?;
        for expected in 2..=3 {
            let commands = scheduler.advance(RunEvent::Failed(attempt), 4)?;
            assert_eq!(attempt_number(&commands)?, expected);
            attempt = dispatch(&commands, "http")?;
        }
        let commands = scheduler.advance(RunEvent::Failed(attempt), 4)?;
        assert!(matches!(
            commands.last(),
            Some(Command::Finish(RunStatus::Failed))
        ));
        Ok(())
    }

    #[test]
    fn port_branch_reads_n8n_output_names() {
        assert_eq!(port_branch("out"), Some(0));
        assert_eq!(port_branch("out1"), Some(1));
        assert_eq!(port_branch("out12"), Some(12));
        assert_eq!(port_branch("out0"), None);
        assert_eq!(port_branch("error"), None);
        assert_eq!(port_branch("output"), None);
    }

    #[test]
    fn success_routes_by_output_port() -> Result<()> {
        let mut graph = graph(
            &["branch", "left", "right"],
            &[("branch", "left", Always), ("branch", "right", Always)],
        )?;
        graph.edges[1].from.port = "out1".into();
        let branch = graph.nodes.first_mut().context("branch")?;
        branch.node_type = "branch".into();
        branch.ports = crate::n8n::n8n_ports("branch", 2);
        let mut catalog = Catalog::default();
        catalog.register_node(crate::validation::NodeSchema {
            node_type: "branch".into(),
            versions: 1..=1,
            ports: crate::n8n::n8n_ports("branch", 2),
            credentials: vec![],
            error_output: false,
            variable_ports: false,
        })?;
        let plan = validate(&graph, &catalog)?;
        for (port, expected) in [("out", "left"), ("out1", "right")] {
            let mut run = Scheduler::new(Uuid::new_v4(), plan.clone())?;
            let first = dispatch(&run.advance(RunEvent::Start, 4)?, "branch")?;
            let commands = run.advance(
                RunEvent::Succeeded {
                    attempt: first,
                    condition: None,
                    outputs: vec![OutputRef {
                        id: Uuid::new_v4(),
                        port: port.into(),
                        revision: 1,
                    }],
                    error: false,
                },
                4,
            )?;
            let nodes: Vec<_> = commands
                .iter()
                .filter_map(|command| match command {
                    Command::Dispatch(attempt) => Some(attempt.node.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(nodes, [expected]);
        }
        Ok(())
    }

    #[test]
    fn continue_on_error_skips_normal_output() -> Result<()> {
        let mut scheduler = Scheduler::new(Uuid::new_v4(), error_plan(OnError::Continue, false)?)?;
        let first = dispatch(&scheduler.advance(RunEvent::Start, 4)?, "http")?;
        let commands = scheduler.advance(failed_attempt(first), 4)?;
        assert!(!commands.iter().any(
            |command| matches!(command, Command::Dispatch(attempt) if attempt.node == "success")
        ));
        assert!(
            commands
                .iter()
                .any(|command| matches!(command, Command::Skipped(_)))
        );
        assert_eq!(
            commands.last(),
            Some(&Command::Finish(RunStatus::Succeeded))
        );
        Ok(())
    }

    #[test]
    fn success_does_not_reach_the_error_branch() -> Result<()> {
        let mut scheduler = Scheduler::new(Uuid::new_v4(), plan_with_error_output()?)?;
        let first = dispatch(&scheduler.advance(RunEvent::Start, 4)?, "http")?;
        let commands = scheduler.advance(
            RunEvent::Succeeded {
                attempt: first,
                condition: None,
                outputs: vec![OutputRef {
                    id: Uuid::new_v4(),
                    port: "out".into(),
                    revision: 1,
                }],
                error: false,
            },
            4,
        )?;
        assert!(commands.iter().any(
            |command| matches!(command, Command::Dispatch(attempt) if attempt.node == "success")
        ));
        assert!(!commands.iter().any(
            |command| matches!(command, Command::Dispatch(attempt) if attempt.node == "recover")
        ));
        Ok(())
    }

    fn dispatched_nodes(commands: &[Command]) -> Vec<&str> {
        commands
            .iter()
            .filter_map(|command| match command {
                Command::Dispatch(attempt) => Some(attempt.node.as_str()),
                _ => None,
            })
            .collect()
    }

    fn output_on(port: &str) -> OutputRef {
        OutputRef {
            id: Uuid::new_v4(),
            port: port.into(),
            revision: 1,
        }
    }

    #[test]
    fn error_output_retry_succeeds_on_second_attempt() -> Result<()> {
        let plan = error_plan_with_retry(OnError::ErrorOutput, true, true)?;
        let mut scheduler = Scheduler::new(Uuid::new_v4(), plan)?;
        let first = dispatch(&scheduler.advance(RunEvent::Start, 4)?, "http")?;
        let commands = scheduler.advance(failed_attempt(first), 4)?;
        assert_eq!(attempt_number(&commands)?, 2);
        assert_eq!(dispatched_nodes(&commands), ["http"]);
        let second = dispatch(&commands, "http")?;
        let commands = scheduler.advance(
            RunEvent::Succeeded {
                attempt: second,
                condition: None,
                outputs: vec![output_on("out")],
                error: false,
            },
            4,
        )?;
        assert_eq!(dispatched_nodes(&commands), ["success"]);
        Ok(())
    }

    #[test]
    fn error_output_retry_exhausted_routes_to_error_port() -> Result<()> {
        let plan = error_plan_with_retry(OnError::ErrorOutput, true, true)?;
        let mut scheduler = Scheduler::new(Uuid::new_v4(), plan)?;
        let mut attempt = dispatch(&scheduler.advance(RunEvent::Start, 4)?, "http")?;
        for expected in 2..=3 {
            let commands = scheduler.advance(failed_attempt(attempt), 4)?;
            assert_eq!(attempt_number(&commands)?, expected);
            attempt = dispatch(&commands, "http")?;
        }
        let commands = scheduler.advance(failed_attempt(attempt), 4)?;
        assert_eq!(dispatched_nodes(&commands), ["recover"]);
        assert!(
            !commands
                .iter()
                .any(|command| matches!(command, Command::Finish(RunStatus::Failed)))
        );
        Ok(())
    }

    #[test]
    fn error_output_failed_event_routes_to_error_port() -> Result<()> {
        let mut scheduler = Scheduler::new(Uuid::new_v4(), plan_with_error_output()?)?;
        let first = dispatch(&scheduler.advance(RunEvent::Start, 4)?, "http")?;
        let commands = scheduler.advance(RunEvent::Failed(first), 4)?;
        assert_eq!(dispatched_nodes(&commands), ["recover"]);
        Ok(())
    }

    #[test]
    fn stop_with_retry_exhausted_still_fails() -> Result<()> {
        let plan = error_plan_with_retry(OnError::Stop, false, true)?;
        let mut scheduler = Scheduler::new(Uuid::new_v4(), plan)?;
        let mut attempt = dispatch(&scheduler.advance(RunEvent::Start, 4)?, "http")?;
        for _ in 2..=3 {
            attempt = dispatch(&scheduler.advance(failed_attempt(attempt), 4)?, "http")?;
        }
        let commands = scheduler.advance(failed_attempt(attempt), 4)?;
        assert_eq!(commands.last(), Some(&Command::Finish(RunStatus::Failed)));
        Ok(())
    }

    #[test]
    fn legacy_node_without_ports_activates_out_edge() -> Result<()> {
        let graph = graph(&["legacy", "next"], &[("legacy", "next", Always)])?;
        let plan = validate(&graph, &Catalog::default())?;
        let mut run = Scheduler::new(Uuid::new_v4(), plan)?;
        let first = dispatch(&run.advance(RunEvent::Start, 4)?, "legacy")?;
        let commands = run.advance(success(first), 4)?;
        assert_eq!(dispatched_nodes(&commands), ["next"]);
        Ok(())
    }

    #[test]
    fn declared_ports_without_output_activate_no_branch() -> Result<()> {
        let mut graph = graph(
            &["branch", "left", "right"],
            &[("branch", "left", Always), ("branch", "right", Always)],
        )?;
        graph.edges[1].from.port = "out1".into();
        let branch = graph.nodes.first_mut().context("branch")?;
        branch.node_type = "branch".into();
        branch.ports = crate::n8n::n8n_ports("branch", 2);
        let mut catalog = Catalog::default();
        catalog.register_node(crate::validation::NodeSchema {
            node_type: "branch".into(),
            versions: 1..=1,
            ports: crate::n8n::n8n_ports("branch", 2),
            credentials: vec![],
            error_output: false,
            variable_ports: false,
        })?;
        let mut run = Scheduler::new(Uuid::new_v4(), validate(&graph, &catalog)?)?;
        let first = dispatch(&run.advance(RunEvent::Start, 4)?, "branch")?;
        let commands = run.advance(success(first), 4)?;
        assert!(dispatched_nodes(&commands).is_empty());
        Ok(())
    }

    fn cycle_graph(resolved: bool) -> Result<GraphV2> {
        let mut graph = graph(
            &["first", "second", "third"],
            &[
                ("first", "second", Always),
                ("second", "third", Always),
                ("third", "first", Always),
            ],
        )?;
        if !resolved {
            graph.nodes.first_mut().context("first")?.node_type = "unresolved".into();
        }
        Ok(graph)
    }

    #[test]
    fn cycle_through_blocked_node_finishes_blocked() -> Result<()> {
        let plan = validate(&cycle_graph(false)?, &Catalog::default())?;
        assert!(plan.loop_edges.is_empty());
        let mut run = Scheduler::new(Uuid::new_v4(), plan)?;
        let commands = run.advance(RunEvent::Start, 4)?;
        assert_eq!(commands.last(), Some(&Command::Finish(RunStatus::Blocked)));
        Ok(())
    }

    #[test]
    fn cycle_without_blocked_node_is_rejected() -> Result<()> {
        let error = validate(&cycle_graph(true)?, &Catalog::default())
            .expect_err("cycle")
            .to_string();
        assert!(error.contains("circular dependency"));
        Ok(())
    }

    #[test]
    fn loop_edges_agree_with_graph_edges_beside_blocked_cycle() -> Result<()> {
        let mut graph = graph(
            &["gate", "body", "unknown", "other"],
            &[("gate", "body", OnTrue), ("body", "gate", Always)],
        )?;
        graph.nodes.get_mut(2).context("unknown")?.node_type = "unresolved".into();
        let plan = validate(&graph, &Catalog::default())?;
        assert!(plan.blocked.contains("unknown"));
        assert!(!plan.loop_edges.is_empty());
        assert!(
            plan.loop_edges
                .iter()
                .all(|id| plan.graph.edges.iter().any(|edge| &edge.id == id))
        );
        Ok(())
    }

    #[test]
    fn blocked_node_is_excluded_and_run_finishes_blocked() -> Result<()> {
        let mut graph = graph(
            &["blocked_node", "downstream", "other"],
            &[("blocked_node", "downstream", Always)],
        )?;
        graph.nodes.first_mut().context("blocked")?.node_type = "unresolved".into();
        let plan = validate(&graph, &Catalog::default())?;
        assert_eq!(
            plan.blocked,
            std::collections::HashSet::from(["blocked_node".into()])
        );
        let mut run = Scheduler::new(Uuid::new_v4(), plan)?;
        let commands = run.advance(RunEvent::Start, 2)?;
        assert!(
            !commands
                .iter()
                .any(|command| matches!(command, Command::Dispatch(attempt)
                    if attempt.node == "blocked_node"))
        );
        assert!(
            commands
                .iter()
                .any(|command| matches!(command, Command::Skipped(_)))
        );
        let other = dispatch(&commands, "other")?;
        assert_eq!(
            run.advance(success(other), 2)?,
            [Command::Finish(RunStatus::Blocked)]
        );
        Ok(())
    }

    #[test]
    fn approval_revision_rejects_canceled_prerequisite_outside_repair() -> Result<()> {
        let source = Uuid::new_v4();
        let selected = Uuid::new_v4();
        let names = [source, selected].map(|id| id.to_string());
        let [producer, consumer] = names.each_ref().map(String::as_str);
        let independent = Uuid::new_v4();
        let graph = graph(
            &[producer, consumer, &independent.to_string()],
            &[(producer, consumer, Always)],
        )?;
        let mut parent = scheduler(&graph)?;
        dispatch(&parent.advance(RunEvent::Start, 2)?, producer)?;
        parent.advance(RunEvent::Cancel, 2)?;
        let plan = validate(&graph, &Catalog::default())?;
        assert_eq!(repair_scope(&plan, &[selected])?, [selected]);
        assert!(
            parent
                .fork(Uuid::new_v4(), plan.clone(), &[selected])
                .is_err()
        );

        let mut parallel = parent.fork(Uuid::new_v4(), plan.clone(), &[independent])?;
        let only = dispatch(
            &parallel.advance(RunEvent::Start, 1)?,
            &independent.to_string(),
        )?;
        parallel.advance(success(only), 1)?;
        assert!(
            parallel
                .fork(Uuid::new_v4(), plan.clone(), &[selected])
                .is_err()
        );

        let mut child = parent.fork(Uuid::new_v4(), plan, &[source])?;
        let first = dispatch(&child.advance(RunEvent::Start, 1)?, producer)?;
        dispatch(&child.advance(success(first), 1)?, consumer)?;
        Ok(())
    }

    #[test]
    fn approval_revision_canceled_parallel_branch_stays_outside_repair() -> Result<()> {
        let selected = Uuid::new_v4();
        let unlisted = Uuid::new_v4();
        let graph = graph(&[&selected.to_string(), &unlisted.to_string()], &[])?;
        let mut parent = scheduler(&graph)?;
        let active = parent.advance(RunEvent::Start, 2)?;
        dispatch(&active, &unlisted.to_string())?;
        parent.advance(RunEvent::Cancel, 2)?;
        let plan = validate(&graph, &Catalog::default())?;
        assert_eq!(repair_scope(&plan, &[selected])?, [selected]);
        let mut child = parent.fork(Uuid::new_v4(), plan, &[selected])?;
        let commands = child.advance(RunEvent::Start, 2)?;
        let only = dispatch(&commands, &selected.to_string())?;
        assert!(dispatch(&commands, &unlisted.to_string()).is_err());
        assert_eq!(
            child.advance(success(only), 2)?,
            [Command::Finish(RunStatus::Succeeded)]
        );
        Ok(())
    }

    #[test]
    fn approval_revision() -> Result<()> {
        let request = WriteIntent {
            profile: Uuid::new_v4(),
            revision: 4,
            attempt: Uuid::new_v4(),
            target: "dev".into(),
            digest: [1; 32],
        };
        let grant = Approval {
            intent: request.clone(),
            revoked: false,
        };
        authorize(&grant, &request)?;
        for changed in [
            WriteIntent {
                target: "prod".into(),
                ..request.clone()
            },
            WriteIntent {
                profile: Uuid::new_v4(),
                ..request.clone()
            },
            WriteIntent {
                revision: 5,
                ..request.clone()
            },
            WriteIntent {
                attempt: Uuid::new_v4(),
                ..request.clone()
            },
        ] {
            assert!(authorize(&grant, &changed).is_err());
        }
        assert_eq!(
            authorize(
                &grant,
                &WriteIntent {
                    digest: [2; 32],
                    ..request.clone()
                }
            )
            .expect_err("changed digest requires tests")
            .downcast_ref(),
            Some(&AuthorizationError::Retest)
        );
        assert!(
            authorize(
                &Approval {
                    revoked: true,
                    ..grant
                },
                &request
            )
            .is_err()
        );
        let [source, changed, downstream, join] = std::array::from_fn(|_| Uuid::new_v4());
        let names = [source, changed, downstream, join].map(|id| id.to_string());
        let [a, b, c, d] = names.each_ref().map(String::as_str);
        let graph = graph(
            &[a, b, c, d],
            &[(a, b, Always), (b, c, Always), (c, d, Always)],
        )?;
        let plan = validate(&graph, &Catalog::default())?;
        assert_eq!(
            repair_scope(&plan, &[changed])?,
            [changed, downstream, join]
        );
        assert!(repair_scope(&plan, &[Uuid::new_v4()]).is_err());
        let mut run = scheduler(&graph)?;
        let first = dispatch(&run.advance(RunEvent::Start, 1)?, a)?;
        let artifact = OutputRef {
            id: Uuid::new_v4(),
            port: "output".into(),
            revision: 1,
        };
        run.advance(
            RunEvent::Succeeded {
                attempt: first,
                condition: None,
                outputs: vec![artifact.clone()],
                error: false,
            },
            1,
        )?;
        let before = serde_json::to_vec(&run)?;
        let mut revised = plan;
        revised.graph.revision += 1;
        let mut fork = run.fork(Uuid::new_v4(), revised, &[changed])?;
        let commands = fork.advance(RunEvent::Start, 1)?;
        let [Command::Dispatch(attempt)] = commands.as_slice() else {
            anyhow::bail!("expected repair")
        };
        assert_eq!(attempt.node, b);
        assert_eq!(
            attempt.flow_inputs.get(a).context("reused output")?.id,
            artifact.id
        );
        assert_eq!(serde_json::to_vec(&run)?, before);
        Ok(())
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
    fn worker_scope_activating_outputs_follow_the_taken_branch() -> Result<()> {
        let mut graph = graph(
            &["body", "gate_choice", "left", "right", "join", "gate_loop"],
            &[
                ("body", "gate_choice", Always),
                ("gate_choice", "left", Always),
                ("gate_choice", "right", OnFalse),
                ("left", "join", Always),
                ("right", "join", Always),
                ("join", "gate_loop", Always),
                ("gate_loop", "body", OnTrue),
            ],
        )?;
        graph
            .nodes
            .iter_mut()
            .find(|node| node.id == "gate_choice")
            .context("gate")?
            .configuration["max_iterations"] = 10.into();
        let mut run = scheduler(&graph)?;
        let mut commands = run.advance(RunEvent::Start, 1)?;
        for branch in ["left", "right"] {
            commands = run.advance(success(dispatch(&commands, "body")?), 1)?;
            commands = run.advance(
                RunEvent::Succeeded {
                    attempt: dispatch(&commands, "gate_choice")?,
                    condition: Some(branch == "left"),
                    outputs: vec![],
                    error: false,
                },
                1,
            )?;
            let output = OutputRef {
                id: Uuid::new_v4(),
                port: "output".into(),
                revision: 1,
            };
            commands = run.advance(
                RunEvent::Succeeded {
                    attempt: dispatch(&commands, branch)?,
                    condition: None,
                    outputs: vec![output.clone()],
                    error: false,
                },
                1,
            )?;
            let [Command::Dispatch(join)] = commands.as_slice() else {
                anyhow::bail!("join")
            };
            assert_eq!(
                join.flow_inputs,
                BTreeMap::from([(branch.to_owned(), output)])
            );
            commands = run.advance(success(join.id), 1)?;
            commands = run.advance(success(dispatch(&commands, "gate_loop")?), 1)?;
        }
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
        let original = OutputRef {
            id: Uuid::new_v4(),
            port: "output".into(),
            revision: 1,
        };
        let first = run.advance(
            RunEvent::Succeeded {
                attempt: body,
                condition: None,
                outputs: vec![original.clone()],
                error: false,
            },
            2,
        )?;
        let next = run.advance(success(dispatch(&first, "gate")?), 2)?;
        let next_body = dispatch(&next, "body")?;
        let old_child = dispatch(&first, "child")?;
        let mut overlap = run.clone();
        let newer = OutputRef {
            id: Uuid::new_v4(),
            ..original.clone()
        };
        let later = overlap.advance(
            RunEvent::Succeeded {
                attempt: next_body,
                condition: None,
                outputs: vec![newer.clone()],
                error: false,
            },
            3,
        )?;
        let new_child = dispatch(&later, "child")?;
        assert_eq!(
            overlap
                .steps
                .get(&new_child)
                .context("new child")?
                .attempt
                .flow_inputs
                .get("body"),
            Some(&newer)
        );
        assert_eq!(
            overlap
                .steps
                .get(&old_child)
                .context("child")?
                .attempt
                .flow_inputs
                .get("body"),
            Some(&original)
        );
        let resumed = run.advance(success(dispatch(&first, "child")?), 2)?;
        let grandchild = dispatch(&resumed, "grandchild")?;
        assert!(run.advance(RunEvent::Failed(grandchild), 2)?.is_empty());
        dispatch(&run.advance(success(next_body), 2)?, "gate")?;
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
                    error: false,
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

    #[test]
    fn retry_preserves_exchange_turns_and_deadline() -> Result<()> {
        let mut graph = graph(&["caller", "peer"], &[("caller", "peer", Always)])?;
        graph.edges.first_mut().context("bidi")?.kind = EdgeKind::Bidi {
            initiator: "caller".into(),
            max_turns: 2,
            timeout_ms: 10,
        };
        let mut run = scheduler(&graph)?;
        let caller = dispatch(&run.advance(RunEvent::Start, 1)?, "caller")?;
        let peer = dispatch(&run.advance(success(caller), 1)?, "peer")?;
        run.advance(
            RunEvent::Turn {
                attempt: peer,
                edge: "0".into(),
            },
            1,
        )?;
        run.advance(RunEvent::Tick(9), 1)?;
        let retry = dispatch(&run.advance(RunEvent::Retry(peer), 1)?, "peer")?;
        let mut timeout = run.clone();
        assert_eq!(
            run.advance(
                RunEvent::Turn {
                    attempt: retry,
                    edge: "0".into()
                },
                1
            )?,
            [
                Command::Cancel(retry),
                Command::Finish(RunStatus::TurnLimit)
            ]
        );
        assert_eq!(
            timeout.advance(RunEvent::Tick(10), 1)?,
            [Command::Cancel(retry), Command::Finish(RunStatus::TimedOut)]
        );
        Ok(())
    }

    #[test]
    fn newly_ready_successor_does_not_starve_queued_work() -> Result<()> {
        let graph = graph(&["a", "b", "root"], &[("a", "b", Always)])?;
        let mut run = scheduler(&graph)?;
        let first = dispatch(&run.advance(RunEvent::Start, 1)?, "a")?;
        let root = dispatch(&run.advance(success(first), 1)?, "root")?;
        dispatch(&run.advance(success(root), 1)?, "b")?;
        Ok(())
    }

    #[test]
    fn skipped_control_does_not_wait_for_an_unresolved_data_dependency() -> Result<()> {
        let mut graph = graph(
            &["gate", "producer", "unused", "join"],
            &[
                ("gate", "unused", OnFalse),
                ("gate", "join", OnTrue),
                ("unused", "join", Always),
            ],
        )?;
        let node = graph
            .nodes
            .iter_mut()
            .find(|node| node.id == "unused")
            .context("unused")?;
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
                    node: "producer".into(),
                    port: "output".into(),
                },
                revision: 1,
            },
        );
        let mut catalog = Catalog::default();
        catalog.register("consume", 1, node.ports.clone())?;
        let mut run = Scheduler::new(Uuid::new_v4(), validate(&graph, &catalog)?)?;
        let first = run.advance(RunEvent::Start, 2)?;
        dispatch(&run.advance(success(dispatch(&first, "gate")?), 2)?, "join")?;
        Ok(())
    }

    #[test]
    fn failed_async_input_skips_data_consumer_and_releases_join() -> Result<()> {
        let mut graph = graph(
            &[
                "start",
                "child",
                "blocked",
                "consumer",
                "foreground",
                "join",
            ],
            &[
                ("start", "child", Always),
                ("start", "foreground", Always),
                ("foreground", "join", Always),
                ("consumer", "join", Always),
            ],
        )?;
        graph.edges.first_mut().context("async")?.kind = EdgeKind::Async;
        let mut catalog = Catalog::default();
        for (name, sources) in [
            ("blocked", vec!["start"]),
            ("consumer", vec!["blocked", "child"]),
        ] {
            let node = graph
                .nodes
                .iter_mut()
                .find(|node| node.id == name)
                .context("consumer")?;
            node.node_type = name.into();
            for source in sources {
                node.ports.push(crate::Port {
                    name: source.into(),
                    direction: crate::PortDirection::Input,
                    kind: crate::PortType::Text,
                    required: true,
                });
                node.bindings.insert(
                    source.into(),
                    crate::Binding::Output {
                        source: crate::Endpoint {
                            node: source.into(),
                            port: "output".into(),
                        },
                        revision: 1,
                    },
                );
            }
            catalog.register(name, 1, node.ports.clone())?;
        }
        let mut run = Scheduler::new(Uuid::new_v4(), validate(&graph, &catalog)?)?;
        let start = dispatch(&run.advance(RunEvent::Start, 2)?, "start")?;
        let branches = run.advance(success(start), 2)?;
        assert!(
            run.advance(success(dispatch(&branches, "foreground")?), 2)?
                .is_empty()
        );
        let commands = run.advance(RunEvent::Failed(dispatch(&branches, "child")?), 2)?;
        let join = dispatch(&commands, "join")?;
        assert!(
            commands
                .iter()
                .any(|command| matches!(command, Command::Skipped(_)))
        );
        assert_eq!(
            run.advance(success(join), 2)?,
            [Command::Finish(RunStatus::Failed)]
        );
        Ok(())
    }
}
