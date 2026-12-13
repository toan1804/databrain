//! A statement's trace: where its time went (docs/design/ai-and-query-trace.md
//! §4.1). Numbers and DataBrain's own codes only: no SQL, no error or notice
//! text, no value (those stay in History, redacted).

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// How long a statement runs before its phases are said live
/// ([`Clock::with_live`]): a quick one sends only its trace.
pub const LIVE_AFTER: Duration = Duration::from_millis(200);

/// Bytes a trace may take in History; past it phases are dropped (counted).
pub const TRACE_MAX_BYTES: usize = 4096;

/// One statement's trace, kept with its history row and sent with its
/// finished or failed event.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
#[ts(optional_fields = nullable)]
pub struct QueryTrace {
    /// Phases in the order they began. Times are offsets from the
    /// statement's start (where `run_job` began it), in microseconds.
    pub phases: Vec<TracePhase>,
    /// Splitting, classifying, binding and checking the run's text, before
    /// its first statement (on the first statement's trace only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(as = "Option<f64>", optional)]
    pub plan_us: Option<u64>,
    /// The user confirmed the run (production, a write without WHERE).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(as = "Option<bool>", optional)]
    pub confirmed: bool,
    /// How the session was got: cached, or opened (and what that took).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub session: Option<SessionTrace>,
    /// Rows read, batches, bytes kept in memory, and the longest wait
    /// between two batches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub fetch: Option<FetchTrace>,
    /// The result moved to disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub spill: Option<SpillTrace>,
    /// Who stopped it, and how long the driver took to stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub stop: Option<StopTrace>,
    /// What the server said about the run, as it came with the result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub server: Option<databrain_connector_core::ServerReport>,
    /// The session's id on the server (a PostgreSQL backend pid, a MySQL
    /// connection id, a SQL Server SPID, an Oracle SID), when it was read
    /// ("Find runs again on the server", or a Server details click).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub session_id: Option<String>,
    /// A combined statement: its parts' traces are their own history rows
    /// (same `group_id`); this is the join's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub combined: Option<CombinedTrace>,
    /// Phases left out to keep the trace under [`TRACE_MAX_BYTES`].
    #[serde(default, skip_serializing_if = "is_zero")]
    #[ts(as = "Option<u32>", optional)]
    pub dropped: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Getting the session: cached (about 0), or opened.
    Session,
    /// `BEGIN` sent first (manual commit).
    Begin,
    /// The statement sent, until the driver returned its stream.
    Submit,
    /// On the server: until the connector said the result is ready
    /// (Snowflake, Databricks), else until its first answer.
    Server,
    /// Until the first rows.
    FirstRow,
    /// First rows until the last.
    Fetch,
    /// The last rows until the result was complete (files flushed).
    Finish,
    /// Stop asked until the statement ended.
    Stop,
    /// A combined statement: its parts, until the join began.
    Parts,
    /// A combined statement: the join (DuckDB, on Results).
    Join,
}

/// A step of getting a session, said as it begins (a running statement
/// shows which one it waits on; the trace keeps their times in
/// [`SessionTrace`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum SessionStep {
    /// Waiting for another caller opening the same session.
    Wait,
    /// The driver's setup (the Oracle thin helper's download).
    Prepare,
    /// The SSH tunnel.
    Tunnel,
    /// Reading the stored secret (the keychain may wait on a prompt).
    Credentials,
    /// Reaching the server and signing in (a browser sign-in included).
    Connect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
