use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{
    SqliteConnection, SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    types::Json,
};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;
use workflow_core::{
    Attempt, Command, CoordinatorRef, ExecutionPlan, GraphV2, RunEvent, Scheduler,
};
use workflow_core::{
    ExecutionPolicy,
    scheduler::{Approval, WriteIntent, authorize},
};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Repair {
    pub parent: Uuid,
    pub node: Uuid,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Gate {
    pub node: String,
    pub policy: ExecutionPolicy,
    pub intent: WriteIntent,
    #[serde(default)]
    pub preview: Option<Uuid>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ComfyPrompt {
    #[serde(default)]
    pub awaiting_id: bool,
    pub endpoint: Uuid,
    pub id: Uuid,
    pub progress: Option<(u64, u64)>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Supervision {
    pub sequence: u64,
    pub paused: bool,
    pub uncertain: bool,
    pub waiting: Vec<Gate>,
    #[serde(default)]
    pub prompts: Vec<ComfyPrompt>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Decision {
    Start(Uuid),
    Approve(WriteIntent),
    Reject(Uuid),
    Pause,
    Resume,
}

async fn step_intent(
    connection: &mut SqliteConnection,
    graph: &GraphV2,
    attempt: &Attempt,
) -> Result<WriteIntent> {
    let node = graph
        .nodes
        .iter()
        .find(|node| node.id == attempt.node)
        .ok_or(StoreError::Denied)?;
    if node.node_type == "aws-deploy" {
        ensure!(
            attempt.inputs.is_empty() && attempt.flow_inputs.len() == 1,
            StoreError::Denied
        );
        let (source, report) = attempt
            .flow_inputs
            .first_key_value()
            .ok_or(StoreError::Denied)?;
        ensure!(
            graph
                .nodes
                .iter()
                .any(|node| node.id == *source && node.node_type == "dev-tests"),
            StoreError::Denied
        );
        let (preview, digest) = sqlx::query_as::<_, (String, Vec<u8>)>(
            "SELECT preview,digest FROM dev_reports WHERE artifact=?",
        )
        .bind(report.id)
        .fetch_one(connection)
        .await?;
        let endpoint = node.configuration["endpoint"]
            .as_str()
            .ok_or(StoreError::Denied)?;
        return Ok(WriteIntent {
            profile: graph.profile,
            revision: graph.revision,
            attempt: attempt.id,
            target: format!("{preview}\nAdapter {endpoint} · report {}", report.id),
            digest: digest.try_into().map_err(|_| StoreError::Denied)?,
        });
    }
    if node.node_type == "publish" {
        ensure!(attempt.flow_inputs.len() == 1, StoreError::Denied);
        let (source, video) = attempt
            .flow_inputs
            .first_key_value()
            .ok_or(StoreError::Denied)?;
        ensure!(
            attempt.inputs.is_empty()
                && graph
                    .nodes
                    .iter()
                    .any(|node| node.id == *source && node.node_type == "render"),
            StoreError::Denied
        );
        let digest =
            sqlx::query_scalar::<_, Vec<u8>>("SELECT digest FROM renders WHERE artifact=?")
                .bind(video.id)
                .fetch_one(connection)
                .await?
                .try_into()
                .map_err(|_| StoreError::Denied)?;
        return Ok(WriteIntent {
            profile: graph.profile,
            revision: graph.revision,
            attempt: attempt.id,
            target: format!(
                "YouTube simulation / {} / {}",
                node.configuration["endpoint"]
                    .as_str()
                    .ok_or(StoreError::Denied)?,
                video.id
            ),
            digest,
        });
    }
    Ok(WriteIntent {
        profile: graph.profile,
        revision: graph.revision,
        attempt: attempt.id,
        target: format!("{} / {} / {}", graph.id, node.node_type, node.id),
        digest: Sha256::digest(serde_json::to_vec(&(node, attempt))?).into(),
    })
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum StoreError {
    #[error("Launch key or event sequence conflict")]
    Conflict,
    #[error("Attempt no longer owns the lease")]
    Stale,
    #[error("Run is closed")]
    Closed,
    #[error("Operation requires the appropriate lease recovery path")]
    Denied,
}

#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
    now: fn() -> i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Write,
    Idempotent,
}

const MAX_ATTEMPTS: u32 = 3;

impl Store {
    pub fn credentials(&self) -> crate::credentials::Store {
        crate::credentials::Store::new(self.pool.clone(), crate::credentials::SecretStore::Keyring)
    }

    pub(crate) fn pool(&self) -> SqlitePool {
        self.pool.clone()
    }

    pub async fn open(path: &Path) -> Result<Self> {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(path)
                    .create_if_missing(true),
            )
            .await?;
        sqlx::raw_sql(
            "
CREATE TABLE IF NOT EXISTS runs (
 run BLOB PRIMARY KEY, launch_key BLOB UNIQUE NOT NULL, graph TEXT NOT NULL, digest TEXT NOT NULL,
 capacity INTEGER NOT NULL, sequence INTEGER NOT NULL DEFAULT 0, snapshot TEXT NOT NULL,
 paused INTEGER NOT NULL DEFAULT 0, closed INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS repairs (
 run BLOB PRIMARY KEY REFERENCES runs(run), repair TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS comfy_prompts (
 run BLOB NOT NULL REFERENCES runs(run), client BLOB NOT NULL, prompt TEXT NOT NULL,
 PRIMARY KEY(run, client)
);
CREATE TABLE IF NOT EXISTS dev_reports (
 artifact BLOB PRIMARY KEY, preview TEXT NOT NULL, digest BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS renders (
 artifact BLOB PRIMARY KEY, digest BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS approvals (
 attempt BLOB PRIMARY KEY, run BLOB NOT NULL REFERENCES runs(run), grant_json TEXT NOT NULL, consumed INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS events (
 run BLOB NOT NULL REFERENCES runs(run), sequence INTEGER NOT NULL, event TEXT NOT NULL,
 commands TEXT NOT NULL, PRIMARY KEY(run, sequence)
);
CREATE TABLE IF NOT EXISTS attempts (
 id BLOB PRIMARY KEY, run BLOB NOT NULL REFERENCES runs(run), attempt TEXT NOT NULL,
 state TEXT NOT NULL, expires INTEGER, idempotent INTEGER
);
CREATE TABLE IF NOT EXISTS canceled_launches (launch_key BLOB PRIMARY KEY);
CREATE TABLE IF NOT EXISTS remote_failures (
 id BLOB PRIMARY KEY REFERENCES attempts(id), reason TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS remote_leases (
 id BLOB PRIMARY KEY REFERENCES attempts(id), worker BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS attempt_states ON attempts(state,run);
",
        )
        .execute(&pool)
        .await?;
        sqlx::query(crate::credentials::SCHEMA)
            .execute(&pool)
            .await?;
        sqlx::query(crate::static_data::SCHEMA)
            .execute(&pool)
            .await?;
        Ok(Self {
            pool,
            now: || {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(i64::MAX, |elapsed| {
                        i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
                    })
            },
        })
    }

    pub async fn submit(
        &self,
        key: Uuid,
        plan: ExecutionPlan,
        owner: CoordinatorRef,
        digest: &str,
        capacity: usize,
    ) -> Result<Uuid> {
        self.create_run(key, plan, owner, digest, capacity, None)
            .await
    }

    pub async fn submit_repair(
        &self,
        key: Uuid,
        plan: ExecutionPlan,
        digest: &str,
        repair: Repair,
    ) -> Result<Uuid> {
        self.create_run(key, plan, CoordinatorRef::Local, digest, 1, Some(repair))
            .await
    }

    async fn create_run(
        &self,
        key: Uuid,
        plan: ExecutionPlan,
        owner: CoordinatorRef,
        digest: &str,
        capacity: usize,
        repair: Option<Repair>,
    ) -> Result<Uuid> {
        ensure!(
            plan.graph.coordinator == owner && !key.is_nil() && !digest.is_empty() && capacity > 0,
            StoreError::Conflict
        );
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if let Some((run, graph, stored_digest)) =
            sqlx::query_as::<_, (Uuid, Json<GraphV2>, String)>(
                "SELECT run,graph,digest FROM runs WHERE launch_key=?",
            )
            .bind(key)
            .fetch_optional(&mut *transaction)
            .await?
        {
            ensure!(
                graph.0 == plan.graph && stored_digest == digest,
                StoreError::Conflict
            );
            let saved =
                sqlx::query_scalar::<_, Json<Repair>>("SELECT repair FROM repairs WHERE run=?")
                    .bind(run)
                    .fetch_optional(&mut *transaction)
                    .await?;
            ensure!(saved.map(|saved| saved.0) == repair, StoreError::Conflict);
            transaction.commit().await?;
            return Ok(run);
        }
        ensure!(
            !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM canceled_launches WHERE launch_key=?)"
            )
            .bind(key)
            .fetch_one(&mut *transaction)
            .await?,
            StoreError::Conflict
        );
        let run = Uuid::new_v4();
        let graph = serde_json::to_string(&plan.graph)?;
        let scheduler = if let Some(repair) = repair {
            let (Json(mut original), Json(checkpoint)) = sqlx::query_as::<
                _,
                (Json<GraphV2>, Json<Scheduler>),
            >(
                "SELECT graph,snapshot FROM runs WHERE run=? AND closed AND digest=? AND NOT EXISTS
                (SELECT 1 FROM attempts WHERE run=? AND state IN ('leased','uncertain'))",
            )
            .bind(repair.parent)
            .bind(digest)
            .bind(repair.parent)
            .fetch_optional(&mut *transaction)
            .await?
            .ok_or(StoreError::Denied)?;
            ensure!(
                plan.graph.revision > original.revision,
                StoreError::Conflict
            );
            original.revision = plan.graph.revision;
            let selected = repair.node.to_string();
            let new_node = plan
                .graph
                .nodes
                .iter()
                .find(|node| node.id == selected)
                .ok_or(StoreError::Denied)?;
            let previous = original
                .nodes
                .iter_mut()
                .find(|node| node.id == selected)
                .ok_or(StoreError::Denied)?;
            previous.configuration = new_node.configuration.clone();
            previous.label = new_node.label.clone();
            ensure!(original == plan.graph, StoreError::Conflict);
            checkpoint.fork(run, plan, &[repair.node])?
        } else {
            Scheduler::new(run, plan)?
        };
        sqlx::query(
            "INSERT INTO runs(run,launch_key,graph,digest,capacity,snapshot) VALUES(?,?,?,?,?,?)",
        )
        .bind(run)
        .bind(key)
        .bind(graph)
        .bind(digest)
        .bind(i64::try_from(capacity)?)
        .bind(Json(scheduler))
        .execute(&mut *transaction)
        .await?;
        if let Some(repair) = repair {
            sqlx::query("INSERT INTO repairs(run,repair) VALUES(?,?)")
                .bind(run)
                .bind(Json(repair))
                .execute(&mut *transaction)
                .await?;
        }
        Self::advance(&mut transaction, run, 0, RunEvent::Start).await?;
        transaction.commit().await?;
        Ok(run)
    }

    /// Accept only an independently verified outcome for a write that lost its lease.
    pub async fn reconcile(
        &self,
        run: Uuid,
        sequence: u64,
        event: RunEvent,
    ) -> Result<Vec<Command>> {
        let attempt = match event {
            RunEvent::Succeeded { attempt, .. } | RunEvent::Failed(attempt) => attempt,
            _ => return Err(StoreError::Denied.into()),
        };
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let uncertain = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM attempts WHERE run=? AND id=? AND state='uncertain')",
        )
        .bind(run)
        .bind(attempt)
        .fetch_one(&mut *transaction)
        .await?;
        ensure!(uncertain, StoreError::Stale);
        let commands =
            Self::advance(&mut transaction, run, i64::try_from(sequence)?, event).await?;
        transaction.commit().await?;
        Ok(commands)
    }

    #[cfg(unix)]
    pub(crate) async fn graph(&self, run: Uuid) -> Result<GraphV2> {
        Ok(
            sqlx::query_scalar::<_, Json<GraphV2>>("SELECT graph FROM runs WHERE run=?")
                .bind(run)
                .fetch_one(&self.pool)
                .await?
                .0,
        )
    }

    #[cfg(unix)]
    pub(crate) async fn sequence(&self, run: Uuid) -> Result<u64> {
        let sequence = sqlx::query_scalar::<_, i64>("SELECT sequence FROM runs WHERE run=?")
            .bind(run)
            .fetch_one(&self.pool)
            .await?;
        Ok(sequence.try_into()?)
    }

    #[cfg(unix)]
    pub(crate) async fn resolve_launch(
        &self,
        key: Uuid,
        graph: &GraphV2,
        digest: &str,
        cancel: bool,
    ) -> Result<Option<Uuid>> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let existing = sqlx::query_as::<_, (Uuid, Json<GraphV2>, String)>(
            "SELECT run,graph,digest FROM runs WHERE launch_key=?",
        )
        .bind(key)
        .fetch_optional(&mut *transaction)
        .await?;
        if let Some((run, stored, previous)) = existing {
            ensure!(
                &stored.0 == graph && previous == digest,
                StoreError::Conflict
            );
            transaction.commit().await?;
            return Ok(Some(run));
        }
        if cancel {
            sqlx::query("INSERT OR IGNORE INTO canceled_launches(launch_key) VALUES(?)")
                .bind(key)
                .execute(&mut *transaction)
                .await?;
        } else {
            ensure!(
                !sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM canceled_launches WHERE launch_key=?)"
                )
                .bind(key)
                .fetch_one(&mut *transaction)
                .await?,
                StoreError::Conflict
            );
        }
        transaction.commit().await?;
        Ok(None)
    }

    #[cfg(unix)]
    pub(crate) async fn queued_runs(&self) -> Result<Vec<(Uuid, Uuid, String)>> {
        Ok(sqlx::query_as(
            "SELECT run,launch_key,digest FROM runs WHERE NOT paused AND NOT closed
             AND EXISTS (SELECT 1 FROM attempts WHERE attempts.run=runs.run AND state='pending')
             ORDER BY rowid",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn run_for(&self, attempt: Uuid) -> Result<Uuid> {
        Ok(sqlx::query_scalar("SELECT run FROM attempts WHERE id=?")
            .bind(attempt)
            .fetch_one(&self.pool)
            .await?)
    }

    pub async fn commands(&self, run: Uuid, sequence: u64) -> Result<Vec<Command>> {
        let Json(commands) = sqlx::query_scalar::<_, Json<Vec<Command>>>(
            "SELECT commands FROM events WHERE run=? AND sequence=?",
        )
        .bind(run)
        .bind(i64::try_from(sequence)?)
        .fetch_one(&self.pool)
        .await?;
        Ok(commands)
    }

    #[cfg(unix)]
    pub(crate) async fn owns_run(&self, profile: Uuid, run: Uuid) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM runs WHERE run=? AND json_extract(graph,'$.profile')=?)",
        )
        .bind(run)
        .bind(profile.to_string())
        .fetch_one(&self.pool)
        .await?)
    }

    pub async fn events(&self, run: Uuid, after: u64) -> Result<Vec<(u64, RunEvent)>> {
        self.event_page(run, after, -1).await
    }

    pub(crate) async fn event_page(
        &self,
        run: Uuid,
        after: u64,
        limit: i64,
    ) -> Result<Vec<(u64, RunEvent)>> {
        let rows = sqlx::query_as::<_, (i64, Json<RunEvent>)>(
            "SELECT sequence,event FROM events WHERE run=? AND sequence>? ORDER BY sequence LIMIT ?",
        )
        .bind(run)
        .bind(i64::try_from(after)?)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|(sequence, event)| Ok((u64::try_from(sequence)?, event.0)))
            .collect()
    }

    #[cfg(unix)]
    pub(crate) async fn activity(&self, run: Uuid) -> Result<Vec<(Uuid, String, bool)>> {
        Ok(sqlx::query_as(
            "SELECT id,json_extract(attempt,'$.node'),state='leased' FROM attempts
            WHERE run=? AND state IN ('leased','finished') ORDER BY rowid",
        )
        .bind(run)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn pending(&self, run: Uuid) -> Result<Vec<Attempt>> {
        self.attempts(run, "pending").await
    }

    pub async fn uncertain(&self, run: Uuid) -> Result<Vec<Attempt>> {
        self.attempts(run, "uncertain").await
    }

    async fn attempts(&self, run: Uuid, state: &str) -> Result<Vec<Attempt>> {
        let rows = sqlx::query_scalar::<_, Json<Attempt>>(
            "SELECT attempt FROM attempts JOIN runs USING(run)
             WHERE run=? AND state=? AND (state!='pending' OR (NOT paused AND NOT closed))
             ORDER BY attempts.rowid",
        )
        .bind(run)
        .bind(state)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|attempt| attempt.0).collect())
    }

    /// Commit this lease before contacting the worker. An attempt can be claimed only once.
    pub async fn claim(
        &self,
        run: Uuid,
        attempt: Uuid,
        effect: Effect,
        expires_unix_ms: i64,
    ) -> Result<()> {
        self.claim_reserved(run, attempt, effect, expires_unix_ms, None)
            .await
    }

    pub(crate) async fn claim_reserved(
        &self,
        run: Uuid,
        attempt: Uuid,
        effect: Effect,
        expires_unix_ms: i64,
        reservation: Option<(Uuid, u16, u16)>,
    ) -> Result<()> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        ensure!(expires_unix_ms > (self.now)(), StoreError::Stale);
        let (Json(graph), Json(active)) = sqlx::query_as::<_, (Json<GraphV2>, Json<Attempt>)>(
            "SELECT graph,attempt FROM runs JOIN attempts USING(run)
             WHERE run=? AND id=? AND state='pending'",
        )
        .bind(run)
        .bind(attempt)
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or(StoreError::Stale)?;
        if graph
            .nodes
            .iter()
            .any(|node| node.id == active.node && node.policy == ExecutionPolicy::Approval)
        {
            let Json(grant) = sqlx::query_scalar::<_, Json<Approval>>(
                "UPDATE approvals SET consumed=1 WHERE run=? AND attempt=? AND consumed=0
                 RETURNING grant_json",
            )
            .bind(run)
            .bind(attempt)
            .fetch_optional(&mut *transaction)
            .await?
            .ok_or(StoreError::Denied)?;
            authorize(
                &grant,
                &step_intent(&mut transaction, &graph, &active).await?,
            )?;
        }
        if let Some((worker, slots, concurrency)) = reservation {
            let (total, assigned) = sqlx::query_as::<_, (i64, i64)>(
                "SELECT COUNT(*), COUNT(CASE WHEN worker=? THEN 1 END)
                 FROM remote_leases JOIN attempts USING(id) WHERE state='leased'",
            )
            .bind(worker)
            .fetch_one(&mut *transaction)
            .await?;
            ensure!(
                total < i64::from(concurrency) && assigned < i64::from(slots),
                StoreError::Conflict
            );
            sqlx::query("INSERT INTO remote_leases(id,worker) VALUES(?,?)")
                .bind(attempt)
                .bind(worker)
                .execute(&mut *transaction)
                .await?;
        }
        let result = sqlx::query(
            "UPDATE attempts SET state='leased', expires=?, idempotent=?
             WHERE run=? AND id=? AND state='pending'
             AND run IN (SELECT run FROM runs WHERE NOT paused AND NOT closed)",
        )
        .bind(expires_unix_ms)
        .bind(effect == Effect::Idempotent)
        .bind(run)
        .bind(attempt)
        .execute(&mut *transaction)
        .await?;
        ensure!(result.rows_affected() == 1, StoreError::Stale);
        transaction.commit().await?;
        Ok(())
    }

    #[cfg(unix)]
    pub(crate) async fn record_render(&self, artifact: Uuid, digest: [u8; 32]) -> Result<()> {
        sqlx::query("INSERT INTO renders(artifact,digest) VALUES(?,?)")
            .bind(artifact)
            .bind(digest.as_slice())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    #[cfg(unix)]
    pub(crate) async fn record_tests(
        &self,
        artifact: Uuid,
        preview: &str,
        digest: [u8; 32],
    ) -> Result<()> {
        sqlx::query("INSERT INTO dev_reports(artifact,preview,digest) VALUES(?,?,?)")
            .bind(artifact)
            .bind(preview)
            .bind(digest.as_slice())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    #[cfg(unix)]
    pub(crate) async fn approval(&self, run: Uuid, attempt: Uuid) -> Result<Approval> {
        let Json(approval) = sqlx::query_scalar::<_, Json<Approval>>(
            "SELECT grant_json FROM approvals WHERE run=? AND attempt=? AND consumed=0",
        )
        .bind(run)
        .bind(attempt)
        .fetch_one(&self.pool)
        .await?;
        Ok(approval)
    }

    #[cfg(unix)]
    pub(crate) async fn authorize_video(
        &self,
        run: Uuid,
        attempt: &Attempt,
        digest: [u8; 32],
    ) -> Result<()> {
        let graph = self.graph(run).await?;
        let approval = self.approval(run, attempt.id).await?;
        let mut intent = step_intent(&mut *self.pool.acquire().await?, &graph, attempt).await?;
        intent.digest = digest;
        authorize(&approval, &intent)
    }

    #[cfg(unix)]
    pub(crate) async fn track_prompt(
        &self,
        run: Uuid,
        client: Uuid,
        prompt: Option<&ComfyPrompt>,
    ) -> Result<()> {
        if let Some(prompt) = prompt {
            sqlx::query("INSERT INTO comfy_prompts(run,client,prompt) VALUES(?,?,?) ON CONFLICT(run,client) DO UPDATE SET prompt=excluded.prompt")
                .bind(run).bind(client).bind(Json(prompt)).execute(&self.pool).await?;
        } else {
            sqlx::query("DELETE FROM comfy_prompts WHERE run=? AND client=?")
                .bind(run)
                .bind(client)
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    pub async fn supervision(&self, run: Uuid) -> Result<Supervision> {
        let (sequence, paused, closed, uncertain, Json(graph), Json(snapshot)) =
            sqlx::query_as::<_, (i64, bool, bool, bool, Json<GraphV2>, Json<Scheduler>)>(
                "SELECT sequence,paused,closed,
                EXISTS(SELECT 1 FROM attempts WHERE attempts.run=runs.run AND state='uncertain'),
                graph,snapshot FROM runs WHERE run=?",
            )
            .bind(run)
            .fetch_one(&self.pool)
            .await?;
        let mut waiting = Vec::new();
        for (attempt, policy) in snapshot.waiting().filter(|_| !closed) {
            waiting.push(Gate {
                node: attempt.node.clone(),
                policy,
                intent: step_intent(&mut *self.pool.acquire().await?, &graph, attempt).await?,
                preview: graph
                    .nodes
                    .iter()
                    .find(|node| node.id == attempt.node && node.node_type == "publish")
                    .and_then(|_| attempt.flow_inputs.values().next())
                    .map(|output| output.id),
            });
        }
        let prompts = sqlx::query_scalar::<_, Json<ComfyPrompt>>(
            "SELECT prompt FROM comfy_prompts WHERE run=? ORDER BY client",
        )
        .bind(run)
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(|Json(prompt)| prompt)
        .collect();
        Ok(Supervision {
            prompts,
            sequence: u64::try_from(sequence)?,
            paused,
            uncertain,
            waiting,
        })
    }

    pub async fn control(&self, run: Uuid, sequence: u64, decision: Decision) -> Result<()> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let event = match decision {
            Decision::Pause => RunEvent::Pause,
            Decision::Resume => RunEvent::Resume,
            Decision::Start(id) => RunEvent::StartNode(id),
            Decision::Reject(id) => RunEvent::Reject(id),
            Decision::Approve(intent) => {
                let (Json(graph), Json(snapshot)) =
                    sqlx::query_as::<_, (Json<GraphV2>, Json<Scheduler>)>(
                        "SELECT graph,snapshot FROM runs WHERE run=?",
                    )
                    .bind(run)
                    .fetch_one(&mut *transaction)
                    .await?;
                let (attempt, _) = snapshot
                    .waiting()
                    .find(|(attempt, policy)| {
                        attempt.id == intent.attempt && *policy == ExecutionPolicy::Approval
                    })
                    .ok_or(StoreError::Denied)?;
                let grant = Approval {
                    intent,
                    revoked: false,
                };
                authorize(
                    &grant,
                    &step_intent(&mut transaction, &graph, attempt).await?,
                )?;
                sqlx::query("INSERT INTO approvals(run,attempt,grant_json) VALUES(?,?,?)")
                    .bind(run)
                    .bind(attempt.id)
                    .bind(Json(grant))
                    .execute(&mut *transaction)
                    .await?;
                RunEvent::Approve(attempt.id)
            }
        };
        Self::advance(&mut transaction, run, i64::try_from(sequence)?, event).await?;
        transaction.commit().await?;
        Ok(())
    }

    pub async fn apply(
        &self,
        run: Uuid,
        expected_sequence: u64,
        event: RunEvent,
    ) -> Result<Vec<Command>> {
        self.apply_event(run, expected_sequence, event, None).await
    }

    #[cfg(unix)]
    pub(crate) async fn failure(
        &self,
        run: Uuid,
    ) -> Result<Option<(String, crate::worker::WorkerError)>> {
        use crate::worker::WorkerError;
        let row = sqlx::query_as::<_, (String, Json<WorkerError>)>(
            "SELECT json_extract(attempt,'$.node'),reason
             FROM attempts JOIN remote_failures USING(id)
             WHERE run=? ORDER BY remote_failures.rowid DESC LIMIT 1",
        )
        .bind(run)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(node, reason)| (node, reason.0)))
    }

    #[cfg(unix)]
    pub(crate) async fn apply_with_failure(
        &self,
        run: Uuid,
        expected_sequence: u64,
        event: RunEvent,
        reason: Option<crate::worker::WorkerError>,
    ) -> Result<Vec<Command>> {
        self.apply_event(
            run,
            expected_sequence,
            event,
            reason
                .map(|reason| serde_json::to_string(&reason))
                .transpose()?,
        )
        .await
    }

    async fn apply_event(
        &self,
        run: Uuid,
        expected_sequence: u64,
        event: RunEvent,
        reason: Option<String>,
    ) -> Result<Vec<Command>> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        match event {
            RunEvent::Retry(_) | RunEvent::Approve(_) => return Err(StoreError::Denied.into()),
            RunEvent::Succeeded { attempt, .. }
            | RunEvent::Failed(attempt)
            | RunEvent::Turn { attempt, .. } => {
                let valid = sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM attempts
                     WHERE run=? AND id=? AND state='leased' AND expires>?)",
                )
                .bind(run)
                .bind(attempt)
                .bind((self.now)())
                .fetch_one(&mut *transaction)
                .await?;
                ensure!(valid, StoreError::Stale);
            }
            _ => {}
        }
        if let Some(reason) = reason {
            let RunEvent::Failed(attempt) = event else {
                return Err(StoreError::Denied.into());
            };
            sqlx::query("INSERT INTO remote_failures(id,reason) VALUES(?,?)")
                .bind(attempt)
                .bind(reason)
                .execute(&mut *transaction)
                .await?;
        }
        let commands = Self::advance(
            &mut transaction,
            run,
            i64::try_from(expected_sequence)?,
            event,
        )
        .await?;
        transaction.commit().await?;
        Ok(commands)
    }

    async fn advance(
        connection: &mut SqliteConnection,
        run: Uuid,
        expected: i64,
        event: RunEvent,
    ) -> Result<Vec<Command>> {
        let (sequence, Json(mut scheduler), capacity, paused, closed) =
            sqlx::query_as::<_, (i64, Json<Scheduler>, i64, bool, bool)>(
                "SELECT sequence,snapshot,capacity,paused,closed FROM runs WHERE run=?",
            )
            .bind(run)
            .fetch_one(&mut *connection)
            .await?;
        ensure!(sequence == expected, StoreError::Conflict);
        ensure!(!closed, StoreError::Closed);
        let sequence = sequence.checked_add(1).context("Sequence overflow")?;
        let commands = scheduler.advance(event.clone(), usize::try_from(capacity)?)?;
        let paused = match event {
            RunEvent::Pause => true,
            RunEvent::Resume => false,
            _ => paused,
        };
        if let RunEvent::Retry(id)
        | RunEvent::Failed(id)
        | RunEvent::Succeeded { attempt: id, .. } = event
        {
            sqlx::query("UPDATE attempts SET state='finished' WHERE id=? AND run=?")
                .bind(id)
                .bind(run)
                .execute(&mut *connection)
                .await?;
        }
        let mut closed = false;
        for command in &commands {
            match command {
                Command::Dispatch(attempt) => {
                    sqlx::query(
                        "INSERT INTO attempts(id,run,attempt,state) VALUES(?,?,?,'pending')",
                    )
                    .bind(attempt.id)
                    .bind(run)
                    .bind(Json(attempt))
                    .execute(&mut *connection)
                    .await?;
                }
                Command::Cancel(id) => {
                    sqlx::query(
                        "UPDATE attempts SET state=CASE
                         WHEN state='leased' THEN 'uncertain' ELSE 'canceled' END
                         WHERE id=? AND run=? AND state IN ('pending','leased')",
                    )
                    .bind(id)
                    .bind(run)
                    .execute(&mut *connection)
                    .await?;
                }
                Command::Finish(_) => closed = true,
                _ => {}
            }
        }
        if closed {
            sqlx::query(
                "UPDATE approvals SET grant_json=json_set(grant_json,'$.revoked',json('true'))
                 WHERE run=? AND consumed=0",
            )
            .bind(run)
            .execute(&mut *connection)
            .await?;
        }
        sqlx::query("INSERT INTO events(run,sequence,event,commands) VALUES(?,?,?,?)")
            .bind(run)
            .bind(sequence)
            .bind(Json(event))
            .bind(Json(&commands))
            .execute(&mut *connection)
            .await?;
        sqlx::query("UPDATE runs SET sequence=?,snapshot=?,paused=?,closed=? WHERE run=?")
            .bind(sequence)
            .bind(Json(scheduler))
            .bind(paused)
            .bind(closed)
            .bind(run)
            .execute(&mut *connection)
            .await?;
        Ok(commands)
    }

    /// Call on coordinator restart, after stopping dispatch. Claimed writes may already have executed.
    pub async fn recover(&self) -> Result<Vec<Uuid>> {
        self.sweep(true).await
    }

    pub async fn expire_leases(&self) -> Result<Vec<Uuid>> {
        self.sweep(false).await
    }

    async fn sweep(&self, restart: bool) -> Result<Vec<Uuid>> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let now = (self.now)();
        sqlx::query(
            "UPDATE attempts SET state='uncertain'
             WHERE state='leased' AND NOT idempotent AND (? OR expires<=?)",
        )
        .bind(restart)
        .bind(now)
        .execute(&mut *transaction)
        .await?;
        let expired = sqlx::query_as::<_, (Uuid, Json<Attempt>, i64)>(
            "SELECT run,attempt,expires FROM attempts
             WHERE state='leased' AND idempotent AND expires<=? ORDER BY rowid",
        )
        .bind(now)
        .fetch_all(&mut *transaction)
        .await?;
        for (run, Json(attempt), expires) in expired {
            let event = if attempt.number >= MAX_ATTEMPTS {
                RunEvent::Failed(attempt.id)
            } else if now.saturating_sub(expires) >= 1000 * i64::from(attempt.number) {
                RunEvent::Retry(attempt.id)
            } else {
                continue;
            };
            if let Some(sequence) =
                sqlx::query_scalar::<_, i64>("SELECT sequence FROM runs WHERE run=? AND NOT closed")
                    .bind(run)
                    .fetch_optional(&mut *transaction)
                    .await?
            {
                Self::advance(&mut transaction, run, sequence, event).await?;
            }
        }
        let ready = sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM attempts JOIN runs USING(run)
             WHERE state='pending' AND NOT paused AND NOT closed ORDER BY attempts.rowid",
        )
        .fetch_all(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(ready)
    }
}

