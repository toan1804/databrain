// Runs: the job's last days as a grid, a row per step and a column per day.
// A red banner names the days that were never loaded, with one Resume all;
// each failed day has its own "Resume Dec 13". A cell opens that step's run
// below the grid: its error, its numbers and its log.
import { useCallback, useEffect, useMemo, useState } from "react";
import { AlertTriangle, CalendarClock, Check, Hourglass, Loader2, Minus, Play, RotateCcw, Square, X } from "lucide-react";
import { api } from "../../lib/api";
import type { Job, JobNode, JobRun, NodeRunRecord, RunParams } from "../../lib/types";
import { formatCount, formatDuration } from "../../lib/util";
import { triggerText } from "../../lib/jobGraph";
import { useStore } from "../../store";
import { useJobs } from "../../jobsStore";
import { RunLog } from "./RunLog";
import { RUN_DATE, today } from "./runDate";
import { dayLabel, lastDays, runDays, weekdayLabel, type RunDay } from "./runDays";
import { Fold, ProgressBar, Warnings, actionIcon, field } from "./shared";
import { Popover } from "../ui";

/** Runs the app keeps per job (`RUNS_KEPT` in crates/workspace). */
export const RUNS_KEPT = 200;
/** Days the grid can show. */
export const DAY_RANGES = [7, 14, 30] as const;

/**
 * The job's kept runs (newest first), with the live run of this session in
 * place of its stored version; read again when a run ends. `null` until read.
 */
export function useJobRuns(jobId: string, live: JobRun | undefined): { runs: JobRun[] | null; reload: () => Promise<JobRun[]> } {
  const [stored, setStored] = useState<JobRun[] | null>(null);
  const reload = useCallback(
    () =>
      api.jobRuns(jobId, RUNS_KEPT).then((r) => {
        setStored(r);
        return r;
      }),
    [jobId],
  );
  const liveId = live?.id;
  const liveRunning = live?.status === "running";
  useEffect(() => {
    if (liveRunning) return;
    reload().catch(() => setStored((s) => s ?? []));
  }, [reload, liveId, liveRunning]);
  const runs = useMemo(() => {
    if (!stored || !live) return stored;
    return stored.some((r) => r.id === live.id) ? stored.map((r) => (r.id === live.id ? live : r)) : [live, ...stored].sort((a, b) => b.id - a.id);
  }, [stored, live]);
  return { runs, reload };
}

/** The grid's days, oldest first, for the job's steps in run order. */
export function useRunDays(runs: JobRun[] | null, steps: JobNode[], range: number): RunDay[] {
  const ids = steps.map((n) => n.id).join(",");
  // `ids` stands for the steps: a new array of the same steps keeps the days.
  return useMemo(() => runDays(runs ?? [], ids ? ids.split(",") : [], lastDays(range, today())), [runs, ids, range]);
}

/** "Dec 16 was never loaded" / "3 days were never loaded: Dec 13, Dec 14, Dec 16". */
export function neverLoadedText(days: RunDay[]): { title: string; days: string } {
  const names = days.map((d) => dayLabel(d.day)).join(", ");
  return days.length === 1 ? { title: `${names} was never loaded`, days: "" } : { title: `${days.length} days were never loaded:`, days: names };
}

type Selection = { run: number; node: string };

const STATUS_WORD: Record<string, string> = {
  success: "Succeeded",
  error: "Failed",
  skipped: "Skipped",
  cancelled: "Stopped",
  running: "Running",
  waiting: "Waiting",
  pending: "Waiting",
  "": "Not run",
};
const STATUS_TONE: Record<string, string> = { success: "text-success", error: "text-danger", running: "text-accent" };

/** A step's outcome on a day, as a small square. */
function Cell({ status, selected, label, onClick }: { status?: NodeRunRecord["status"]; selected: boolean; label: string; onClick?: () => void }) {
  const look =
    status === "success"
      ? "bg-success/20 text-success"
      : status === "error"
        ? "bg-danger/25 text-danger"
        : status === "running"
          ? "bg-accent/20 text-accent"
          : status === undefined
            ? "text-muted/40"
            : "bg-panel-2 text-muted";
  const icon =
    status === "success" ? (
      <Check size={12} />
    ) : status === "error" ? (
      <X size={12} />
    ) : status === "running" ? (
      <Loader2 size={12} className="animate-spin" />
    ) : status === "waiting" || status === "pending" ? (
      <Hourglass size={11} />
    ) : status === "cancelled" ? (
      <Square size={9} />
    ) : status === undefined ? (
      <span className="h-1 w-1 rounded-full bg-current" />
    ) : (
      <Minus size={12} />
    );
  return (
    <button
      type="button"
      aria-label={label}
      title={label}
      aria-pressed={selected}
      disabled={!onClick}
      onClick={onClick}
      className={`flex h-[22px] w-7 items-center justify-center rounded-[5px] ${look} ${selected ? "outline outline-2 outline-offset-1 outline-accent" : ""} ${onClick ? "hover:brightness-125" : "cursor-default"}`}
    >
      {icon}
    </button>
  );
}

