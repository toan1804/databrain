// The job's `:name` values: a saved set, values of its own over it, and
// "Run with" another set. `:run_date` / `:run_time` are the runner's.
import { useEffect, useState } from "react";
import { api } from "../../lib/api";
import type { ConnectorKind, Job, ParamValue, RunParams } from "../../lib/types";
import { useStore } from "../../store";
import { WATERMARK, isIncremental } from "./IncrementalFields";
import { RUN_DATE, RUN_TIME, isRunMoment } from "./runDate";
import { InfoTip, field } from "./shared";

/** `:name` parameters the job's SQL uses (step SQL, load before/after SQL), in order. */
export function useJobParamNames(job: Job): string[] {
  const connections = useStore((s) => s.connections);
  const [names, setNames] = useState<string[]>([]);
  useEffect(() => {
    let alive = true;
    const kindOf = (id: string | null | undefined): ConnectorKind => (connections.find((c) => c.id === id)?.config.kind ?? "duckdb") as ConnectorKind;
    // [kind, sql, incremental]: an incremental step's `:watermark` is its mark, not a job parameter.
    const texts: [ConnectorKind, string, boolean][] = [];
    for (const n of job.nodes) {
      const incremental = isIncremental(n);
      texts.push([n.kind === "query" ? kindOf(n.connection_id) : "duckdb", n.sql, incremental]);
      for (const extra of [n.load_before_sql, n.load_after_sql]) if (extra) texts.push([kindOf(n.target_connection_id), extra, incremental]);
    }
    const t = setTimeout(() => {
      const withParams = texts.filter(([, sql]) => sql.includes(":") || sql.includes("&"));
      Promise.all(withParams.map(([k, sql]) => api.sqlParameters(k, sql).catch(() => [])))
        .then((all) => alive && setNames([...new Set(all.flatMap((ps, i) => ps.map((p) => p.name).filter((n) => !(withParams[i][2] && n.toLowerCase() === WATERMARK))))]))
        .catch(() => {});
    }, 300);
    return () => {
      alive = false;
      clearTimeout(t);
    };
  }, [job.nodes, connections]);
  return names;
}

/** The job's SQL uses `:run_date` or `:run_time`. */
export const usesRunDate = (names: string[]) => names.some(isRunMoment);

/** One line for the folded section: `:region = APAC · set "Prod"`. */
export function paramsSummary(job: Job, names: string[], setName?: string): string {
  const own = Object.entries(job.params ?? {}).filter((e): e is [string, ParamValue] => !!e[1]?.value);
  const parts = own.map(([n, v]) => `:${n} = ${v.value}`);
  if (setName) parts.push(`set "${setName}"`);
  if (parts.length) return parts.join(" · ");
  const asked = names.filter((n) => !isRunMoment(n));
  return asked.length ? `${asked.length} without a value` : "None";
}

export function JobParams({ job, names, onChange, onRunWith }: { job: Job; names: string[]; onChange: (patch: Partial<Job>) => void; onRunWith: (p: RunParams) => void }) {
  // `:run_date` / `:run_time` are filled by the runner, not typed here.
  const asked = names.filter((n) => !isRunMoment(n));
  const runDate = usesRunDate(names);
  const sets = useStore((s) => s.paramSets);
  useEffect(() => {
    void useStore.getState().loadParamSets();
  }, []);
  const own = job.params ?? {};
  const set = sets.find((s) => s.id === job.param_set);
  const missingSet = !!job.param_set && !set && sets.length > 0;
  const setValue = (n: string, value: string) => {
    const next: Record<string, ParamValue> = Object.fromEntries(Object.entries(own).filter((e): e is [string, ParamValue] => !!e[1]));
    if (value.trim()) next[n] = { ...next[n], value };
    else delete next[n];
    onChange({ params: next });
  };
  if (!asked.length && !runDate && !Object.keys(own).length && !job.param_set) return <div className="text-[12px] text-muted">The job's SQL has no :name parameters.</div>;
  return (
    <div className="space-y-2" aria-label="Parameters">
      <div className="flex items-center gap-2">
        <select className={`${field} min-w-0 flex-1`} aria-label="Parameter set of the job" value={job.param_set ?? ""} onChange={(e) => onChange({ param_set: e.target.value || undefined })}>
          <option value="">No parameter set</option>
          {sets.map((s) => (
            <option key={s.id} value={s.id}>
              {s.name}
            </option>
          ))}
        </select>
        {sets.length > 0 && (
          <select className={`${field} w-auto`} aria-label="Run with another parameter set" value="" onChange={(e) => e.target.value && onRunWith({ set: e.target.value })}>
            <option value="">Run with…</option>
            {sets.map((s) => (
              <option key={s.id} value={s.id}>
                {s.name}
              </option>
            ))}
          </select>
        )}
        <InfoTip text="Every run, scheduled ones too, fills the steps' :name with these values. A value typed here wins over the set's. Run with… runs once with another set; the job keeps its own." />
      </div>
      {missingSet && <div className="text-[11.5px] text-danger">The job's parameter set was deleted: choose another, or runs fail.</div>}
      {asked.map((n) => {
        const fromSet = set?.values[n]?.value;
        const mine = own[n]?.value ?? "";
        return (
          <div key={n} className="flex items-center gap-2">
            <label className="w-28 shrink-0 truncate font-mono text-[12px] text-accent" htmlFor={`jp-${n}`}>
              :{n}
            </label>
            <input
              id={`jp-${n}`}
              className={`${field} font-mono ${!mine && !fromSet ? "border-dashed border-warning" : ""}`}
              placeholder={fromSet ? `${fromSet} (from ${set!.name})` : "needs a value"}
              value={mine}
              onChange={(e) => setValue(n, e.target.value)}
            />
          </div>
        );
      })}
      {runDate && (
        <div className="flex items-center gap-2 text-[12px]" aria-label="Run date">
          <span className="w-28 shrink-0 font-mono text-accent">:{RUN_DATE}</span>
          <span className="text-muted">set by each run</span>
          <InfoTip
            text={`:${RUN_DATE} / :${RUN_TIME} are the date (and time) a run is for, in the job's time zone. A scheduled run gets its scheduled time however late it starts, each missed run its own, a Resume the day it resumes, a run after another job that job's, a run by hand today. Runs → Run for a date… runs it for another day.`}
          />
        </div>
      )}
    </div>
  );
}
