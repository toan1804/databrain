import { api, isTauri, toError } from "../lib/api";
import type { ConnectionJobStep } from "../lib/bindings/ConnectionJobStep";
import { useStore } from "../store";
import { useJobs } from "../jobsStore";

/** At most this many steps are named in a confirmation; the rest are counted. */
const NAMED = 5;

/** `Daily revenue · orders, …` for a confirmation. */
export function stepList(steps: ConnectionJobStep[]): string {
  const names = steps.slice(0, NAMED).map((s) => `${s.job_name} · ${s.step_name}`);
  const more = steps.length - names.length;
  return names.join(", ") + (more > 0 ? ` and ${more} more` : "");
}

/** The delete confirmation's line about the job steps that use the connection (none: `null`). */
export async function jobStepsUsing(connectionId: string): Promise<string | null> {
  if (!isTauri()) return null;
  const steps = await api.connectionJobSteps(connectionId).catch(() => [] as ConnectionJobStep[]);
  if (!steps.length) return null;
  return `${steps.length === 1 ? "A job step uses" : `${steps.length} job steps use`} it and will fail until changed: ${stepList(steps)}.`;
}

/**
 * Connection `id` was renamed from `oldName`: when job steps' parts still
 * name it so (`@oldName`), offer to make them name it anew.
 */
export async function offerPartRename(id: string, oldName: string): Promise<void> {
  if (!isTauri()) return;
  const st = useStore.getState();
  const steps = await api.renameJobPartRefs(id, oldName, false).catch(() => [] as ConnectionJobStep[]);
  if (!steps.length) return;
  const name = st.connections.find((c) => c.id === id)?.name ?? "";
  st.askConfirm({
    title: `Update the job steps that name @${oldName}?`,
    reasons: [
      `${steps.length === 1 ? "A job step reads" : `${steps.length} job steps read`} this connection as @${oldName} in a query over several connections: ${stepList(steps)}.`,
      `Their SQL will name it "${name}". Left as it is, they fail at their next run.`,
    ],
    confirmLabel: "Update",
    onConfirm: async () => {
      try {
        const done = await api.renameJobPartRefs(id, oldName, true);
        // Open job tabs show the saved version (or ask, with edits of their own).
        for (const job of new Set(done.map((s) => s.job_id))) window.dispatchEvent(new CustomEvent("db:job-changed", { detail: { id: job } }));
        void useJobs.getState().refresh().catch(() => {});
        const left = steps.length - done.length;
        const st = useStore.getState();
        if (left > 0)
          st.toast(`Updated ${done.length} of ${steps.length} job steps: ${left} changed meanwhile and still name @${oldName}. Save them, then rename again.`, "error");
        else st.toast(`Updated ${done.length} job step${done.length === 1 ? "" : "s"}`, "success");
      } catch (e) {
        useStore.getState().toast(toError(e).message, "error");
      }
    },
  });
}
