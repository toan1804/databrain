// A statement's trace (QueryTrace) as the waterfall and its notes show it.
import type { Phase } from "./bindings/Phase";
import type { QueryTrace } from "./bindings/QueryTrace";
import type { SessionStep } from "./bindings/SessionStep";
import type { StopBy } from "./bindings/StopBy";
import { formatBytes, formatCount, formatDuration } from "./util";

export const PHASE_LABEL: Record<Phase, string> = {
  session: "Session",
  begin: "BEGIN",
  submit: "Sending",
  server: "On the server",
  first_row: "First rows",
  fetch: "Fetching",
  finish: "Finishing",
  stop: "Stopping",
  parts: "Parts",
  join: "Join",
};

const STOPPED_BY: Record<StopBy, string> = {
  stop: "Stopped (Stop)",
  history: "Stopped from History",
  other_process: "Stopped from another DataBrain window or dbr",
  time_limit: "Stopped at the assistant's query time limit",
  assistant: "Stopped by the assistant",
  tab_closed: "Stopped: its tab was closed",
  disconnected: "Stopped: its connection was closed",
  part_failed: "Stopped because another part failed",
};

/** Microseconds as the trace shows them: µs under a millisecond, else as durations are. */
export function formatUs(us: number): string {
  if (us < 1000) return `${Math.round(us)} µs`;
  if (us < 10_000) return `${(us / 1000).toFixed(1)} ms`;
  return formatDuration(Math.round(us / 1000));
}

export interface WaterfallRow {
  phase: Phase;
  label: string;
  /** Where the bar starts and how wide it is, in % of the statement's time. */
  left: number;
  width: number;
  us: number;
}

/** The phases as bars on one time axis (`totalUs`: the statement's time, else the phases' end). */
export function waterfall(t: QueryTrace, totalUs?: number): WaterfallRow[] {
  const end = Math.max(1, totalUs ?? 0, ...t.phases.map((p) => p.start_us + p.us));
  return t.phases.map((p) => ({
    phase: p.phase,
    label: PHASE_LABEL[p.phase] ?? p.phase,
    left: (p.start_us / end) * 100,
    width: (p.us / end) * 100,
    us: p.us,
  }));
}

/** The phase that took longest, when one took most of the time (over half). */
export function slowestPhase(t: QueryTrace): Phase | null {
  // Phases that hold others (the join, the parts) aren't the answer.
  const own = t.phases.filter((p) => p.phase !== "join" && p.phase !== "parts");
  const total = own.reduce((a, p) => a + p.us, 0);
  const top = own.reduce<(typeof own)[number] | null>((a, p) => (!a || p.us > a.us ? p : a), null);
  return top && total > 0 && top.us * 2 > total ? top.phase : null;
}

/** Sentences under the waterfall: how the session was got, rows, disk, who stopped it. */
export function traceNotes(t: QueryTrace): string[] {
  const out: string[] = [];
  if (t.plan_us != null) out.push(`Checked before running in ${formatUs(t.plan_us)}${t.confirmed ? "; you confirmed this run" : ""}.`);
  else if (t.confirmed) out.push("You confirmed this run.");
  const s = t.session;
  if (s) {
    if (s.cached) out.push(`The session was open already${s.wait_us != null ? ` (waited ${formatUs(s.wait_us)} for another opening it)` : ""}.`);
    else {
      const parts = [
        s.wait_us != null && `waiting ${formatUs(s.wait_us)} for another opening it`,
        s.prepare_us != null && s.prepare_us >= 1000 && `driver setup ${formatUs(s.prepare_us)}`,
        s.tunnel_us != null && `SSH tunnel ${formatUs(s.tunnel_us)}`,
        s.credentials_us != null && s.credentials_us >= 1000 && `reading the stored secret ${formatUs(s.credentials_us)}`,
        s.connect_us != null && `connecting and signing in ${formatUs(s.connect_us)}`,
      ].filter(Boolean);
      out.push(`A session was opened${parts.length ? `: ${parts.join(", ")}` : ""}.`);
    }
  }
  if (t.combined) out.push(`${t.combined.parts} part${t.combined.parts === 1 ? "" : "s"}${t.combined.reused ? `, ${t.combined.reused} reused` : ""}; each part's trace is in History, with its connection.`);
  const f = t.fetch;
  if (f) {
    out.push(
      `${formatCount(f.rows)} row${f.rows === 1 ? "" : "s"} in ${formatCount(f.batches)} batch${f.batches === 1 ? "" : "es"}, ${formatBytes(f.bytes)} kept in memory` +
        (f.batches > 1 ? `; the longest wait between batches was ${formatUs(f.longest_gap_us)}` : "") +
        ".",
    );
  }
  const r = t.server;
  if (r) {
    const said = [
      r.bytes_scanned != null && `${formatBytes(r.bytes_scanned)} scanned`,
      r.rows_read != null && `${formatCount(r.rows_read)} rows read`,
      r.cache_hit != null && (r.cache_hit ? "answered from its cache" : "not from its cache"),
      r.elapsed_ms != null && `${formatDuration(r.elapsed_ms)} by its own count`,
    ].filter(Boolean);
    if (said.length) out.push(`The server reported ${said.join(", ")}.`);
    for (const x of r.retries ?? []) out.push(`Sent again (${x.what}): ${formatDuration(x.ms)}.`);
  }
  if (t.spill) out.push(`Moved to disk at ${formatUs(t.spill.at_us)} (${formatBytes(t.spill.bytes)} on disk).`);
  if (t.stop) out.push(`${STOPPED_BY[t.stop.by] ?? "Stopped"}${t.stop.stop_us != null ? `; it ended ${formatUs(t.stop.stop_us)} after the stop was asked` : ""}.`);
  if (t.dropped) out.push(`${t.dropped} more phases were left out to keep the trace small.`);
  return out;
}