pub struct TracePhase {
    pub phase: Phase,
    #[ts(as = "f64")]
    pub start_us: u64,
    #[ts(as = "f64")]
    pub us: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
#[ts(optional_fields = nullable)]
pub struct SessionTrace {
    /// The session was open already.
    pub cached: bool,
    /// Waiting for another caller opening the same session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(as = "Option<f64>", optional)]
    pub wait_us: Option<u64>,
    /// The driver's setup (the Oracle thin helper's download).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(as = "Option<f64>", optional)]
    pub prepare_us: Option<u64>,
    /// The SSH tunnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(as = "Option<f64>", optional)]
    pub tunnel_us: Option<u64>,
    /// Reading the stored secret (the keychain may wait on a prompt).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(as = "Option<f64>", optional)]
    pub credentials_us: Option<u64>,
    /// Reaching the server and signing in (a browser sign-in included).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(as = "Option<f64>", optional)]
    pub connect_us: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
pub struct FetchTrace {
    #[ts(as = "f64")]
    pub rows: u64,
    pub batches: u32,
    /// Bytes the result keeps in memory.
    #[ts(as = "f64")]
    pub bytes: u64,
    #[ts(as = "f64")]
    pub longest_gap_us: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
pub struct SpillTrace {
    /// When the result began moving to disk.
    #[ts(as = "f64")]
    pub at_us: u64,
    /// Bytes on disk at the end.
    #[ts(as = "f64")]
    pub bytes: u64,
}

/// Who stopped a statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum StopBy {
    /// Stop: in the tab, the chat, by the MCP client or the job runner.
    Stop,
    /// From History, in this process.
    History,
    /// From another DataBrain process (its History, or `dbr`).
    OtherProcess,
    /// The assistant's or MCP's query time limit.
    TimeLimit,
    /// The assistant (`stop_query`).
    Assistant,
    /// Its tab was closed.
    TabClosed,
    /// Its connection was closed (edited, deleted, disconnected).
    Disconnected,
    /// A combined query's part, stopped because another part failed.
    PartFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
#[ts(optional_fields = nullable)]
pub struct StopTrace {
    pub by: StopBy,
    /// Stop asked until the statement ended (the driver stopping it), when
    /// the stop was asked here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(as = "Option<f64>", optional)]
    pub stop_us: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
pub struct CombinedTrace {
    pub parts: u32,
    /// Parts whose earlier output was used again ("Run the join only").
    pub reused: u32,
}

impl QueryTrace {
    /// The trace as History keeps it: under [`TRACE_MAX_BYTES`], the last
    /// phases dropped first (and counted) when it is longer.
    pub fn to_json(&self) -> String {
        let s = serde_json::to_string(self).unwrap_or_default();
        if s.len() <= TRACE_MAX_BYTES {
            return s;
        }
        let mut t = self.clone();
        loop {
            let s = serde_json::to_string(&t).unwrap_or_default();
            if s.len() <= TRACE_MAX_BYTES || t.phases.is_empty() {
                return s;
            }
            t.phases.pop();
            t.dropped += 1;
        }
    }

    pub fn phase(&self, p: Phase) -> Option<&TracePhase> {
        self.phases.iter().find(|x| x.phase == p)
    }
}

/// Where a running statement's phases are said as they begin: the phase,
/// the session's step (in [`Phase::Session`]), and when (µs from the
/// statement's start).
pub(crate) type LiveSink = Box<dyn Fn(Phase, Option<SessionStep>, u64) + Send + Sync>;

/// Builds a statement's trace from `Instant` stamps; does nothing when off.
/// With a [`LiveSink`], also says each phase as it begins, so a slow
/// statement shows where it is before it ends.
pub(crate) struct Clock {
    on: bool,
    start: Instant,
    pub(crate) trace: QueryTrace,
    live: Option<LiveSink>,
}

impl Clock {
    pub(crate) fn new(on: bool, start: Instant) -> Self {
        Self { on, start, trace: QueryTrace::default(), live: None }
    }

    /// Says each phase to `sink` as it begins (when on).
    pub(crate) fn with_live(mut self, sink: LiveSink) -> Self {
        self.live = Some(sink);
        self
    }

    /// Phase `p` began at `at` (said live; recorded when it ends).
    pub(crate) fn began(&self, p: Phase, at: Instant) {
        if let (true, Some(live)) = (self.on, &self.live) {
            live(p, None, self.us(at));
        }
    }

    /// Step `s` of getting the session began now.
    pub(crate) fn step(&self, s: SessionStep) {
        if let (true, Some(live)) = (self.on, &self.live) {
            live(Phase::Session, Some(s), self.us(Instant::now()));
        }
    }

    /// A clock that records nothing (a caller that keeps no trace).
    pub(crate) fn off() -> Self {
        Self::new(false, Instant::now())
    }

    pub(crate) fn on(&self) -> bool {
        self.on
    }

    pub(crate) fn us(&self, at: Instant) -> u64 {
        at.saturating_duration_since(self.start).as_micros() as u64
    }

    /// Phase `p` from `from` to `to`.
    pub(crate) fn phase(&mut self, p: Phase, from: Instant, to: Instant) {
        if self.on {
            let start_us = self.us(from);
            self.trace.phases.push(TracePhase { phase: p, start_us, us: self.us(to).saturating_sub(start_us) });
        }
    }

    /// Phase `p` from `from` to now.
    pub(crate) fn until_now(&mut self, p: Phase, from: Instant) {
        self.phase(p, from, Instant::now());
    }

