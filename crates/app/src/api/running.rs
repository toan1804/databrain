//! Queries running now, in this app and DataBrain's other processes, and
//! Stop from the History panel (docs/design/running-queries.md §5-§6).

use super::*;
use databrain_query_engine::JobEvent;
use databrain_workspace::{RunPlace, RunningQuery, now_ms};

/// Event carrying the whole list of running queries when it changes.
pub const RUNNING_EVENT: &str = "running-queries";

/// Why a run stopped from the History panel stopped.
pub const STOPPED_FROM_HISTORY: &str = "Stopped by the user in DataBrain (History)";

/// What a Stop did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ts_rs::TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum StopOutcome {
    /// It ran here: stopped.
    Stopped,
    /// It runs in another process: asked, it stops within a few seconds.
    Asked,
    /// It isn't running (any more).
    NotRunning,
}

/// Every query running now on this workspace, oldest first.
pub fn list_running(state: &AppState) -> Vec<RunningQuery> {
    state.engine.running_everywhere()
}

/// Stop running query `id`, wherever it runs:
/// 1. a job step's through its job (the job records it as stopped), in this
///    process or the one that holds the job; a try left behind (no longer the
///    job's) goes on to 2;
/// 2. in this process, at once;
/// 3. in another, asked through the workspace (its next publish stops it).
pub fn stop_running(state: &AppState, id: &str) -> Result<StopOutcome> {
    let Some(run) = list_running(state).into_iter().find(|r| r.id == id) else { return Ok(StopOutcome::NotRunning) };
    if let RunPlace::JobStep { job, node } = &run.place {
        match crate::jobs::request_stop_step(&state.job_ctx(), job, node, "app")? {
            crate::jobs::StopAsked::Stopped => return Ok(StopOutcome::Stopped),
            crate::jobs::StopAsked::Asked(_) => return Ok(StopOutcome::Asked),
            crate::jobs::StopAsked::NotRunning => {}
        }
    }
    if state.engine.cancel_with(id, databrain_query_engine::StopBy::History, STOPPED_FROM_HISTORY) {
        return Ok(StopOutcome::Stopped);
    }
    if state.workspace.running_ask_stop(id, STOPPED_FROM_HISTORY, now_ms())? {
        return Ok(StopOutcome::Asked);
    }
    Ok(StopOutcome::NotRunning)
}

/// Send the list to the UI ([`RUNNING_EVENT`]) whenever it changes: at once
/// (250 ms after) when a run of this app starts a statement or ends, and
/// from a read every [`databrain_query_engine::PUBLISH_EVERY`] for the other
/// processes'. Ends when the engine's events end.
pub async fn watch_running(engine: Arc<QueryEngine>, hub: Arc<EventHub>, ui: Arc<dyn crate::ai_api::UiBridge>) {
    let mut events = hub.subscribe();
    let mut tick = tokio::time::interval(databrain_query_engine::PUBLISH_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last: Option<Vec<RunningQuery>> = None;
    loop {
        tokio::select! {
            ev = events.recv() => match ev {
                Ok(JobEvent::StatementStarted { .. } | JobEvent::JobFinished { .. }) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    // A few at once (a script's statements): one list.
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    while events.try_recv().is_ok() {}
                }
                Ok(_) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            },
            _ = tick.tick() => {}
        }
        let e = engine.clone();
        let Ok(now) = tokio::task::spawn_blocking(move || e.running_everywhere()).await else { continue };
        if last.as_ref() != Some(&now) {
            ui.emit(RUNNING_EVENT, serde_json::to_value(&now).unwrap_or_default());
            last = Some(now);
        }
    }
}
