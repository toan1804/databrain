//! The runs of this engine as a list of running queries, stopping one for
//! a reason, and publishing them for DataBrain's other processes
//! (docs/design/running-queries.md §3-§5).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use databrain_workspace::{Origin, RunPlace, RunningQuery, now_ms, running_sql};
use parking_lot::Mutex;

use crate::{EngineError, QueryEngine};

/// [`EngineError::code`] of a statement stopped for a reason
/// ([`QueryEngine::cancel_with`]): its message is the reason.
pub const STOPPED: &str = "stopped";

/// How often an engine publishes its runs and reads the stops asked for
/// them; a run is published once it has run this long.
pub const PUBLISH_EVERY: Duration = Duration::from_secs(2);

/// What a run's entry in the engine's `jobs` holds for the list.
#[derive(Debug, Clone)]
pub(crate) struct RunInfo {
    pub(crate) origin: Origin,
    pub(crate) started_at: i64,
    /// The running statement's place in the plan (1-based), and the plan's length.
    pub(crate) statement: u32,
    pub(crate) statements: u32,
    /// Its SQL as written (redacted when listed).
    pub(crate) sql: String,
    /// `sql` as listed (redacted, cut, whether cut): made the first time
    /// the statement is listed, not for every statement.
    pub(crate) listed: Option<(String, bool)>,
    pub(crate) stop_reason: Option<String>,
    /// Who asked it to stop, and when (the first ask), for its trace.
    pub(crate) stop_by: Option<(crate::trace::StopBy, std::time::Instant)>,
    /// Where its running statement is (Running now's phase).
    pub(crate) phase: Option<&'static str>,
}

/// This engine as a publisher of its runs.
pub(crate) struct Publisher {
    owner: Mutex<String>,
    started: AtomicBool,
    every_ms: AtomicU64,
    /// The process is ending ([`QueryEngine::unpublish`]): held through each
    /// publish, so a tick that took its list before can't write it back.
    closed: Arc<Mutex<bool>>,
}

fn owner_of(kind: &str) -> String {
    let n = uuid::Uuid::new_v4().simple().to_string();
    format!("{kind}:{}:{}", std::process::id(), &n[..8])
}

impl Default for Publisher {
    fn default() -> Self {
        Self {
            owner: Mutex::new(owner_of("app")),
            started: AtomicBool::new(false),
            every_ms: AtomicU64::new(PUBLISH_EVERY.as_millis() as u64),
            closed: Arc::default(),
        }
    }
}

impl crate::JobHandle {
    /// `by` asks this run to stop (the first who asks is kept), for its trace.
    pub(crate) fn asked_to_stop(&mut self, by: crate::trace::StopBy) {
        if let Some(r) = &mut self.run {
            r.stop_by.get_or_insert_with(|| (by, std::time::Instant::now()));
        }
    }
}

/// A statement stopped for `reason`.
pub(crate) fn stopped(reason: &str) -> EngineError {
    EngineError { code: Some(STOPPED.into()), ..EngineError::new("cancelled", reason) }
}

impl QueryEngine {
    /// Name this process in what it publishes: `app` (the default), `mcp`,
    /// `cli` (`dbr -i`) or `jobs` (the background runner). Called once,
    /// before the first run.
    pub fn set_owner_kind(&self, kind: &str) {
        *self.publisher.owner.lock() = owner_of(kind);
    }

    /// This process as the owner of the runs it publishes.
    pub fn owner(&self) -> String {
        self.publisher.owner.lock().clone()
    }

    /// Publish every `every` instead of [`PUBLISH_EVERY`] (tests).
    #[doc(hidden)]
    pub fn set_publish_interval(&self, every: Duration) {
        self.publisher.every_ms.store(every.as_millis().max(1) as u64, Ordering::Relaxed);
    }

    /// This engine's runs, oldest first, their SQL redacted and cut.
    pub fn running(&self) -> Vec<RunningQuery> {
        // Copied out under the lock, redacted after it (once per statement:
        // kept back in the entry while it is still that statement).
        let runs: Vec<(String, String, String, RunInfo)> =
            self.jobs.lock().iter().filter_map(|(id, j)| j.run.clone().map(|r| (id.clone(), j.tab_id.clone(), j.connection_id.clone(), r))).collect();
        let owner = self.owner();
        let mut made = Vec::new();
        let mut out: Vec<RunningQuery> = runs
            .into_iter()
            .map(|(id, run_key, connection_id, r)| {
                let (sql, sql_cut) = match r.listed {
                    Some(l) => l,
                    None => {
                        let l = running_sql(&r.sql);
                        made.push((id.clone(), r.statement, l.clone()));
                        l
                    }
                };
                RunningQuery {
                    id,
                    owner: owner.clone(),
                    origin: r.origin,
                    place: RunPlace::of(&run_key, r.origin),
                    run_key,
                    connection_id,
                    statement: r.statement,
                    statements: r.statements,
                    sql,
                    sql_cut,
                    started_at: r.started_at,
                    stopping: r.stop_reason.is_some(),
                    phase: r.phase.map(str::to_string),
                }
            })
            .collect();
        if !made.is_empty() {
            let mut jobs = self.jobs.lock();
            for (id, statement, l) in made {
                if let Some(r) = jobs.get_mut(&id).and_then(|j| j.run.as_mut()).filter(|r| r.statement == statement) {
                    r.listed = Some(l);
                }
            }
        }
        out.sort_by(|a, b| (a.started_at, &a.id).cmp(&(b.started_at, &b.id)));
        out
    }