/** Ids to find the run on the server: its query id, and the session's. */
export function traceIds(t: QueryTrace): { label: string; value: string }[] {
  const out: { label: string; value: string }[] = [];
  if (t.server?.query_id) out.push({ label: "Query id on the server", value: t.server.query_id });
  if (t.session_id) out.push({ label: "Session id on the server", value: t.session_id });
  return out;
}

// ------------------------------------------------------------ while it runs

/** A running statement's phases as they began (`phase_started` events). */
export interface LiveTrace {
  /** Each phase and when it began (µs from the statement's start). */
  phases: { phase: Phase; atUs: number }[];
  /** The session's step, while the session is being got. */
  step?: SessionStep;
  /** The statement's start on this clock (ms since epoch), from the last event. */
  t0: number;
}

/** What the running statement is doing now, said as a phrase. */
const NOW_LABEL: Record<Phase, string> = {
  session: "Getting a session",
  begin: "Sending BEGIN",
  submit: "Sending the statement",
  server: "Running on the server",
  first_row: "Waiting for the first rows",
  fetch: "Fetching rows",
  finish: "Finishing",
  stop: "Stopping",
  parts: "Reading the parts",
  join: "Running the join",
};

const STEP_LABEL: Record<SessionStep, string> = {
  wait: "waiting for another tab opening it",
  prepare: "setting up the driver",
  tunnel: "opening the SSH tunnel",
  credentials: "reading the stored secret",
  connect: "connecting and signing in",
};

/**
 * `live` with phase `e` begun. A phase said again (a combined query tried
 * again, the rows awaited again after a download began) starts over from
 * it; a step belongs to the session being got.
 */
export function addLive(live: LiveTrace | undefined, e: { phase: Phase; step?: SessionStep | null; at_us: number }, now = Date.now()): LiveTrace {
  const t0 = now - e.at_us / 1000;
  const phases = live?.phases ?? [];
  if (e.step) {
    const has = phases.length > 0 && phases[phases.length - 1].phase === "session";
    return { phases: has ? phases : [...phases, { phase: "session", atUs: e.at_us }], step: e.step, t0 };
  }
  // Stopping comes on top of whatever it was doing (said once).
  if (e.phase === "stop") return { phases: phases.some((p) => p.phase === "stop") ? phases : [...phases, { phase: "stop", atUs: e.at_us }], step: live?.step, t0 };
  const again = phases.findIndex((p) => p.phase === e.phase);
  const stop = phases.find((p) => p.phase === "stop");
  // Starting over keeps a stop asked meanwhile.
  const kept = again < 0 ? phases : stop && phases.indexOf(stop) >= again ? [...phases.slice(0, again), stop] : phases.slice(0, again);
  return { phases: [...kept, { phase: e.phase, atUs: e.at_us }], step: e.phase === "session" ? undefined : live?.step, t0 };
}

/**
 * The running statement at `now`: its phases as a trace (each until the
 * next began; the join holds what follows it), what it does now in words,
 * and for how long.
 */
export function liveView(live: LiveTrace, now = Date.now()): { trace: QueryTrace; label: string; sinceUs: number; totalUs: number } {
  const ps = live.phases;
  const totalUs = Math.max(0, (now - live.t0) * 1000, ...ps.map((p) => p.atUs));
  const phases = ps.map((p, i) => {
    // Each until the next began; stopping and the join last to now (they go on over what follows).
    const next = p.phase === "join" || p.phase === "stop" ? undefined : ps.slice(i + 1).find((q) => q.phase !== "stop");
    return { phase: p.phase, start_us: p.atUs, us: Math.max(0, (next ? next.atUs : totalUs) - p.atUs) };
  });
  // Once asked to stop, it is stopping, whatever it says after.
  const stop = ps.find((p) => p.phase === "stop");
  const cur = stop ?? ps[ps.length - 1];
  const label = !cur ? "Starting" : cur.phase === "session" && live.step ? `${NOW_LABEL.session}: ${STEP_LABEL[live.step]}` : NOW_LABEL[cur.phase];
  return { trace: { phases }, label, sinceUs: cur ? totalUs - cur.atUs : totalUs, totalUs };
}
