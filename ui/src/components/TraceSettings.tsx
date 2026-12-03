import { useEffect, useState } from "react";
import { api } from "../lib/api";

/** Setting: keep a trace of each statement (the backend's `TRACE_SETTING`); on unless set to false. */
export const TRACE_SETTING = "trace_enabled";
/** Setting: read each session's id on the server when it opens (`TRACE_SESSION_IDS_SETTING`); off unless true. */
export const TRACE_SESSION_IDS_SETTING = "trace_session_ids";

/** Saved value → checkbox: anything but `false` is on. */
export function traceOn(v: unknown): boolean {
  return v !== false;
}

/** Settings → Queries: whether statements keep a trace (where their time went). */
export function TraceSettings() {
  const [on, setOn] = useState(true);
  const [ids, setIds] = useState(false);
  useEffect(() => {
    api
      .getSettings()
      .then((s) => {
        setOn(traceOn(s[TRACE_SETTING]));
        setIds(s[TRACE_SESSION_IDS_SETTING] === true);
      })
      .catch(() => {});
  }, []);
  return (
    <div className="space-y-1 pt-3">
      <h3 className="text-[13px] font-medium">Traces</h3>
      <label className="flex items-center gap-2 text-[12px]">
        <input
          type="checkbox"
          checked={on}
          onChange={(e) => {
            setOn(e.target.checked);
            void api.setSetting(TRACE_SETTING, e.target.checked).catch(() => {});
          }}
        />
        Trace queries
      </label>
      <p className="text-[11.5px] text-muted">
        Keeps where each statement's time went (getting the session, on the server, fetching, stopping) with its History entry: open it from the
        Messages tab or an entry's menu in History. Only times and counts are kept, never the SQL, errors or values. Applies to queries started
        after the change, in the app, MCP clients and scheduled jobs.
      </p>
      <label className="flex items-center gap-2 text-[12px]">
        <input
          type="checkbox"
          checked={ids}
          disabled={!on}
          onChange={(e) => {
            setIds(e.target.checked);
            void api.setSetting(TRACE_SESSION_IDS_SETTING, e.target.checked).catch(() => {});
          }}
        />
        Find runs again on the server
      </label>
      <p className="text-[11.5px] text-muted">
        Reads each session's id on the server when it opens, so the server's own statistics for a run can be found after its session closed.
        Costs one small query per new session on PostgreSQL, Redshift, MySQL, MariaDB, SQL Server and Oracle. Off: the id is read only when you
        ask for a run's server details, while its session is still open.
      </p>
    </div>
  );
}
