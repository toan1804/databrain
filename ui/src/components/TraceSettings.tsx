import { useEffect, useState } from "react";
import { api } from "../lib/api";

/** Setting: keep a trace of each statement (the backend's `TRACE_SETTING`); on unless set to false. */
export const TRACE_SETTING = "trace_enabled";

/** Saved value → checkbox: anything but `false` is on. */
export function traceOn(v: unknown): boolean {
  return v !== false;
}

/** Settings → Queries: whether statements keep a trace (where their time went). */
export function TraceSettings() {
  const [on, setOn] = useState(true);
  useEffect(() => {
    api
      .getSettings()
      .then((s) => setOn(traceOn(s[TRACE_SETTING])))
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
    </div>
  );
}
