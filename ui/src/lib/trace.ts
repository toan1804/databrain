// A statement's trace (QueryTrace) as the waterfall and its notes show it.
import type { Phase } from "./bindings/Phase";
import type { QueryTrace } from "./bindings/QueryTrace";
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