export function RunsView({
  job,
  steps,
  runs,
  days,
  range,
  onRange,
  running,
  runDateUsed,
  onResume,
  onRunWith,
  onRunNow,
  onOpenStep,
  reload,
  focus,
}: {
  job: Job;
  /** The job's steps in run order: the grid's rows. */
  steps: JobNode[];
  /** Every kept run, newest first; `null` while read. */
  runs: JobRun[] | null;
  days: RunDay[];
  range: number;
  onRange: (days: number) => void;
  running: boolean;
  /** The job's SQL uses `:run_date`: it can be run for a date. */
  runDateUsed: boolean;
  /** Resume these runs, in this order (one: just that one). */
  onResume: (runIds: number[]) => void;
  onRunWith: (p: RunParams) => void;
  onRunNow: () => void;
  onOpenStep: (id: string) => void;
  reload: () => Promise<JobRun[]>;
  /** A step's run to show (Steps → See in Runs). */
  focus?: Selection | null;
}) {
  const failed = days.filter((d) => d.failed && d.resume);
  const [picked, setPicked] = useState<Selection | null>(focus ?? null);
  useEffect(() => {
    if (focus) setPicked(focus);
  }, [focus]);
  // Without a pick: the newest failed day's first step that didn't succeed.
  const fallback = useMemo<Selection | null>(() => {
    const day = [...days].reverse().find((d) => d.failed);
    const cell = day && steps.map((s) => day.cells.get(s.id)).find((c) => c && c.record.status !== "success");
    return cell ? { run: cell.run.id, node: cell.record.node_id } : null;
  }, [days, steps]);
  const sel = picked ?? fallback;

  // A run asked for (its notification was clicked): its first step that
  // didn't succeed is shown. One the list doesn't have yet (the background
  // runner's) is read again first; one no longer kept is said so.
  const asked = useJobs((s) => s.shownRun[job.id]);
  useEffect(() => {
    if (asked == null || runs === null) return;
    let gone = false;
    const show = (list: JobRun[]) => {
      if (gone) return;
      const r = list.find((x) => x.id === asked);
      if (r) setPicked({ run: r.id, node: (r.nodes.find((n) => n.status !== "success") ?? r.nodes[0])?.node_id ?? steps[0]?.id ?? "" });
      else useStore.getState().toast("That run is no longer kept: the job's newest runs are shown", "info");
      useJobs.getState().runShown(job.id);
    };
    if (runs.some((r) => r.id === asked)) show(runs);
    else
      reload()
        .then(show)
        .catch(() => !gone && useJobs.getState().runShown(job.id));
    return () => {
      gone = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- only when a run is asked for (or the runs first arrive), not on each new list
  }, [asked, runs === null, job.id]);

  if (runs === null) return <div className="flex items-center gap-2 p-6 text-muted"><Loader2 size={14} className="animate-spin" /> Reading the runs…</div>;
  if (!runs.length)
    return (
      <div className="flex flex-col items-center gap-2 py-24 text-muted">
        <div className="text-[14px] text-fg">No runs yet</div>
        <div>Run the job, or wait for its schedule.</div>
        <button className="btn-primary mt-2 py-1" onClick={onRunNow} disabled={running || !job.nodes.length}>
          <Play size={13} /> Run now
        </button>
      </div>
    );

  const text = neverLoadedText(failed);
  const todayStr = today();
  const selRun = sel ? runs.find((r) => r.id === sel.run) : undefined;
  const selDay = selRun ? days.find((d) => d.runs.some((r) => r.id === selRun.id)) : undefined;
  return (
    <div className="space-y-3 p-4 text-[12.5px]">
      {failed.length > 0 && (
        <div role="alert" className="flex items-center gap-2.5 rounded-lg border border-danger/50 bg-danger/10 px-3 py-2">
          <AlertTriangle size={14} className="shrink-0 text-danger" />
          <span className="min-w-0 flex-1">
            <span className="font-semibold text-danger">{text.title}</span> {text.days}
          </span>
          <button
            className="btn-danger shrink-0 py-1"
            disabled={running}
            title={running ? "Wait for the run to end" : failed.length > 1 ? "Resume each day in turn, the oldest first; stops at the first that fails again" : undefined}
            onClick={() => onResume(failed.map((d) => d.resume!.id))}
          >
            <RotateCcw size={13} /> {failed.length > 1 ? "Resume all" : `Resume ${dayLabel(failed[0].day)}`}
          </button>
        </div>
      )}

      <div className="flex items-center gap-2">
        <select className="rounded-md border border-line bg-bg px-2 py-1 text-[12px] focus:border-accent focus:outline-none" aria-label="Days shown" value={range} onChange={(e) => onRange(Number(e.target.value))}>
          {DAY_RANGES.map((n) => (
            <option key={n} value={n}>
              Last {n} days
            </option>
          ))}
        </select>
        <span className="flex-1" />
        {runDateUsed && <RunForDate disabled={running} onRun={(date) => onRunWith({ values: { [RUN_DATE]: { value: date } } })} />}
      </div>

      <div className="overflow-x-auto rounded-lg border border-line bg-panel">
        <table className="w-full min-w-[640px] table-fixed border-collapse" aria-label="Runs by day">
          <thead>
            <tr className="bg-panel-2">
              <th className="w-48 px-3 py-1.5 text-left text-[11.5px] font-normal text-muted">Step</th>
              {days.map((d) => (
                <th key={d.day} className={`border-l border-line px-1 py-1.5 text-center text-[12px] font-medium ${d.day === todayStr ? "text-accent" : ""}`} scope="col">
                  {dayLabel(d.day)}
                  <div className="text-[10.5px] font-normal text-muted">{d.day === todayStr ? "today" : weekdayLabel(d.day)}</div>
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {steps.map((s) => (
              <tr key={s.id} className="border-t border-line">
                <th scope="row" className="max-w-44 px-3 py-1.5 text-left font-mono text-[12px] font-normal">
                  <span className="flex min-w-0 items-center gap-1.5">
                    {actionIcon(s.kind, 12)}
                    <span className="truncate">{s.name}</span>
                  </span>
                </th>
                {days.map((d) => {
                  const c = d.cells.get(s.id);
                  const status = c?.record.status;
                  return (
                    <td key={d.day} className="border-l border-line px-1 py-1.5">
                      <div className="flex justify-center">
                        <Cell
                          status={status}
                          selected={!!c && sel?.node === s.id && sel.run === c.run.id}
                          label={`${s.name} on ${dayLabel(d.day)}: ${STATUS_WORD[status ?? ""] ?? status}`}
                          onClick={c ? () => setPicked({ run: c.run.id, node: s.id }) : undefined}
                        />
                      </div>
                    </td>
                  );
                })}
              </tr>
            ))}
            {failed.length > 0 && (
              <tr className="border-t border-line bg-panel-2">
                <td />
                {days.map((d) => (
                  <td key={d.day} className="border-l border-line px-1 py-1.5 text-center">
                    {d.failed && d.resume && (
                      <button className="btn-ghost max-w-full whitespace-nowrap border border-line px-1.5 py-0.5 text-[11px]" disabled={running} onClick={() => onResume([d.resume!.id])} title={`Resume ${dayLabel(d.day)}`}>
                        <RotateCcw size={11} /> Resume {dayLabel(d.day)}
                      </button>
                    )}
                  </td>
                ))}
              </tr>
            )}
          </tbody>
        </table>
      </div>
      {days.every((d) => !d.runs.length) && <div className="text-[12px] text-muted">No runs in the last {range} days.</div>}

      {sel && selRun && (
        <StepRunDetails
          job={job}
          run={selRun}
          day={selDay}
          node={sel.node}
          running={running}
          onResume={onResume}
          onOpenStep={onOpenStep}
          onPickRun={(id) => setPicked({ run: id, node: sel.node })}
        />
      )}
    </div>
  );
}

/** Run now as the run for a date picked (to make up a day or run one again). */
function RunForDate({ disabled, onRun }: { disabled: boolean; onRun: (date: string) => void }) {
  const [at, setAt] = useState<{ x: number; y: number } | null>(null);
  const [date, setDate] = useState(() => today());
  const ok = /^\d{4}-\d{2}-\d{2}$/.test(date);
  return (
    <>
      <button
        className="btn-ghost whitespace-nowrap py-1 text-[12px]"
        disabled={disabled}
        onClick={(e) => {
          const r = e.currentTarget.getBoundingClientRect();
          setAt({ x: r.right - 260, y: r.bottom + 4 });
        }}
      >
        <CalendarClock size={13} /> Run for a date…
      </button>
      {at && (
        <Popover x={at.x} y={at.y} onClose={() => setAt(null)} className="w-[260px] p-2.5">
          <div className="space-y-2 text-[12px]">
            <div className="text-muted">The run gets this date as :{RUN_DATE}.</div>
            <div className="flex items-center gap-2">
              <input type="date" className={`${field} font-mono`} aria-label="Date to run the job for" value={date} max="9999-12-31" onChange={(e) => setDate(e.target.value)} />
              <button
                className="btn-primary shrink-0 py-1"
                disabled={!ok}
                onClick={() => {
                  setAt(null);
                  onRun(date);
                }}
              >
                <Play size={12} /> Run
              </button>
            </div>
          </div>
        </Popover>
      )}
    </>
  );
}

/** One step in one run: what happened, with its numbers, error and log. */
function StepRunDetails({
  job,
  run,
  day,
  node,
  running,
  onResume,
  onOpenStep,
  onPickRun,
}: {
  job: Job;
  run: JobRun;
  day?: RunDay;
  node: string;
  running: boolean;
  onResume: (runIds: number[]) => void;
  onOpenStep: (id: string) => void;
  onPickRun: (id: number) => void;
}) {
  const r = run.nodes.find((n) => n.node_id === node);
  const step = job.nodes.find((n) => n.id === node);
  const name = step?.name ?? r?.name ?? "step";
  const status = r?.status ?? "";
  const dayText = day ? dayLabel(day.day) : new Date(run.started_at).toLocaleDateString();
  const fact = (k: string, v: string) => (
    <span>
      {k} <b className="font-medium text-fg">{v}</b>
    </span>
  );
  return (
    <section className="rounded-lg border border-line bg-panel" aria-label="Step run">
      <div className="flex flex-wrap items-center gap-2 border-b border-line px-3 py-2">
        <span className={`flex items-center gap-1.5 font-mono font-semibold ${STATUS_TONE[status] ?? ""}`}>
          {step && actionIcon(step.kind, 13)}
          {name}
        </span>
        <span className="text-muted">·</span>
        <span>{dayText}</span>
        <span className={`font-semibold ${STATUS_TONE[status] ?? "text-muted"}`}>{r ? STATUS_WORD[status] : "Not in this run"}</span>
        <span className="flex-1" />
        {day?.failed && day.resume && (
          <button className="btn-primary py-0.5 text-[12px]" disabled={running} onClick={() => onResume([day.resume!.id])}>
            <RotateCcw size={12} /> Resume {dayLabel(day.day)}
          </button>
        )}
        {step && (
          <button className="btn-ghost py-0.5 text-[12px]" onClick={() => onOpenStep(step.id)}>
            Open step
          </button>
        )}
      </div>
      {(r?.error || (run.error && run.status !== "success")) && (
        <div className="mx-3 mt-2.5 whitespace-pre-wrap break-words rounded-md bg-danger/10 px-2.5 py-2 font-mono text-[12px] text-danger">{r?.error || run.error}</div>
      )}
      {r?.status === "running" && r.progress && (
        <div className="mx-3 mt-2.5">
          <ProgressBar p={r.progress} />
        </div>
      )}
      <div className="flex flex-wrap gap-x-5 gap-y-1 px-3 py-2 text-[12px] text-muted">
        {fact("Started", new Date(run.started_at).toLocaleString(undefined, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" }))}
        {fact("By", triggerText(run.trigger))}
        {r?.rows != null && fact("Rows", formatCount(r.rows))}
        {!!r?.duration_ms && r.status !== "running" && fact("Took", formatDuration(r.duration_ms))}
        {!!r?.attempts && fact("Tries", `${r.attempt ?? 1} of ${r.attempts}`)}
        {r?.file && fact("File", r.file)}
      </div>
      {(r?.warnings?.length || r?.notices?.length) && (
        <div className="space-y-1 px-3 pb-2">
          <Warnings warnings={r.warnings} />
          {r.notices?.map((n, i) => (
            <div key={i} className="text-[11.5px] text-accent">
              {n}
            </div>
          ))}
        </div>
      )}
      <div className="border-t border-line px-3">
        <Fold title="Log">
          <RunLog job={job} run={run} step={node} />
        </Fold>
      </div>
      {day && day.runs.length > 1 && (
        <div className="border-t border-line px-3">
          <Fold title={`Runs for ${dayText}`} summary={`${day.runs.length}`}>
            <ul className="space-y-0.5" aria-label={`Runs for ${dayText}`}>
              {day.runs.map((x) => (
                <li key={x.id}>
                  <button className={`flex w-full items-center gap-2 rounded px-1.5 py-0.5 text-left hover:bg-hover ${x.id === run.id ? "bg-accent/10" : ""}`} aria-current={x.id === run.id} onClick={() => onPickRun(x.id)}>
                    <span className={`w-16 shrink-0 ${STATUS_TONE[x.status] ?? "text-muted"}`}>{STATUS_WORD[x.status]}</span>
                    <span>{new Date(x.started_at).toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" })}</span>
                    <span className="text-muted">{triggerText(x.trigger)}</span>
                  </button>
                </li>
              ))}
            </ul>
          </Fold>
        </div>
      )}
    </section>
  );
}
