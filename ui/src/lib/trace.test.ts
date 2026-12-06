import { describe, expect, it } from "vitest";
import type { QueryTrace } from "./bindings/QueryTrace";
import { addLive, formatUs, liveView, slowestPhase, traceIds, traceNotes, waterfall } from "./trace";

const trace = (t: Partial<QueryTrace>): QueryTrace => ({ phases: [], ...t }) as QueryTrace;

describe("query traces", () => {
  it("draws each phase on the statement's time axis", () => {
    const t = trace({
      phases: [
        { phase: "session", start_us: 0, us: 250_000 },
        { phase: "server", start_us: 250_000, us: 500_000 },
        { phase: "fetch", start_us: 750_000, us: 250_000 },
      ],
    });
    const rows = waterfall(t);
    expect(rows.map((r) => [r.label, Math.round(r.left), Math.round(r.width)])).toEqual([
      ["Session", 0, 25],
      ["On the server", 25, 50],
      ["Fetching", 75, 25],
    ]);
    // A longer statement time (its finish after the last phase) widens the axis.
    expect(Math.round(waterfall(t, 2_000_000)[1].width)).toBe(25);
  });

  it("names the phase that took most of the time, and none when no phase did", () => {
    const one = trace({ phases: [{ phase: "session", start_us: 0, us: 900 }, { phase: "server", start_us: 900, us: 100 }] });
    expect(slowestPhase(one)).toBe("session");
    const even = trace({ phases: [{ phase: "session", start_us: 0, us: 500 }, { phase: "server", start_us: 500, us: 500 }] });
    expect(slowestPhase(even)).toBeNull();
    // The join holds its own phases: not the answer.
    const joined = trace({ phases: [{ phase: "parts", start_us: 0, us: 100 }, { phase: "server", start_us: 100, us: 10 }, { phase: "join", start_us: 100, us: 50 }] });
    expect(slowestPhase(joined)).toBe("server");
  });

  it("says how the session was got, the rows, the disk and who stopped it", () => {
    const opened = traceNotes(
      trace({
        plan_us: 300,
        confirmed: true,
        session: { cached: false, connect_us: 120_000, credentials_us: 2_000_000, prepare_us: 10 },
        fetch: { rows: 1, batches: 1, bytes: 2048, longest_gap_us: 0 },
        spill: { at_us: 3_000_000, bytes: 10 * 1024 * 1024 },
        stop: { by: "time_limit", stop_us: 40_000 },
      }),
    );
    expect(opened).toEqual([
      "Checked before running in 300 µs; you confirmed this run.",
      "A session was opened: reading the stored secret 2.00 s, connecting and signing in 120 ms.",
      "1 row in 1 batch, 2.0 KB kept in memory.",
      "Moved to disk at 3.00 s (10 MB on disk).",
      "Stopped at the assistant's query time limit; it ended 40 ms after the stop was asked.",
    ]);
    const cached = traceNotes(trace({ session: { cached: true }, fetch: { rows: 1200, batches: 3, bytes: 0, longest_gap_us: 1500 } }));
    expect(cached).toEqual(["The session was open already.", "1,200 rows in 3 batches, 0 B kept in memory; the longest wait between batches was 1.5 ms."]);
    expect(traceNotes(trace({ combined: { parts: 2, reused: 1 } }))[0]).toBe("2 parts, 1 reused; each part's trace is in History, with its connection.");
    expect(traceNotes(trace({ stop: { by: "stop" } }))).toEqual(["Stopped (Stop)."]);
  });

  it("writes microseconds under a millisecond and durations above", () => {
    expect([formatUs(12), formatUs(1500), formatUs(25_000), formatUs(2_500_000)]).toEqual(["12 µs", "1.5 ms", "25 ms", "2.50 s"]);
  });

  it("says what the server reported, and the ids to find the run there", () => {
    const t = trace({ server: { query_id: "01b2-q", bytes_scanned: 3 * 1024 * 1024, cache_hit: true, retries: [{ what: "session_busy x2", ms: 500 }] }, session_id: "4242" });
    expect(traceNotes(t)).toEqual(["The server reported 3.0 MB scanned, answered from its cache.", "Sent again (session_busy x2): 500 ms."]);
    expect(traceIds(t)).toEqual([
      { label: "Query id on the server", value: "01b2-q" },
      { label: "Session id on the server", value: "4242" },
    ]);
    expect(traceIds(trace({}))).toEqual([]);
  });
});

