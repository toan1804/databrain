// A step's settings (the panel beside the diagram, or a card in the list):
// its name, what it runs after, its last outcome when there is something to
// say, its main fields (connection and SQL, or rows and target), and the
// rest folded under Advanced.
import { useEvent } from "../../lib/hooks";
import { useEffect, useMemo, useState } from "react";
import { AlertTriangle, FolderOpen, Info, Eye, Play, Square, Trash2 } from "lucide-react";
import { api, toError } from "../../lib/api";
import type { Job, JobNode, NodeRunSummary, OutputInfo } from "../../lib/types";
import { nameProblem as nameFormatProblem, STEP_ACTIONS, actionSettings, changeAction, usesDefaultRows, readSql, upstreamOf } from "../../lib/jobGraph";
import { isQueryTab, useStore } from "../../store";
import { useJobs } from "../../jobsStore";
import { openOutput } from "../../outputs";
import { CellEditor } from "../Notebook";
import { ExportFields } from "./ExportFields";
import { IncrementalFields } from "./IncrementalFields";
import { LoadFields } from "./LoadFields";
import { StepLimitFields, durationText } from "./LimitFields";
import { RunDateFields } from "./RunDateFields";
import { RUN_DATE, wallClockUse } from "./runDate";
import { EDITOR_KEY, Fold, InfoTip, ProgressBar, StatusIcon, Warnings, actionIcon, field, isResults, label, latestTab, statusText, type Patch } from "./shared";
import { outputNames } from "../../lib/sqlText";