    /// Every query running now on this workspace: this engine's, and what
    /// DataBrain's other processes published (written in the last 10 s),
    /// oldest first.
    pub fn running_everywhere(&self) -> Vec<RunningQuery> {
        let mut all = self.running();
        let owner = self.owner();
        match crate::blocking(|| self.workspace.running_others(&owner, now_ms())) {
            Ok(others) => all.extend(others),
            Err(e) => tracing::warn!("running queries of other processes not read: {e}"),
        }
        all.sort_by(|a, b| (a.started_at, &a.id).cmp(&(b.started_at, &b.id)));
        all
    }

    /// Stop run `job_id` for `reason`: its statement fails with `reason`
    /// (code [`STOPPED`]), and so do, for a caller waiting on the run, the
    /// statements it didn't get to. The first reason stays. False when it
    /// isn't running here.
    /// `by`: who asked, for the statement's trace.
    pub fn cancel_with(&self, job_id: &str, by: crate::trace::StopBy, reason: &str) -> bool {
        match self.jobs.lock().get_mut(job_id) {
            Some(j) => {
                if let Some(r) = &mut j.run {
                    r.stop_reason.get_or_insert_with(|| reason.to_string());
                }
                j.asked_to_stop(by);
                j.cancel.cancel();
                true
            }
            None => false,
        }
    }

    /// Run `job_id`'s statement is now at `phase` (Running now shows it).
    /// A combined query's part (its own job id) leaves its run's as it is.
    pub(crate) fn run_phase(&self, job_id: &str, phase: &'static str) {
        if let Some(r) = self.jobs.lock().get_mut(job_id).and_then(|j| j.run.as_mut()) {
            r.phase = Some(phase);
        }
    }

    /// Who asked run `job_id` to stop, and when.
    /// (The first who asked: [`JobHandle::asked_to_stop`].)
    pub(crate) fn stop_by(&self, job_id: &str) -> Option<(crate::trace::StopBy, std::time::Instant)> {
        self.jobs.lock().get(job_id).and_then(|j| j.run.as_ref()).and_then(|r| r.stop_by)
    }

    /// Why run `job_id` was stopped, when it was stopped for a reason.
    pub(crate) fn stop_reason(&self, job_id: &str) -> Option<String> {
        self.jobs.lock().get(job_id).and_then(|j| j.run.as_ref()).and_then(|r| r.stop_reason.clone())
    }

    /// Run `job_id`'s record from its start (its claim is kept).
    pub(crate) fn begin_run_info(self: &Arc<Self>, job_id: &str, origin: Origin, statements: usize, first_sql: &str) {
        if let Some(j) = self.jobs.lock().get_mut(job_id) {
            j.run = Some(RunInfo {
                origin,
                started_at: now_ms(),
                statement: 1,
                statements: statements as u32,
                sql: first_sql.to_string(),
                listed: None,
                stop_reason: None,
                stop_by: None,
                phase: None,
            });
        }
        self.start_publisher();
    }

    /// Run `job_id` is at statement `pos` (0-based in its plan).
    pub(crate) fn run_info_statement(&self, job_id: &str, pos: usize, sql: &str) {
        if let Some(r) = self.jobs.lock().get_mut(job_id).and_then(|j| j.run.as_mut()) {
            r.statement = pos as u32 + 1;
            r.sql = sql.to_string();
            r.listed = None;
        }
    }

    /// Remove what this process published (it is ending): its rows would
    /// stay listed elsewhere until they were seen as stale.
    pub fn unpublish(&self) {
        let owner = self.owner();
        let mut closed = self.publisher.closed.lock();
        *closed = true;
        if let Err(e) = crate::blocking(|| self.workspace.running_unpublish(&owner, now_ms())) {
            tracing::warn!("running queries not removed: {e}");
        }
    }

    /// Start publishing this engine's runs, once (it ends with the engine).
    fn start_publisher(self: &Arc<Self>) {
        if self.publisher.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            self.publisher.started.store(false, Ordering::SeqCst);
            return;
        };
        let weak = Arc::downgrade(self);
        rt.spawn(async move {
            let mut published = false;
            loop {
                let every = match weak.upgrade() {
                    Some(e) => Duration::from_millis(e.publisher.every_ms.load(Ordering::Relaxed)),
                    None => return,
                };
                tokio::time::sleep(every).await;
                let Some(engine) = weak.upgrade() else { return };
                engine.publish_once(every, &mut published).await;
            }
        });
    }

    /// One publish: this engine's runs that ran over `min_age` upserted,
    /// its ended ones removed, the stops asked for them done. Nothing when
    /// it has no runs and published none.
    async fn publish_once(&self, min_age: Duration, published: &mut bool) {
        let now = now_ms();
        let live: Vec<RunningQuery> = self.running().into_iter().filter(|r| now - r.started_at >= min_age.as_millis() as i64).collect();
        if live.is_empty() && !*published {
            return;
        }
        let has_live = !live.is_empty();
        let ws = self.workspace.clone();
        let owner = self.owner();
        let closed = self.publisher.closed.clone();
        let write = move || {
            let closed = closed.lock();
            if *closed { Ok(vec![]) } else { ws.running_publish(&owner, &live, now) }
        };
        match tokio::task::spawn_blocking(write).await {
            Ok(Ok(stops)) => {
                *published = has_live;
                // Asked until the run ends: stopped (and logged) once.
                for (id, reason) in stops {
                    if self.is_running(&id) && self.stop_reason(&id).is_none() {
                        let stopped = self.cancel_with(&id, crate::trace::StopBy::OtherProcess, &reason);
                        tracing::info!(job = %id, stopped, "stop asked from another process");
                    }
                }
            }
            // Tried again next time (its rows stay until then).
            Ok(Err(e)) => tracing::warn!("running queries not published: {e}"),
            Err(e) => tracing::warn!("running queries not published: {e}"),
        }
    }
}