    /// The trace, when on: its phases in the order they began (a phase
    /// that holds others, the join, is recorded after them).
    pub(crate) fn finish(mut self) -> Option<QueryTrace> {
        self.trace.phases.sort_by_key(|p| p.start_us);
        self.on.then_some(self.trace)
    }
}

/// What a run knew before its first statement, for that statement's trace.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RunStart {
    pub(crate) plan_us: u64,
    pub(crate) confirmed: bool,
}

impl Clock {
    /// The statement was stopped by `by`, asked at `at` (when known): how
    /// long it took to end once asked.
    pub(crate) fn stopped(&mut self, by: StopBy, at: Option<Instant>) {
        if !self.on {
            return;
        }
        let end = Instant::now();
        if let Some(at) = at {
            self.phase(Phase::Stop, at, end);
        }
        let stop_us = at.map(|at| end.saturating_duration_since(at).as_micros() as u64);
        self.trace.stop = Some(StopTrace { by, stop_us });
    }
}

/// Stamps of one result stream, from the moment the driver returned it:
/// one clock read per event (a batch), nothing per row.
pub(crate) struct Stamps {
    streamed: Instant,
    first_event: Option<Instant>,
    downloading: Option<Instant>,
    first_batch: Option<Instant>,
    last_batch: Option<Instant>,
    longest_gap: Duration,
    batches: u32,
    spill_at: Option<Instant>,
    done: Option<Instant>,
}

impl Stamps {
    pub(crate) fn new(streamed: Instant) -> Self {
        Self {
            streamed,
            first_event: None,
            downloading: None,
            first_batch: None,
            last_batch: None,
            longest_gap: Duration::ZERO,
            batches: 0,
            spill_at: None,
            done: None,
        }
    }

    /// An event of the stream arrived (`now`).
    pub(crate) fn event(&mut self, now: Instant) {
        self.first_event.get_or_insert(now);
    }

    /// The connector said the server is done (the last such: a fallback
    /// runs again). True while no rows came yet (the wait for them begins).
    pub(crate) fn downloading(&mut self, now: Instant) -> bool {
        self.downloading = Some(now);
        self.first_batch.is_none()
    }

    /// The connector said the server is done.
    pub(crate) fn said_downloading(&self) -> bool {
        self.downloading.is_some()
    }

    /// No rows came yet.
    pub(crate) fn no_rows_yet(&self) -> bool {
        self.first_batch.is_none()
    }

    /// A batch arrived; how many have.
    pub(crate) fn batch(&mut self, now: Instant) -> u32 {
        if let Some(last) = self.last_batch {
            self.longest_gap = self.longest_gap.max(now.saturating_duration_since(last));
        }
        self.first_batch.get_or_insert(now);
        self.last_batch = Some(now);
        self.batches += 1;
        self.batches
    }

    pub(crate) fn spilled(&mut self, now: Instant) {
        self.spill_at.get_or_insert(now);
    }

    /// The last rows came (`Done`, or the row cap). True the first time.
    pub(crate) fn done(&mut self, now: Instant) -> bool {
        let first = self.done.is_none();
        self.done.get_or_insert(now);
        first
    }

    /// Write the phases into `clock`, the stream having ended at `end`.
    pub(crate) fn write(&self, clock: &mut Clock, end: Instant, rows: u64, bytes: u64, disk_bytes: Option<u64>) {
        if !clock.on {
            return;
        }
        let server_end = self.downloading.or(self.first_event).unwrap_or(end);
        clock.phase(Phase::Server, self.streamed, server_end);
        let last = self.done.unwrap_or(end);
        if let Some(first) = self.first_batch {
            if first > server_end {
                clock.phase(Phase::FirstRow, server_end, first);
            }
            clock.phase(Phase::Fetch, first.max(server_end), last.max(first));
            clock.trace.fetch = Some(FetchTrace { rows, batches: self.batches, bytes, longest_gap_us: self.longest_gap.as_micros() as u64 });
        }
        if self.done.is_some() && end > last {
            clock.phase(Phase::Finish, last, end);
        }
        if let Some(at) = self.spill_at {
            clock.trace.spill = Some(SpillTrace { at_us: clock.us(at), bytes: disk_bytes.unwrap_or(0) });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_trace_is_cut_to_its_cap_and_says_so() {
        let mut t = QueryTrace::default();
        for i in 0..400 {
            t.phases.push(TracePhase { phase: Phase::Fetch, start_us: i * 1_000_000, us: 1_000_000 });
        }
        let s = t.to_json();
        assert!(s.len() <= TRACE_MAX_BYTES, "{}", s.len());
        let back: QueryTrace = serde_json::from_str(&s).unwrap();
        assert_eq!(back.phases.len() + back.dropped as usize, 400);
        assert!(back.dropped > 0);
        // A short one is kept whole.
        let short = QueryTrace { phases: t.phases[..3].to_vec(), ..Default::default() };
        assert_eq!(serde_json::from_str::<QueryTrace>(&short.to_json()).unwrap(), short);
    }

    #[test]
    fn an_off_clock_records_nothing() {
        let mut c = Clock::off();
        c.until_now(Phase::Server, Instant::now());
        assert_eq!(c.finish(), None);
        let start = Instant::now();
        let mut c = Clock::new(true, start);
        c.phase(Phase::Session, start, start + std::time::Duration::from_millis(5));
        let t = c.finish().unwrap();
        assert_eq!(t.phases, [TracePhase { phase: Phase::Session, start_us: 0, us: 5000 }]);
    }
}