export function NodePanel({
  job,
  node,
  status,
  running,
  onChange,
  onRun,
  onSelect,
  onDelete,
  onShowRun,
  taken,
}: {
  job: Job;
  taken: Map<string, string>;
  node: JobNode;
  status: NodeRunSummary | null;
  running: boolean;
  onChange: (patch: Patch<JobNode>) => void;
  onRun: () => void;
  onSelect: (id: string) => void;
  onDelete: () => void;
  /** Show the step's last run in Runs. */
  onShowRun?: () => void;
}) {
  const connections = useStore((s) => s.connections);
  const allTabs = useStore((s) => s.tabs);
  const queryTabs = useMemo(() => allTabs.filter(isQueryTab), [allTabs]);
  const output = useStore((s) => s.outputs.find((x) => x.tab_id === EDITOR_KEY(job.id, node.id) && x.active && x.state !== "evicted"));
  const [name, setName] = useState(node.name);
  /** The last name this panel gave the step. */
  const [sent, setSent] = useState(node.name);
  const rename = useEvent((name: string) => {
    setSent(name);
    onChange({ name });
  });
  // Renamed elsewhere (the assistant's version shown): the field shows that
  // name, or the name typed here would be checked and saved over it.
  const [seen, setSeen] = useState(node.name);
  if (seen !== node.name) {
    setSeen(node.name);
    if (node.name !== sent) setName(node.name);
  }
  const ups = upstreamOf(job, node.id).map((id) => job.nodes.find((n) => n.id === id)!).filter(Boolean);
  const downs = job.edges.filter((e) => e.from === node.id).map((e) => job.nodes.find((n) => n.id === e.to)!).filter(Boolean);
  // Known at once: format, this job's steps, other jobs' steps and named outputs.
  const localProblem =
    nameFormatProblem(name) ??
    (job.nodes.some((n) => n.id !== node.id && n.name.toLowerCase() === name.toLowerCase())
      ? "Another step of this job has this name"
      : taken.has(name.toLowerCase())
        ? `results.${name} is already used by ${taken.get(name.toLowerCase())}`
        : null);
  // Then the app (notebook cells' output names too), shortly after typing.
  const [remote, setRemote] = useState<{ name: string; user: string | null } | null>(null);
  useEffect(() => {
    if (localProblem || name === node.name) return;
    let live = true;
    const t = setTimeout(() => {
      api
        .outputNameUser(name, job.id)
        .then((user) => {
          if (!live) return;
          setRemote({ name, user });
          if (!user) rename(name);
        })
        .catch(() => {});
    }, 250);
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [name, localProblem, node.name, job.id, rename]);
  const nameProblem = localProblem ?? (remote?.name === name && remote.user ? `results.${name} is already used by ${remote.user}` : null);
  const results = connections.find(isResults);
  const runsOn = node.kind !== "query" || !node.connection_id ? results : connections.find((c) => c.id === node.connection_id);
  // Set to a connection that was deleted since: said so, not shown as Results (where it doesn't run).
  const connGone = node.kind === "query" && !!node.connection_id && connections.length > 0 && !runsOn;
  const others = connections.filter((c) => !isResults(c));
  const mentions = (u: JobNode) => outputNames(node.sql).some((n) => n.toLowerCase() === u.name.toLowerCase());

  const kind = STEP_ACTIONS.find((x) => x.kind === node.kind) ?? STEP_ACTIONS[0];
  const busy = status?.status === "running" || status?.status === "waiting";
  const chips = (list: JobNode[]) =>
    list.map((u) => (
      <button key={u.id} className="rounded border border-line bg-panel-2 px-1.5 font-mono text-[11px] text-fg hover:border-accent" onClick={() => onSelect(u.id)} title={`Select ${u.name}`}>
        {u.name}
      </button>
    ));

  return (
    <div className="space-y-3 p-3">
      <div className="flex items-start gap-2">
        <span className="mt-1.5">{actionIcon(node.kind)}</span>
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-1.5">
            <input
              id={`name-${node.id}`}
              aria-label="Step name"
              className={`${field} font-mono font-semibold ${nameProblem ? "border-danger" : ""}`}
              value={name}
              onChange={(e) => setName(e.target.value)}
              onBlur={() => {
                if (nameProblem) return setName(node.name);
                // Leaving the field (another step clicked): the new name is kept
                // now, not only after the check's pause, which leaving would cancel.
                if (!localProblem && name !== node.name) {
                  void api
                    .outputNameUser(name, job.id)
                    .then((user) => !user && rename(name))
                    .catch(() => {});
                }
              }}
            />
            <InfoTip text={`Later steps read its rows as results.${name || node.name}. Only this step makes that output, in the whole app.`} />
          </div>
          {nameProblem && (
            <div className="mt-0.5 text-[11px] text-danger">
              {nameProblem}. Kept: {node.name}
            </div>
          )}
        </div>
        <span className="mt-1.5 shrink-0 rounded border border-line px-1.5 text-[11px] text-muted" title={kind.title}>
          {KIND_WORD[node.kind]}
        </span>
        {busy ? (
          <button className="btn-ghost shrink-0 py-1 text-danger" onClick={() => void useJobs.getState().cancelStep(job.id, node.id)}>
            <Square size={12} /> Stop this step
          </button>
        ) : (
          <button className="icon-btn h-7 w-7 shrink-0" onClick={onRun} disabled={running} aria-label="Run step" title="Run only this step (the steps it reads must have run)">
            <Play size={13} />
          </button>
        )}
        <button className="icon-btn h-7 w-7 shrink-0" aria-label="Delete step" title="Delete step" onClick={onDelete}>
          <Trash2 size={13} />
        </button>
      </div>

      <div className="flex flex-wrap items-center gap-1 text-[11.5px] text-muted" aria-label="Runs after">
        {ups.length ? <>After {chips(ups)}</> : "Runs first"}
        {downs.length > 0 && <> · then {chips(downs)}</>}
      </div>

      {node.ai_sql && (
        <div className="flex items-center gap-1.5 text-[11.5px] text-muted">
          <span>Written by the AI</span>
          <InfoTip text="The AI wrote this step's SQL, so on DuckDB it runs in the AI's sandbox (no files, network or extensions) whoever runs the job. Changing the SQL makes it yours." />
          <button className="btn-ghost py-0 text-[11.5px]" title="Run this SQL as yours from now on: it can read files and the network on DuckDB" onClick={() => onChange({ ai_sql: false })}>
            Trust this SQL
          </button>
        </div>
      )}

      <Outcome job={job} node={node} status={status} output={output} onShowRun={onShowRun} />

      {node.kind === "query" ? (
        <>
          <div>
            <label className={label} htmlFor={`conn-${node.id}`}>
              Connection
            </label>
            <select
              id={`conn-${node.id}`}
              className={`${field} ${connGone ? "border-danger" : ""}`}
              value={connGone ? "__gone" : runsOn && runsOn !== results ? runsOn.id : ""}
              onChange={(e) => e.target.value !== "__gone" && onChange({ connection_id: e.target.value || null })}
            >
              {connGone && (
                <option value="__gone" disabled>
                  Deleted connection: choose one
                </option>
              )}
              <option value="">Results (DuckDB) · reads other steps</option>
              {others.map((c) => (
                <option key={c.id} value={c.id}>
                  {c.name}
                </option>
              ))}
            </select>
          </div>
          {runsOn === results && ups.length > 0 && (
            <div className="flex flex-wrap items-center gap-1 text-[11.5px]">
              <span className="text-muted">Reads</span>
              {ups.map((u) => (
                <button
                  key={u.id}
                  className={`font-mono hover:underline ${mentions(u) ? "text-accent" : "text-warning"}`}
                  title={mentions(u) ? `Uses results.${u.name}` : `Doesn't use results.${u.name} yet: click to add it`}
                  onClick={() => (mentions(u) ? onSelect(u.id) : onChange({ sql: node.sql.trim() ? `${node.sql.trimEnd()}\n-- results.${u.name}` : readSql([u.name]) }))}
                >
                  results.{u.name}
                </button>
              ))}
            </div>
          )}
          <div>
            <label className={label}>SQL</label>
            <CellEditor
              editorKey={EDITOR_KEY(job.id, node.id)}
              source={node.sql}
              connectionId={node.connection_id ?? results?.id ?? null}
              parts
              height={220}
              onResize={() => {}}
              onChange={(sql) => onChange({ sql })}
              onRun={onRun}
              onRunAdvance={onRun}
              onFocus={() => {}}
            />
            <WallClockHint sql={[node.sql, node.load_before_sql, node.load_after_sql].filter(Boolean).join("\n")} />
          </div>
        </>
      ) : (
        <RowsSection job={job} node={node} ups={ups} onChange={onChange} onSelect={onSelect} />
      )}

      {node.kind === "export" && <ExportFields job={job} node={node} onChange={onChange} />}
      {node.kind === "load" && <LoadFields job={job} node={node} onChange={onChange} part="main" />}

      <div className="border-t border-line pt-1">
        <Fold title="Advanced" summary={advancedSummary(node)}>
          <ActionPicker node={node} upstreams={ups.map((u) => u.name)} onChange={onChange} />
          {node.kind === "query" && (
            <div>
              <label className={label} htmlFor={`from-${node.id}`}>
                Copy SQL from a query tab
              </label>
              <select
                id={`from-${node.id}`}
                className={field}
                value=""
                disabled={!queryTabs.length}
                onChange={(e) => {
                  const found = queryTabs.find((x) => x.id === e.target.value);
                  if (!found) return;
                  const t = latestTab(found);
                  const apply = () => onChange({ sql: t.sql, connection_id: t.connection_id ?? null });
                  if (node.sql.trim() && node.sql !== t.sql)
                    useStore.getState().askConfirm({ title: `Replace the SQL of "${node.name}"?`, reasons: [`It gets the SQL and connection of "${t.title}".`], confirmLabel: "Replace", onConfirm: apply });
                  else apply();
                }}
              >
                <option value="">{queryTabs.length ? "Choose a tab…" : "No query tabs open"}</option>
                {queryTabs.map((t) => (
                  <option key={t.id} value={t.id}>
                    {t.title}
                  </option>
                ))}
              </select>
            </div>
          )}
          {node.kind === "load" && <LoadFields job={job} node={node} onChange={onChange} part="advanced" />}
          <IncrementalFields key={node.id} jobId={job.id} node={node} onChange={onChange} />
          <StepLimitFields job={job} node={node} onChange={onChange} />
          <RunDateFields job={job} node={node} />
        </Fold>
      </div>
    </div>
  );
}

/** A step's kind in a word, beside its name. */
const KIND_WORD: Record<JobNode["kind"], string> = { query: "Query", load: "Load", export: "Export" };

/** One line for the folded Advanced section: what is set there. */
export function advancedSummary(n: JobNode): string {
  const parts: string[] = [];
  if (n.load_before_sql?.trim()) parts.push("before SQL");
  if (n.load_after_sql?.trim()) parts.push("after SQL");
  if (n.incremental_column?.trim()) parts.push(`only new rows by ${n.incremental_column.trim()}`);
  if (n.limits?.timeout_secs != null) parts.push(n.limits.timeout_secs ? `time limit ${durationText(n.limits.timeout_secs)}` : "no time limit");
  if (n.limits?.retries != null) parts.push(`${n.limits.retries} ${n.limits.retries === 1 ? "retry" : "retries"}`);
  if (n.kind === "load" && n.load_insert_only) parts.push("INSERTs only");
  if (n.kind === "load" && (n.batch_rows || n.batch_kb)) parts.push("batch size");
  if (n.kind === "load" && n.load_empty_clears) parts.push("no rows empties the table");
  return parts.join(" · ");
}

/**
 * The step's last outcome, said only when there is something to say: an
 * error (with a link to that run), warnings and notices, progress; a
 * success as one line.
 */
function Outcome({ job, node, status, output, onShowRun }: { job: Job; node: JobNode; status: NodeRunSummary | null; output?: OutputInfo; onShowRun?: () => void }) {
  if (!status || !status.status || status.status === "pending") return null;
  const failed = status.status === "error";
  return (
    <div className={failed ? "rounded-md border border-danger/50 bg-danger/5 px-2 py-1.5" : ""} role={failed ? "alert" : undefined}>
      <div className="flex items-center gap-1.5 text-[11.5px]">
        <StatusIcon status={status.status} />
        <span className={`min-w-0 flex-1 whitespace-pre-wrap break-words ${failed ? "text-danger" : "text-muted"}`}>{statusText(status)}</span>
        {status.status === "success" && status.file && (
          <button
            className="btn-ghost shrink-0 py-0.5 text-[11.5px]"
            title={status.file}
            onClick={() => api.revealJobFile(job.id, node.id).catch((e) => useStore.getState().toast(toError(e).message, "error"))}
          >
            <FolderOpen size={12} /> Show file
          </button>
        )}
        {output && (
          <button className="btn-ghost shrink-0 py-0.5 text-[11.5px]" onClick={() => void openOutput(output)}>
            <Eye size={12} /> View output
          </button>
        )}
        {onShowRun && status.status !== "running" && status.status !== "waiting" && (
          <button className="btn-ghost shrink-0 py-0.5 text-[11.5px]" onClick={onShowRun}>
            See in Runs
          </button>
        )}
      </div>
      {status.status === "running" && status.progress && (
        <div className="mt-1.5">
          <ProgressBar p={status.progress} />
        </div>
      )}
      <Warnings warnings={status.warnings} className="mt-1.5" />
      {status.notices?.map((n, i) => (
        <div key={i} className="mt-1 flex items-start gap-1 text-[11.5px] text-accent">
          <Info size={12} className="mt-0.5 shrink-0" /> <span className="min-w-0 break-words">{n}</span>
        </div>
      ))}
    </div>
  );
}

/** SQL that reads today's date: a run late, made up or resumed later reads another day; `:run_date` doesn't. */
function WallClockHint({ sql }: { sql: string }) {
  const fn = wallClockUse(sql);
  if (!fn) return null;
  return (
    <div className="mt-1 flex items-start gap-1 rounded-md border border-warning/40 bg-warning/10 px-2 py-1 text-[11.5px]" role="note">
      <AlertTriangle size={12} className="mt-0.5 shrink-0 text-warning" />
      <span className="min-w-0 flex-1">
        Uses <code>{fn}</code>: a late run or a Resume reads the wrong day. Use <code>:{RUN_DATE}</code>.
      </span>
      <InfoTip text={`A run that starts late, a missed run made up later or a Resume the next day reads the day it runs, not the day it is for. :${RUN_DATE} is the date the run is for: Advanced shows what it is where this SQL runs.`} />
    </div>
  );
}

/** The one thing this step does, and a way to change it (clearing the old action's settings). */
function ActionPicker({ node, upstreams, onChange }: { node: JobNode; upstreams: string[]; onChange: (patch: Partial<JobNode>) => void }) {
  const cur = STEP_ACTIONS.find((a) => a.kind === node.kind) ?? STEP_ACTIONS[0];
  const pick = (kind: JobNode["kind"]) => {
    const next = STEP_ACTIONS.find((a) => a.kind === kind)!;
    const apply = () => onChange(changeAction(node, kind, upstreams));
    const lost = actionSettings(node);
    if (!lost.length) return apply();
    useStore.getState().askConfirm({
      title: `Change "${node.name}" to "${next.title}"?`,
      reasons: [`A step does one thing. ${lost.join(", ").replace(/^./, (c) => c.toUpperCase())} will be removed.`, "To keep this action too, add another step after this one instead."],
      confirmLabel: "Change action",
      onConfirm: apply,
    });
  };
  return (
    <section aria-label="Action" className="flex items-center gap-2 rounded-md border border-accent/40 bg-accent/5 px-2 py-1.5" title={cur.hint}>
      {actionIcon(node.kind)}
      <div className="min-w-0 flex-1 truncate text-[12.5px] font-semibold">{cur.title}</div>
      <select aria-label="Change action" className="w-auto shrink-0 rounded-md border border-line bg-bg px-1.5 py-0.5 text-[11.5px]" value="" onChange={(e) => e.target.value && pick(e.target.value as JobNode["kind"])}>
        <option value="">Change…</option>
        {STEP_ACTIONS.filter((a) => a.kind !== node.kind).map((a) => (
          <option key={a.kind} value={a.kind}>
            {a.title}
          </option>
        ))}
      </select>
    </section>
  );
}

/** Rows a load/export step writes: all rows of its upstream step, or a DuckDB query. */
function RowsSection({ job, node, ups, onChange, onSelect }: { job: Job; node: JobNode; ups: JobNode[]; onChange: (patch: Partial<JobNode>) => void; onSelect: (id: string) => void }) {
  const names = ups.map((u) => u.name);
  const results = useStore((s) => s.connections.find(isResults));
  const plain = usesDefaultRows(node, names);
  const [editing, setEditing] = useState(!plain);
  const what = node.kind === "load" ? "load" : "save";
  return (
    <section aria-label="Rows" className="space-y-1.5">
      <div className={label}>Rows to {what}</div>
      {!ups.length && !node.sql.trim() && (
        <div className="flex items-start gap-1 text-[11.5px] text-warning">
          <AlertTriangle size={12} className="mt-0.5 shrink-0" /> Link an upstream step (drag its ● handle onto this one), or write SQL that selects the rows.
        </div>
      )}
      {!editing && ups.length > 0 ? (
        <div className="flex items-center gap-2 rounded-md border border-line px-2 py-1.5 text-[12px]">
          <span className="min-w-0 flex-1">
            All rows of{" "}
            <button className="font-mono text-accent hover:underline" onClick={() => onSelect(ups[0].id)}>
              results.{ups[0].name}
            </button>
            {ups.length > 1 && <InfoTip className="ml-1" text="The first step it runs after. To combine several, filter or reshape with SQL." />}
          </span>
          <button className="btn-ghost shrink-0 py-0.5 text-[11.5px]" onClick={() => (setEditing(true), onChange({ sql: node.sql.trim() ? node.sql : readSql(names) }))}>
            Filter or reshape with SQL…
          </button>
        </div>
      ) : (
        <div>
          <div className="mb-1 flex items-center gap-2 text-[11px] text-muted">
            <span className="flex flex-1 items-center gap-1">
              DuckDB SQL <InfoTip text="Runs in DataBrain's DuckDB, where the steps it runs after are results.<step>." />
            </span>
            {ups.length > 0 && (
              <button className="btn-ghost py-0 text-[11px]" onClick={() => (setEditing(false), onChange({ sql: "" }))}>
                Use all rows of results.{ups[0].name}
              </button>
            )}
          </div>
          <CellEditor
            editorKey={EDITOR_KEY(job.id, node.id)}
            source={node.sql}
            connectionId={results?.id ?? null}
            height={160}
            onResize={() => {}}
            onChange={(sql) => onChange({ sql })}
            onRun={() => {}}
            onRunAdvance={() => {}}
            onFocus={() => {}}
          />
        </div>
      )}
    </section>
  );
}
