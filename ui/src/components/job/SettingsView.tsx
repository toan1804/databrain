// Schedule & Settings: when the job runs, as one sentence with Change…, and
// the options most jobs never change, folded: run after, parameters,
// limits, and how to run it from a terminal.
import { useState } from "react";
import { Copy } from "lucide-react";
import type { Job, RunParams } from "../../lib/types";
import { scheduleSentence } from "../../lib/jobGraph";
import { useStore } from "../../store";
import { useJobs } from "../../jobsStore";
import { JobParams, paramsSummary, usesRunDate } from "./JobParams";
import { JobLimits, limitsSummary } from "./LimitFields";
import { NextRun, RunAfterField, ScheduleEditor, SignInWarning } from "./ScheduleSection";
import { RUN_DATE, today } from "./runDate";
import { Fold, applyPatch, type Patch } from "./shared";

/** The command that runs the job from a terminal. */
export function terminalCommand(job: Job, names: string[], setName?: string): string {
  const quoted = `"${job.name.replace(/(["\\$`])/g, "\\$1")}"`;
  return `dbr jobs run ${quoted}${setName ? ` --set "${setName}"` : ""}${usesRunDate(names) ? ` --param ${RUN_DATE}=${today()}` : ""}`;
}

export function SettingsView({
  job,
  nextRunAt,
  paramNames,
  onChange,
  onRunWith,
}: {
  job: Job;
  nextRunAt: number | null;
  /** `:name` parameters the job's SQL uses. */
  paramNames: string[];
  onChange: (patch: Patch<Job>) => void;
  onRunWith: (p: RunParams) => void;
}) {
  const s = job.schedule;
  const [editing, setEditing] = useState(false);
  const jobs = useJobs((st) => st.jobs);
  const setName = useStore((st) => st.paramSets.find((p) => p.id === job.param_set)?.name);
  const after = (s.after_jobs ?? []).map((id) => jobs.find((j) => j.id === id)?.name).filter((n): n is string => !!n);
  const toggle = (enabled: boolean) => onChange({ schedule: { ...s, enabled } });
  const command = terminalCommand(job, paramNames, setName);
  const copy = () => void navigator.clipboard?.writeText(command).then(() => useStore.getState().toast("Copied", "success"));
  return (
    <div className="mx-auto max-w-3xl space-y-3 p-4 text-[12.5px]">
      <section className="rounded-lg border border-line bg-panel" aria-label="When it runs">
        <div className="flex items-center gap-3 px-4 py-3">
          <button
            role="switch"
            aria-checked={s.enabled}
            aria-label="Run on a schedule"
            className={`relative h-[18px] w-8 shrink-0 rounded-full transition-colors ${s.enabled ? "bg-accent" : "bg-line"}`}
            onClick={() => toggle(!s.enabled)}
          >
            <span className={`absolute top-[2px] h-[14px] w-[14px] rounded-full bg-white transition-all ${s.enabled ? "left-[16px]" : "left-[2px]"}`} />
          </button>
          <div className="min-w-0 flex-1">
            <div className="text-[15px] font-semibold">{scheduleSentence(s)}</div>
            {s.enabled && (
              <div className="truncate text-[12px] text-muted">
                {s.time_zone?.trim() || "This computer's time zone"} · <NextRun job={job} nextRunAt={nextRunAt} />
              </div>
            )}
          </div>
          {editing ? (
            <button className="btn-primary py-1" onClick={() => setEditing(false)}>
              Done
            </button>
          ) : (
            <button
              className="btn-ghost border border-line py-1"
              onClick={() => {
                if (!s.enabled) toggle(true);
                setEditing(true);
              }}
            >
              {s.enabled ? "Change…" : "Set a schedule…"}
            </button>
          )}
        </div>
        {editing && (
          <div className="border-t border-line px-4 py-3">
            <ScheduleEditor job={job} onChange={onChange} />
          </div>
        )}
        <div className="px-4 pb-3 empty:hidden">
          <SignInWarning job={job} />
        </div>
      </section>

      <div className="divide-y divide-line rounded-lg border border-line bg-panel px-3">
        <Fold title="Run after" summary={after.length ? after.join(", ") : "Off"}>
          <RunAfterField job={job} onChange={onChange} />
        </Fold>
        <Fold title="Parameters" summary={paramsSummary(job, paramNames, setName)}>
          <JobParams job={job} names={paramNames} onChange={(p) => onChange((j) => applyPatch(j, p))} onRunWith={onRunWith} />
        </Fold>
        <Fold title="Limits" summary={limitsSummary(job.limits)}>
          <JobLimits job={job} onChange={onChange} />
        </Fold>
        <Fold title="Run from the terminal">
          <div className="flex items-center gap-2 rounded-md bg-panel-2 px-2.5 py-1.5 font-mono text-[12px]">
            <span className="min-w-0 flex-1 truncate" title={command}>
              {command}
            </span>
            <button className="btn-ghost shrink-0 py-0.5 text-[11.5px]" onClick={copy} aria-label="Copy the command">
              <Copy size={12} /> Copy
            </button>
          </div>
        </Fold>
      </div>
    </div>
  );
}