describe("a running statement's trace", () => {
  it("says the phase it is in and for how long, each phase lasting until the next began", () => {
    const t0 = 1_000_000;
    let live = addLive(undefined, { phase: "session", at_us: 0 }, t0);
    live = addLive(live, { phase: "submit", at_us: 2_000 }, t0 + 2);
    live = addLive(live, { phase: "server", at_us: 3_000 }, t0 + 3);
    const v = liveView(live, t0 + 5_003);
    expect(v.label).toBe("Running on the server");
    expect(v.sinceUs).toBe(5_000_000);
    expect(v.trace.phases).toEqual([
      { phase: "session", start_us: 0, us: 2_000 },
      { phase: "submit", start_us: 2_000, us: 1_000 },
      { phase: "server", start_us: 3_000, us: 5_000_000 },
    ]);
  });

  it("names the session's step while the session is being got", () => {
    let live = addLive(undefined, { phase: "session", at_us: 0 }, 0);
    live = addLive(live, { phase: "session", step: "connect", at_us: 10 }, 0);
    expect(live.phases).toHaveLength(1);
    expect(liveView(live, 4_000).label).toBe("Getting a session: connecting and signing in");
    // Over once the statement is sent.
    live = addLive(live, { phase: "submit", at_us: 4_000_000 }, 4_000);
    expect(liveView(live, 4_000).label).toBe("Sending the statement");
    // A step said before its phase still shows under the session.
    expect(addLive(undefined, { phase: "session", step: "tunnel", at_us: 5 }, 0).phases).toEqual([{ phase: "session", atUs: 5 }]);
  });

  it("starts over from a phase said again, and stopping comes on top", () => {
    let live = addLive(undefined, { phase: "parts", at_us: 0 }, 0);
    live = addLive(live, { phase: "join", at_us: 100 }, 0);
    live = addLive(live, { phase: "server", at_us: 200 }, 0);
    // The combined query tried again.
    live = addLive(live, { phase: "parts", at_us: 300 }, 0);
    expect(live.phases.map((p) => p.phase)).toEqual(["parts"]);
    live = addLive(live, { phase: "join", at_us: 400 }, 0);
    live = addLive(live, { phase: "server", at_us: 500 }, 0);
    live = addLive(live, { phase: "stop", at_us: 600 }, 0);
    expect(live.phases.map((p) => p.phase)).toEqual(["parts", "join", "server", "stop"]);
    // Now is 0.3 ms past the last event (its statement began 0.6 ms before it).
    const v = liveView(live, 0.3);
    expect(v.label).toBe("Stopping");
    // The join holds what follows it.
    const join = v.trace.phases.find((p) => p.phase === "join")!;
    expect([join.start_us, Math.round(join.us)]).toEqual([400, 500]);
  });

  it("stays stopping once asked, whatever it says after", () => {
    let live = addLive(undefined, { phase: "server", at_us: 0 }, 0);
    live = addLive(live, { phase: "stop", at_us: 1_000 }, 1);
    live = addLive(live, { phase: "fetch", at_us: 3_000 }, 3);
    live = addLive(live, { phase: "stop", at_us: 4_000 }, 4);
    const v = liveView(live, 5);
    expect(v.label).toBe("Stopping");
    expect(v.sinceUs).toBe(4_000);
    expect(v.trace.phases).toEqual([
      { phase: "server", start_us: 0, us: 3_000 },
      { phase: "stop", start_us: 1_000, us: 4_000 },
      { phase: "fetch", start_us: 3_000, us: 2_000 },
    ]);
  });

  it("says it is starting before any phase", () => {
    expect(liveView({ phases: [], t0: 0 }, 0).label).toBe("Starting");
  });
});
