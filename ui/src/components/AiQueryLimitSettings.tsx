import { useEffect, useState } from "react";
import { api } from "../lib/api";

/** Setting: stop a query the assistant or an MCP client runs after this many seconds (0 = no limit). */
export const AI_QUERY_TIME_LIMIT_SETTING = "ai_query_time_limit_secs";
/** The default, in minutes (the backend's `AI_QUERY_TIME_LIMIT_DEFAULT_SECS`). */
export const AI_QUERY_TIME_LIMIT_DEFAULT_MINUTES = 10;
/** Bounds of the limit, in minutes: 1 min to 24 h. */
export const AI_QUERY_TIME_LIMIT_MAX_MINUTES = 1440;

/** Whole minutes from 1 to 24 h, or null. */
export function parseLimitMinutes(text: string): number | null {
  const t = text.trim();
  if (!/^\d+$/.test(t)) return null;
  const n = Number(t);
  return n >= 1 && n <= AI_QUERY_TIME_LIMIT_MAX_MINUTES ? n : null;
}

/** The saved value (seconds) as the field shows it: off for 0, else whole minutes (at least 1). */
export function limitFromSetting(v: unknown): { on: boolean; minutes: number } {
  if (typeof v !== "number" || !Number.isFinite(v)) return { on: true, minutes: AI_QUERY_TIME_LIMIT_DEFAULT_MINUTES };
  if (v <= 0) return { on: false, minutes: AI_QUERY_TIME_LIMIT_DEFAULT_MINUTES };
  return { on: true, minutes: Math.min(AI_QUERY_TIME_LIMIT_MAX_MINUTES, Math.max(1, Math.round(v / 60))) };
}

/** `ai_query_time_limit_secs`: the query time limit for the assistant and MCP clients. */
export function AiQueryLimitSettings() {
  const [on, setOn] = useState(true);
  const [text, setText] = useState(String(AI_QUERY_TIME_LIMIT_DEFAULT_MINUTES));
  useEffect(() => {
    api
      .getSettings()
      .then((s) => {
        if (!(AI_QUERY_TIME_LIMIT_SETTING in s)) return;
        const l = limitFromSetting(s[AI_QUERY_TIME_LIMIT_SETTING]);
        setOn(l.on);
        setText(String(l.minutes));
      })
      .catch(() => {});
  }, []);
  const minutes = parseLimitMinutes(text);
  const valid = minutes !== null;
  const save = (secs: number) => void api.setSetting(AI_QUERY_TIME_LIMIT_SETTING, secs).catch(() => {});
  return (
    <div className="space-y-1 pt-3">
      <h3 className="text-[13px] font-medium">Assistant and MCP queries</h3>
      <label className="flex items-center gap-2 text-[12px]">
        <input
          type="checkbox"
          checked={on}
          onChange={(e) => {
            setOn(e.target.checked);
            save(e.target.checked ? (minutes ?? AI_QUERY_TIME_LIMIT_DEFAULT_MINUTES) * 60 : 0);
          }}
        />
        Query time limit for the assistant and MCP clients
        <input
          aria-label="Query time limit for the assistant and MCP clients (minutes)"
          className={`field h-7 w-20 py-0 ${valid || !on ? "" : "border-danger"}`}
          inputMode="numeric"
          disabled={!on}
          value={text}
          aria-invalid={on && !valid}
          onChange={(e) => {
            setText(e.target.value);
            const m = parseLimitMinutes(e.target.value);
            if (m !== null) save(m * 60);
          }}
        />
        min
      </label>
      <p className="text-[11.5px] text-muted">
        A query the assistant or an MCP client runs is stopped on the server after this long, and the assistant is told to narrow it or ask you to
        raise the limit; Stop still stops it sooner. Your own queries are not limited. Unchecked: no limit. 1–1440 minutes, default 10.
      </p>
    </div>
  );
}