#[cfg(feature = "test-support")]
pub async fn expire_test_write(path: &Path, run: Uuid, attempt: Uuid) -> Result<()> {
    let mut store = Store::open(path).await?;
    store.claim(run, attempt, Effect::Write, i64::MAX).await?;
    store.now = || i64::MAX;
    store.expire_leases().await?;
    Ok(())
}

#[cfg(test)]
mod recover_attempts {
    use super::*;
    use workflow_core::{Catalog, RunStatus, WorkflowGraph, validate};

    fn plan() -> Result<ExecutionPlan> {
        let mut graph = WorkflowGraph::template_agents_skill_loop().to_v2(Uuid::new_v4())?;
        graph.nodes.truncate(2);
        graph.edges.truncate(1);
        validate(&graph, &Catalog::default())
    }

    async fn start(store: &Store) -> Result<Uuid> {
        store
            .submit(Uuid::new_v4(), plan()?, CoordinatorRef::Local, "digest", 1)
            .await
    }
    fn success(attempt: Uuid) -> RunEvent {
        RunEvent::Succeeded {
            attempt,
            condition: None,
            outputs: vec![],
            error: false,
        }
    }

    #[tokio::test]
    async fn approval_revision_durable_gate_and_repair() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("db");
        let store = Store::open(&path).await?;
        let mut plan = plan()?;
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        plan.graph.nodes.first_mut().context("first")?.id = first.to_string();
        plan.graph.nodes.first_mut().context("first")?.policy = ExecutionPolicy::Approval;
        plan.graph.nodes.last_mut().context("last")?.id = second.to_string();
        let edge = plan.graph.edges.first_mut().context("edge")?;
        edge.from.node = first.to_string();
        edge.to.node = second.to_string();
        let plan = validate(&plan.graph, &Catalog::default())?;
        let run = store
            .submit(
                Uuid::new_v4(),
                plan.clone(),
                CoordinatorRef::Local,
                "digest",
                1,
            )
            .await?;
        let state = store.supervision(run).await?;
        let intent = state.waiting.first().context("wait")?.intent.clone();
        let id = intent.attempt;
        assert!(store.apply(run, 1, RunEvent::Approve(id)).await.is_err());
        let mut stale = intent.clone();
        stale.target.push('x');
        assert!(
            store
                .control(run, 1, Decision::Approve(stale))
                .await
                .is_err()
        );
        store
            .control(run, 1, Decision::Approve(intent.clone()))
            .await?;
        drop(store);
        let store = Store::open(&path).await?;
        assert!(
            store
                .control(run, 2, Decision::Approve(intent))
                .await
                .is_err()
        );
        store.claim(run, id, Effect::Write, i64::MAX).await?;
        assert!(store.claim(run, id, Effect::Write, i64::MAX).await.is_err());
        store.apply(run, 2, success(id)).await?;
        store.apply(run, 3, RunEvent::Cancel).await?;
        let mut revised = plan.clone();
        revised.graph.revision += 1;
        let repair = Repair {
            parent: run,
            node: second,
        };
        let key = Uuid::new_v4();
        let child = store
            .submit_repair(key, revised.clone(), "digest", repair)
            .await?;
        assert_eq!(
            child,
            store
                .submit_repair(key, revised.clone(), "digest", repair)
                .await?
        );
        assert_eq!(
            store.pending(child).await?.first().context("retry")?.node,
            second.to_string()
        );
        assert_eq!(store.graph(run).await?, plan.graph);
        revised
            .graph
            .nodes
            .first_mut()
            .context("source")?
            .configuration = serde_json::Value::Null;
        assert!(
            store
                .submit_repair(Uuid::new_v4(), revised, "digest", repair)
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn resume_pending_but_never_replay_ambiguous_write() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("db");
        let store = Store::open(&path).await?;
        let run = start(&store).await?;
        drop(store);
        let store = Store::open(&path).await?;
        let ready = store.recover().await?;
        assert_eq!(ready.len(), 1);
        let attempt = ready.first().copied().context("no ready attempt")?;
        store.claim(run, attempt, Effect::Write, i64::MAX).await?;
        assert!(
            store
                .claim(run, attempt, Effect::Write, i64::MAX)
                .await
                .is_err()
        );
        drop(store);
        let store = Store::open(&path).await?;
        assert!(store.recover().await?.is_empty());
        assert!(store.pending(run).await?.is_empty());
        assert!(store.supervision(run).await?.uncertain);
        assert_eq!(
            store.uncertain(run).await?.first().map(|item| item.id),
            Some(attempt)
        );
        assert!(store.apply(run, 1, RunEvent::Retry(attempt)).await.is_err());
        assert!(store.apply(run, 1, success(attempt)).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn cancellation_fences_late_completion_and_replay_is_ordered() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("db");
        let store = Store::open(&path).await?;
        let run = start(&store).await?;
        let attempt = store
            .pending(run)
            .await?
            .first()
            .context("no ready attempt")?
            .id;
        store.apply(run, 1, RunEvent::Pause).await?;
        assert!(
            store
                .claim(run, attempt, Effect::Write, i64::MAX)
                .await
                .is_err()
        );
        assert!(store.apply(run, 1, RunEvent::Cancel).await.is_err());
        store.apply(run, 2, RunEvent::Resume).await?;
        store.claim(run, attempt, Effect::Write, i64::MAX).await?;
        assert!(
            store
                .apply(run, 3, RunEvent::Cancel)
                .await?
                .contains(&Command::Finish(RunStatus::Canceled))
        );
        drop(store);
        let store = Store::open(&path).await?;
        assert!(store.apply(run, 4, success(attempt)).await.is_err());
        assert_eq!(
            store.events(run, 2).await?,
            vec![(3, RunEvent::Resume), (4, RunEvent::Cancel)]
        );
        assert!(store.recover().await?.is_empty());
        assert_eq!(store.uncertain(run).await?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn duplicate_submission_pins_graph_and_digest() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = Store::open(&root.path().join("db")).await?;
        let key = Uuid::new_v4();
        let plan = plan()?;
        let submit = |plan, digest| store.submit(key, plan, CoordinatorRef::Local, digest, 1);
        let run = submit(plan.clone(), "abc").await?;
        assert_eq!(submit(plan.clone(), "abc").await?, run);
        assert!(submit(plan.clone(), "different").await.is_err());
        let mut changed = plan;
        changed.graph.revision += 1;
        assert!(submit(changed, "abc").await.is_err());
        assert_eq!(store.events(run, 0).await?, vec![(1, RunEvent::Start)]);
        Ok(())
    }

    #[tokio::test]
    async fn expired_idempotent_attempts_back_off_and_stop() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("db");
        let mut store = Store::open(&path).await?;
        store.now = || 0;
        let run = start(&store).await?;
        let first = store
            .pending(run)
            .await?
            .first()
            .context("missing first")?
            .id;
        assert!(store.apply(run, 1, success(first)).await.is_err());
        store.claim(run, first, Effect::Idempotent, 10).await?;
        drop(store);
        let mut store = Store::open(&path).await?;
        store.now = || 10;
        assert!(store.apply(run, 1, success(first)).await.is_err());
        assert!(store.recover().await?.is_empty());
        store.now = || 1010;
        let second = store
            .recover()
            .await?
            .first()
            .copied()
            .context("missing second")?;
        assert_ne!(first, second);
        assert!(store.apply(run, 2, success(first)).await.is_err());
        store.claim(run, second, Effect::Idempotent, 1020).await?;
        store.now = || 3019;
        assert!(store.recover().await?.is_empty());
        store.now = || 3020;
        let third = store
            .recover()
            .await?
            .first()
            .copied()
            .context("missing third")?;
        store.claim(run, third, Effect::Idempotent, 3030).await?;
        store.now = || 99999;
        assert!(store.recover().await?.is_empty());
        assert_eq!(
            store.events(run, 3).await?,
            vec![(4, RunEvent::Failed(third))]
        );
        Ok(())
    }

    #[tokio::test]
    async fn live_lease_can_finish_then_expired_write_needs_reconciliation() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(&root.path().join("db")).await?;
        store.now = || 10;
        let run = start(&store).await?;
        let first = store.pending(run).await?.first().context("first")?.id;
        store.claim(run, first, Effect::Write, 20).await?;
        store.expire_leases().await?;
        assert!(store.uncertain(run).await?.is_empty());
        store.apply(run, 1, success(first)).await?;
        let second = store.pending(run).await?.first().context("second")?.id;
        store.claim(run, second, Effect::Write, 20).await?;
        store.now = || 21;
        store.expire_leases().await?;
        assert_eq!(store.uncertain(run).await?.len(), 1);
        assert_eq!(
            store.reconcile(run, 2, success(second)).await?,
            vec![Command::Finish(RunStatus::Succeeded)]
        );
        assert!(store.uncertain(run).await?.is_empty());
        assert!(store.reconcile(run, 3, success(second)).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn snapshot_failure_rolls_back_success_and_next_dispatch() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("db");
        let store = Store::open(&path).await?;
        let run = start(&store).await?;
        let first = store.pending(run).await?.first().context("first")?.id;
        store.claim(run, first, Effect::Write, i64::MAX).await?;
        sqlx::query(
            "CREATE TEMP TRIGGER fail BEFORE UPDATE ON runs
             BEGIN SELECT RAISE(ABORT,'unavailable'); END",
        )
        .execute(&store.pool)
        .await?;
        assert!(store.apply(run, 1, success(first)).await.is_err());
        drop(store);
        let store = Store::open(&path).await?;
        assert!(store.pending(run).await?.is_empty());
        assert!(store.events(run, 1).await?.is_empty());
        let commands = store.apply(run, 1, success(first)).await?;
        let next = store.recover().await?.first().copied().context("second")?;
        assert_eq!(store.run_for(next).await?, run);
        assert_eq!(store.commands(run, 2).await?, commands);
        Ok(())
    }
}
