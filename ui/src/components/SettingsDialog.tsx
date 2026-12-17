import { useEffect, useMemo, useState } from "react";
import { useEvent } from "../lib/hooks";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { AlertCircle, Bot, Braces, Database, Check, Copy, Download, Globe, KeyRound, Loader2, LogOut, Plug, Plus, RefreshCw, ScrollText, Server, ShieldCheck, Terminal, Trash2, Timer, Palette, Workflow } from "lucide-react";
import { api, toError } from "../lib/api";
import type { TerminalLaunch, TerminalOption, TerminalSetting, CredentialStoreKind, CredentialStoreView, KiroStatus, ProviderAuth, ProviderKind, ProviderView } from "../lib/types";
import { useStore } from "../store";
import { useAi } from "../aiStore";
import { ComboInput, Modal } from "./ui";
import { AiQueryLimitSettings } from "./AiQueryLimitSettings";
import { TraceSettings } from "./TraceSettings";
import { AiAuditLog } from "./AiAuditLog";
import { AppearanceSettings } from "./AppearanceSettings";
import { EditorSettings } from "./EditorSettings";
import { UsageDetails } from "./ProviderUsage";
import { DuckdbEngineSettings } from "./DuckdbEngine";
import { UpdateSettings } from "./UpdateBanner";
import { BackgroundJobsSettings } from "./BackgroundJobsSettings";
import { DbrCommandSettings } from "./DbrCommandSettings";
import { ResultsMemorySettings } from "./ResultsMemorySettings";

export type ProviderSpec = {
  kind: ProviderKind;
  label: string;
  base: string;
  auth: ProviderAuth[];
  model: string;
  hint?: string;
  /** A platform's address field (its workspace or account), when it isn't a base URL. */
  address?: { label: string; placeholder: string };
  /** What the platform calls the token in the API key field. */
  key?: { label: string; placeholder: string };
  /** Ways into the platform (the first is the default): each adds its path to the address. */
  routes?: ProviderRoute[];
};

export type ProviderRoute = { label: string; path: string; model: string; modelLabel: string; note?: string };

/** The address as typed and the route its path picks (a pasted gateway URL picks the gateway). */
export function splitRoute(spec: ProviderSpec, base: string): { address: string; route: number } {
  const t = base.trim().replace(/\/+$/, "");
  const i = spec.routes?.findIndex((r) => r.path && t.toLowerCase().endsWith(r.path.toLowerCase())) ?? -1;
  if (i < 0 || !spec.routes) return { address: base, route: 0 };
  return { address: t.slice(0, t.length - spec.routes[i].path.length), route: i };
}

export const PROVIDER_KINDS: ProviderSpec[] = [
  {
    kind: "kiro",
    label: "Kiro",
    base: "",
    auth: ["kiro_browser", "api_key"],
    model: "auto",
    hint: "Uses your Kiro subscription through kiro-cli. Sign in with the browser (Builder ID, GitHub, Google, IAM Identity Center) or use a Kiro API key (ksk_…, Pro plans).",
  },
  { kind: "openai", label: "OpenAI", base: "https://api.openai.com/v1", auth: ["api_key"], model: "gpt-4.1" },
  { kind: "anthropic", label: "Anthropic", base: "https://api.anthropic.com/v1", auth: ["api_key"], model: "claude-sonnet-4-5" },
  { kind: "gemini", label: "Google Gemini", base: "https://generativelanguage.googleapis.com/v1beta", auth: ["api_key", "google_adc"], model: "gemini-2.5-pro" },
  {
    kind: "azure_openai",
    label: "Azure OpenAI",
    base: "",
    auth: ["api_key", "azure_cli"],
    model: "",
    hint: "Endpoint like https://myres.openai.azure.com. The model is your deployment name.",
  },
  {
    kind: "openrouter",
    label: "OpenRouter",
    base: "https://openrouter.ai/api/v1",
    auth: ["browser_openrouter", "api_key"],
    model: "anthropic/claude-sonnet-4.5",
    hint: "Sign in with your browser — no key copy/paste needed. Gives access to most hosted models.",
  },
  {
    kind: "databricks",
    label: "Databricks",
    base: "",
    auth: ["api_key"],
    model: "databricks-claude-sonnet-4-5",
    hint: "Models served in your Databricks workspace (Foundation Model APIs and external models), so prompts stay in your account. The model is the serving endpoint's name.",
    address: { label: "Workspace URL (required)", placeholder: "https://dbc-1234abcd-5678.cloud.databricks.com" },
    key: { label: "Personal access token", placeholder: "dapi… (User settings → Developer → Access tokens)" },
    routes: [
      { label: "Model serving endpoints", path: "", model: "databricks-claude-sonnet-4-5", modelLabel: "Default model (serving endpoint)" },
      {
        label: "Unity Gateway",
        path: "/ai-gateway/mlflow/v1",
        model: "system.ai.claude-sonnet-4-5",
        modelLabel: "Default model (model service)",
        note: "For workspaces that govern models in Unity Gateway. Models are model services named catalog.schema.service; the list shows system.ai and the schemas of the models set here. Your user needs EXECUTE on the model service.",
      },
    ],
  },
  {
    kind: "snowflake_cortex",
    label: "Snowflake Cortex",
    base: "",
    auth: ["api_key"],
    model: "claude-sonnet-4-5",
    hint: "Models run inside your Snowflake account (Cortex REST API), so prompts stay there. Your default role needs SNOWFLAKE.CORTEX_USER. The assistant needs a Claude or OpenAI model (claude-…, openai-…); other models can't call tools but can do inline edits.",
    address: { label: "Account (required)", placeholder: "myorg-myaccount or https://myorg-myaccount.snowflakecomputing.com" },
    key: { label: "Programmatic access token", placeholder: "Snowsight → Settings → Authentication → Programmatic access tokens" },
    routes: [
      { label: "Cortex REST API", path: "", model: "claude-sonnet-4-5", modelLabel: "Default model" },
      {
        label: "Cortex AI Gateway",
        path: "/api/v2/aigateways/SNOWFLAKE/v1",
        model: "claude-sonnet-4-5",
        modelLabel: "Default model",
        note: "For accounts that send AI traffic through the gateway (its traces, cost attribution and budgets). Your user needs USAGE on the gateway and access to the model. With private connectivity, enter the host DESCRIBE AI GATEWAY SNOWFLAKE shows.",
      },
    ],
  },
  { kind: "ollama", label: "Ollama (local)", base: "http://localhost:11434/v1", auth: ["none"], model: "qwen2.5-coder:14b" },
  { kind: "lm_studio", label: "LM Studio (local)", base: "http://localhost:1234/v1", auth: ["none"], model: "" },
  {
    kind: "openai_compatible",
    label: "OpenAI-compatible",
    base: "",
    auth: ["api_key", "none"],
    model: "",
    hint: "vLLM, LiteLLM, Groq, Together, DeepSeek, Mistral, llama.cpp server…",
  },
];

const AUTH_LABEL: Record<ProviderAuth, string> = {
  api_key: "API key",
  browser_openrouter: "Browser sign-in",
  azure_cli: "Azure CLI (az login)",
  google_adc: "Google ADC (gcloud)",
  kiro_browser: "Browser sign-in",
  none: "No auth",
};

export function SettingsDialog() {
  const open = useStore((s) => s.settingsOpen);
  const setOpen = useStore((s) => s.setSettingsOpen);
  const [section, setSection] = useState<"providers" | "appearance" | "editor" | "queries" | "duckdb" | "terminal" | "security" | "mcp" | "audit" | "updates" | "jobs">("providers");
  const focusProvider = useAi((s) => s.settingsProvider);
  useEffect(() => {
    if (focusProvider) setSection("providers");
  }, [focusProvider]);
  if (!open) return null;
  const item = (id: typeof section, icon: React.ReactNode, label: string) => (
    <button
      onClick={() => setSection(id)}
      aria-pressed={section === id}
      className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] ${section === id ? "bg-hover" : "text-muted hover:text-fg"}`}
    >
      {icon}
      {label}
    </button>
  );
  return (
    <Modal title="Settings" onClose={() => setOpen(false)} width={820}>
      <div className="flex min-h-[460px] gap-4">
        <div className="w-40 shrink-0 space-y-0.5">
          {item("providers", <Bot size={14} />, "AI providers")}
          {item("appearance", <Palette size={14} />, "Appearance")}
          {item("editor", <Braces size={14} />, "Editor")}
          {item("queries", <Timer size={14} />, "Queries")}
          {item("jobs", <Workflow size={14} />, "Jobs")}
          {item("duckdb", <Database size={14} />, "DuckDB engine")}
          {item("terminal", <Terminal size={14} />, "Terminal")}
          {item("security", <ShieldCheck size={14} />, "Passwords")}
          {item("mcp", <Plug size={14} />, "MCP")}
          {item("audit", <ScrollText size={14} />, "AI audit log")}
          {item("updates", <Download size={14} />, "Updates and logs")}
        </div>
        <div className="min-w-0 flex-1">
          {section === "providers" && <Providers />}
          {section === "appearance" && <AppearanceSettings />}
          {section === "editor" && <EditorSettings />}
          {section === "queries" && <Queries />}
          {section === "jobs" && <BackgroundJobsSettings />}
          {section === "duckdb" && <DuckdbEngineSettings />}
          {section === "terminal" && (
            <>
              <DbrCommandSettings />
              <TerminalSettings />
            </>
          )}
          {section === "security" && <CredentialStore />}
          {section === "mcp" && <Mcp />}
          {section === "audit" && <AiAuditLog />}
          {section === "updates" && <UpdateSettings />}
        </div>
      </div>
    </Modal>
  );
}

function Queries() {
  const seconds = useStore((s) => s.slowQuerySeconds);
  const setSeconds = useStore((s) => s.setSlowQuerySeconds);
  const [text, setText] = useState(String(seconds));
  const n = Number(text);
  const valid = text.trim() !== "" && Number.isInteger(n) && n >= 0 && n <= 86_400;
  return (
    <div className="max-w-md space-y-2 text-[12.5px]">
      <h3 className="text-[13px] font-medium">Slow queries</h3>
      <label htmlFor="slow-query-seconds" className="block text-[12px] text-muted">
        Show tips for queries running longer than (seconds)
      </label>
      <div className="flex items-center gap-2">
        <input
          id="slow-query-seconds"
          className={`field w-28 ${valid ? "" : "border-danger"}`}
          inputMode="numeric"
          value={text}
          aria-invalid={!valid}
          onChange={(e) => {
            setText(e.target.value);
            const v = Number(e.target.value);
            if (e.target.value.trim() !== "" && Number.isInteger(v) && v >= 0 && v <= 86_400) setSeconds(v);
          }}
        />
        <span className="text-muted">{n === 0 && valid ? "tips off" : valid ? `= ${n >= 60 ? `${+(n / 60).toFixed(1)} min` : `${n} s`}` : "0–86400"}</span>
      </div>
      <p className="text-[11.5px] text-muted">
        When a query is still running after this long, DataBrain reads the indexes, partitions and cluster keys of its tables on a separate
        connection session (the query keeps running) and lists ways to make it cheaper above the result. Faster queries get no tips. 0 turns
        tips off.
      </p>
      <AiQueryLimitSettings />
      <TraceSettings />
      <ConnectTimeout />
      <IdleDisconnect />
      <ResultsMemorySettings />
      <h3 className="pt-3 text-[13px] font-medium">History</h3>
      <HistoryRetention
        setting="history_retention_days"
        label="Delete queries older than"
        hint="Checked at start and every few hours; the results those queries produced are deleted with them (pinned outputs and results shown in a tab are kept). Unchecked, history is never deleted automatically (only the newest 5,000 are kept). Default: 30 days."
      />
      <HistoryRetention
        setting="ai_history_retention_days"
        label="Delete AI conversations not used for"
        hint="AI panel conversations (their messages, and Kiro's session for them) are deleted once nobody has continued them for this long. Unchecked, they are kept. Default: 30 days."
      />
    </div>
  );
}

/** A retention setting in days (0 = keep everything), default 30. */
function HistoryRetention({ setting, label, hint }: { setting: string; label: string; hint: string }) {
  const [keep, setKeep] = useState(false);
  const [text, setText] = useState("30");
  useEffect(() => {
    api
      .getSettings()
      .then((s) => {
        const v = s[setting];
        if (typeof v === "number") {
          setKeep(v === 0);
          if (v > 0) setText(String(v));
        }
      })
      .catch(() => {});
  }, [setting]);
  const n = Number(text);
  const valid = Number.isInteger(n) && n >= 1 && n <= 3650;
  return (
    <div className="space-y-1">
      <label className="flex items-center gap-2 text-[12px]">
        <input
          type="checkbox"
          checked={!keep}
          onChange={(e) => {
            setKeep(!e.target.checked);
            void api.setSetting(setting, e.target.checked ? (valid ? n : 30) : 0).catch(() => {});
          }}
        />
        {label}
        <input
          aria-label={`${label} (days)`}
          className={`field h-7 w-20 py-0 ${valid || keep ? "" : "border-danger"}`}
          inputMode="numeric"
          disabled={keep}
          value={text}
          aria-invalid={!valid}
          onChange={(e) => {
            setText(e.target.value);
            const v = Number(e.target.value);
            if (Number.isInteger(v) && v >= 1 && v <= 3650) void api.setSetting(setting, v).catch(() => {});
          }}
        />
        days
      </label>
      <p className="text-[11.5px] text-muted">{hint}</p>
    </div>
  );
}

const IS_WINDOWS = typeof navigator !== "undefined" && /Windows/i.test(navigator.userAgent);

/** `terminal`: which terminal runs CLI sign-ins (`kiro-cli login`). */
function TerminalSettings() {
  const [options, setOptions] = useState<TerminalOption[]>([]);
  const [value, setValue] = useState<TerminalSetting>({ kind: "auto", custom: "" });
  const [test, setTest] = useState<{ busy: boolean; result?: TerminalLaunch; error?: string }>({ busy: false });
  useEffect(() => {
    api.terminalOptions().then(setOptions).catch(() => {});
    api
      .getSettings()
      .then((s) => {
        const t = s.terminal as Partial<TerminalSetting> | undefined;
        if (t && typeof t === "object") setValue({ kind: t.kind || "auto", custom: t.custom ?? "" });
      })
      .catch(() => {});
  }, []);
  const save = (next: TerminalSetting) => {
    setValue(next);
    setTest({ busy: false });
    void api.setSetting("terminal", next).catch(() => {});
  };
  const example = IS_WINDOWS ? `"C:\\Program Files\\Git\\bin\\bash.exe" -l {sh}` : "open -na Ghostty --args -e {script}";
  return (
    <div className="max-w-lg space-y-2 text-[12.5px]">
      <h3 className="text-[13px] font-medium">Terminal for sign-ins</h3>
      <p className="text-[11.5px] text-muted">
        Some sign-ins run a command in a terminal (Kiro: <code>kiro-cli login</code>). DataBrain lists the terminals it finds on this computer; if
        the default one is blocked (for example PowerShell or cmd blocked by IT), choose another here, or give your own command. A terminal that doesn't run the command within a few seconds counts as blocked:
        Automatic then tries the next one, and in the end DataBrain shows the command to run yourself.
      </p>
      <label htmlFor="terminal-kind" className="block text-[12px] text-muted">
        Open with
      </label>
      <div className="flex items-center gap-2">
        <select id="terminal-kind" className="field min-w-0 flex-1" value={value.kind} onChange={(e) => save({ ...value, kind: e.target.value })}>
          {options.map((o) => (
            <option key={o.id} value={o.id}>
              {o.label}
            </option>
          ))}
          {/* Chosen earlier, gone now (uninstalled): keep it visible. */}
          {options.length > 0 && !options.some((o) => o.id === value.kind) && <option value={value.kind}>{value.kind} (not found on this computer)</option>}
        </select>
        <button className="btn-ghost" title="Look for terminals again (after installing one)" onClick={() => void api.terminalOptions().then(setOptions).catch(() => {})}>
          <RefreshCw size={13} /> Rescan
        </button>
      </div>
      {(() => {
        const found = options.filter((o) => o.detail).length;
        const cur = options.find((o) => o.id === value.kind);
        return (
          <p className="text-[11.5px] text-muted">
            {cur?.detail ? <>Found at <code className="break-all">{cur.detail}</code>. </> : null}
            {options.length > 0 && `${found} terminal${found === 1 ? "" : "s"} found on this computer${value.kind === "auto" && found ? ", tried in the order listed" : ""}.`}
          </p>
        );
      })()}
      {value.kind === "custom" && (
        <>
          <label htmlFor="terminal-custom" className="block text-[12px] text-muted">
            Command
          </label>
          <input
            id="terminal-custom"
            className="field w-full font-mono"
            placeholder={example}
            value={value.custom}
            spellCheck={false}
            onChange={(e) => save({ ...value, custom: e.target.value })}
          />
          <p className="text-[11.5px] text-muted">
            DataBrain writes the command to a script and fills in <code>{"{script}"}</code> ({IS_WINDOWS ? ".cmd" : "shell"} script),{" "}
            <code>{"{sh}"}</code> (shell script){IS_WINDOWS ? <>, <code>{"{cmd}"}</code> or <code>{"{ps1}"}</code> (PowerShell)</> : null}; without one,
            the script is added at the end. Example: <code>{example}</code>
          </p>
        </>
      )}
      {value.kind === "manual" && <p className="text-[11.5px] text-muted">The sign-in dialog shows the command with a Copy button; run it in any terminal and DataBrain notices when you're signed in.</p>}
      <div className="flex items-center gap-2 pt-1">
        <button
          className="btn"
          disabled={test.busy || value.kind === "manual"}
          onClick={() => {
            setTest({ busy: true });
            api
              .terminalTest(value)
              .then((result) => setTest({ busy: false, result }))
              .catch((e) => setTest({ busy: false, error: toError(e).message }));
          }}
        >
          {test.busy ? <Loader2 size={13} className="animate-spin" /> : <Terminal size={13} />} Test
        </button>
        <span role="status" className="min-w-0 text-[11.5px]">
          {test.busy && <span className="text-muted">Opening a terminal…</span>}
          {test.result?.type === "opened" && (
            <span className="text-success">
              <Check size={12} className="inline" /> {test.result.terminal} works.
            </span>
          )}
          {test.result?.type === "manual" && <span className="text-danger">Didn't start: {test.result.reason ?? "no terminal"}</span>}
          {test.error && <span className="text-danger">{test.error}</span>}
        </span>
      </div>
    </div>
  );
}

/** `idle_disconnect_minutes`: sessions unused this long close (0 = never). */
function IdleDisconnect() {
  const [text, setText] = useState("60");
  useEffect(() => {
    api
      .getSettings()
      .then((s) => typeof s.idle_disconnect_minutes === "number" && setText(String(s.idle_disconnect_minutes)))
      .catch(() => {});
  }, []);
  const n = Number(text);
  const valid = text.trim() !== "" && Number.isInteger(n) && n >= 0 && n <= 1440;
  return (
    <div className="space-y-1 pt-3">
      <h3 className="text-[13px] font-medium">Idle connections</h3>
      <label htmlFor="idle-disconnect" className="block text-[12px] text-muted">
        Disconnect sessions not used for (minutes)
      </label>
      <input
        id="idle-disconnect"
        className={`field w-28 ${valid ? "" : "border-danger"}`}
        inputMode="numeric"
        value={text}
        onChange={(e) => {
          setText(e.target.value);
          const v = Number(e.target.value);
          if (Number.isInteger(v) && v >= 0 && v <= 1440) void api.setSetting("idle_disconnect_minutes", v).catch(() => {});
        }}
      />
      <p className="text-[11.5px] text-muted">
        Frees the server's connections while you're away; the next query reconnects. A tab with an open transaction or a running query keeps its
        session. 0 never disconnects. Default: 60.
      </p>
    </div>
  );
}

/** `connect_timeout_secs`: how long Test / connect may take before it fails. */
function ConnectTimeout() {
  const [text, setText] = useState("20");
  useEffect(() => {
    api
      .getSettings()
      .then((s) => typeof s.connect_timeout_secs === "number" && setText(String(s.connect_timeout_secs)))
      .catch(() => {});
  }, []);
  const n = Number(text);
  const valid = Number.isInteger(n) && n >= 3 && n <= 600;
  return (
    <>
      <h3 className="pt-3 text-[13px] font-medium">Connecting</h3>
      <label htmlFor="connect-timeout" className="block text-[12px] text-muted">
        Give up connecting after (seconds)
      </label>
      <input
        id="connect-timeout"
        className={`field w-28 ${valid ? "" : "border-danger"}`}
        inputMode="numeric"
        value={text}
        aria-invalid={!valid}
        onChange={(e) => {
          setText(e.target.value);
          const v = Number(e.target.value);
          if (Number.isInteger(v) && v >= 3 && v <= 600) void api.setSetting("connect_timeout_secs", v).catch(() => {});
        }}
      />
      <p className="text-[11.5px] text-muted">
        Test and connect first check that the host answers (at most 8 s), so a wrong host or closed port fails at once; the whole attempt stops after
        this long. Browser sign-in is not limited. 3–600.
      </p>
    </>
  );
}

function Providers() {
  const providers = useAi((s) => s.providers);
  const refresh = useAi((s) => s.refreshProviders);
  const focus = useAi((s) => s.settingsProvider);
  const [sel, setSel] = useState<string | "new" | null>(focus ?? providers[0]?.id ?? "new");
  // "Sign in again" from the AI panel: show that provider.
  useEffect(() => {
    if (!focus) return;
    if (providers.some((p) => p.id === focus)) setSel(focus);
    useAi.setState({ settingsProvider: null });
  }, [focus, providers]);
  const current = providers.find((p) => p.id === sel) ?? null;
  return (
    <div className="flex h-full gap-3">
      <div className="w-48 shrink-0 space-y-0.5 border-r border-line pr-3">
        {providers.map((p) => (
          <button
            key={p.id}
            onClick={() => setSel(p.id)}
            className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[12.5px] ${sel === p.id ? "bg-hover" : "hover:bg-hover"}`}
          >
            <span className="min-w-0 flex-1 truncate">{p.name}</span>
            {(p.has_key || ["none", "azure_cli", "google_adc", "kiro_browser"].includes(p.config.auth)) && (
              <Check size={12} className="text-success" />
            )}
          </button>
        ))}
        <button className="btn-ghost w-full justify-start py-1" onClick={() => setSel("new")}>
          <Plus size={13} /> Add provider
        </button>
      </div>
      <div className="min-w-0 flex-1">
        <ProviderForm
          key={current?.id ?? "new"}
          initial={current}
          onSaved={async (id) => {
            await refresh();
            setSel(id);
          }}
          onDeleted={async () => {
            await refresh();
            setSel("new");
          }}
        />
      </div>
    </div>
  );
}

export function ProviderForm({
  initial,
  onSaved,
  onDeleted,
}: {
  initial: ProviderView | null;
  onSaved: (id: string) => Promise<void>;
  onDeleted: () => Promise<void>;
}) {
  const toast = useStore((s) => s.toast);
  const [kind, setKind] = useState<ProviderKind>(initial?.kind ?? "openai");
  const spec = PROVIDER_KINDS.find((k) => k.kind === kind)!;
  const [name, setName] = useState(initial?.name ?? "");
  const [split] = useState(() => splitRoute(spec, initial?.config.base_url ?? ""));
  const [baseUrl, setBaseUrl] = useState(split.address);
  const [routeIdx, setRouteIdx] = useState(split.route);
  const route = spec.routes?.[routeIdx];
  const [auth, setAuth] = useState<ProviderAuth>(initial?.config.auth ?? spec.auth[0]);
  const [apiKey, setApiKey] = useState("");
  const [model, setModel] = useState(initial?.config.default_model ?? "");
  const [fastModel, setFastModel] = useState(initial?.config.fast_model ?? "");
  const [apiVersion, setApiVersion] = useState(initial?.config.api_version ?? (kind === "azure_openai" ? "2024-10-21" : ""));
  const [models, setModels] = useState<string[]>(() => (initial ? (useAi.getState().models[initial.id] ?? []) : []));
  const [busy, setBusy] = useState<null | "save" | "signin" | "models" | "status">(null);
  const [kiro, setKiro] = useState<KiroStatus | null>(null);
  const isKiro = kind === "kiro";

  const refreshKiro = useEvent(async (id: string | undefined = initial?.id) => {
    if (!id) return;
    setBusy((b) => b ?? "status");
    try {
      setKiro(await api.aiProviderStatus(id));
    } catch (e) {
      setKiro({ installed: false, signed_in: false, message: toError(e).message });
    } finally {
      setBusy((b) => (b === "status" ? null : b));
    }
  });
  const savedId = initial?.id;
  const savedKind = initial?.kind;
  const savedAuth = initial?.config.auth;
  useEffect(() => {
    if (savedId && savedKind === "kiro") void refreshKiro(savedId);
  }, [savedId, savedKind, savedAuth, refreshKiro]);

  const changeKind = (k: ProviderKind) => {
    setKind(k);
    const s = PROVIDER_KINDS.find((x) => x.kind === k)!;
    setAuth(s.auth[0]);
    setModel(s.model);
    setBaseUrl("");
    setRouteIdx(0);
    setApiVersion(k === "azure_openai" ? "2024-10-21" : "");
  };

  // Another route: its default model, unless one of your own is set.
  const changeRoute = (i: number) => {
    if (!model.trim() || model === route?.model) setModel(spec.routes?.[i].model ?? model);
    setRouteIdx(i);
  };
  const typeAddress = (v: string) => {
    const s = splitRoute(spec, v);
    if (s.route !== routeIdx && spec.routes?.[s.route].path) changeRoute(s.route);
    setBaseUrl(spec.routes?.[s.route].path ? s.address : v);
  };
  const savedBase = () => {
    const b = baseUrl.trim();
    if (!b) return null;
    return route?.path ? b.replace(/\/+$/, "") + route.path : b;
  };

  const save = async (): Promise<string | null> => {
    setBusy("save");
    try {
      const rec = await api.aiSaveProvider(
        {
          id: initial?.id ?? "",
          kind,
          name: name.trim() || spec.label,
          config: {
            base_url: savedBase(),
            auth,
            default_model: model.trim() || null,
            fast_model: fastModel.trim() || null,
            api_version: apiVersion.trim() || null,
            extra_headers: initial?.config.extra_headers ?? {},
            max_output_tokens: initial?.config.max_output_tokens ?? null,
          },
          created_at: initial?.created_at ?? 0,
          updated_at: 0,
        },
        auth === "api_key" && apiKey ? apiKey : null,
      );
      setApiKey("");
      // A new key or address may list other models.
      if (auth === "api_key" && apiKey) {
        void useAi.getState().loadModels(rec.id, true).catch(() => {});
        useAi.getState().markReauthed(rec.id);
      }
      await onSaved(rec.id);
      if (isKiro) await refreshKiro(rec.id);
      const ai = useAi.getState();
      if (!ai.providerId || ai.providerId === rec.id) ai.setProvider(rec.id, model.trim() || null);
      toast(`Saved ${rec.name}`, "success");
      return rec.id;
    } catch (e) {
      toast(toError(e).message, "error");
      return null;
    } finally {
      setBusy(null);
    }
  };

  const signIn = async () => {
    // Save first when the form's sign-in method differs from the stored one.
    const id = initial && initial.config.auth === auth ? initial.id : await save();
    if (!id) return;
    setBusy("signin");
    const label = isKiro ? "Sign in to Kiro" : "Sign in to OpenRouter";
    useStore.getState().setSignIn({ connectionId: null, label, event: null });
    try {
      await api.aiProviderSignIn(id);
      toast(isKiro ? "Signed in to Kiro" : "Signed in to OpenRouter", "success");
      useAi.getState().markReauthed(id);
      void useAi.getState().loadModels(id, true).then(setModels).catch(() => {});
      await onSaved(id);
      if (isKiro) await refreshKiro(id);
    } catch (e) {
      const err = toError(e);
      if (err.kind !== "cancelled") toast(err.message, "error");
    } finally {
      useStore.getState().setSignIn(null);
      setBusy(null);
    }
  };

  const loadModels = async () => {
    if (!initial) return;
    setBusy("models");
    try {
      setModels(await useAi.getState().loadModels(initial.id, true));
    } catch (e) {
      toast(toError(e).message, "error");
    } finally {
      setBusy(null);
    }
  };
  // A saved provider lists its models on its own (cached; quiet when it can't, e.g. not signed in).
  const savedHasKey = initial?.has_key;
  useEffect(() => {
    if (!savedId) return;
    let alive = true;
    void useAi
      .getState()
      .loadModels(savedId)
      .then((m) => alive && setModels(m))
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [savedId, savedAuth, savedHasKey]);

  const remove = () =>
    useStore.getState().askConfirm({
      title: `Remove ${initial?.name}?`,
      reasons: ["The provider and its stored key are deleted."],
      confirmLabel: "Remove",
      onConfirm: async () => {
        if (!initial) return;
        await api.aiDeleteProvider(initial.id);
        await onDeleted();
      },
    });

  const L = ({ children }: { children: React.ReactNode }) => <div className="mb-1 text-[11.5px] font-medium text-muted">{children}</div>;

  return (
    <div className="space-y-3">
      <div>
        <L>Provider</L>
        <div className="grid grid-cols-4 gap-1.5">
          {PROVIDER_KINDS.map((k) => (
            <button
              key={k.kind}
              disabled={!!initial}
              onClick={() => changeKind(k.kind)}
              aria-pressed={kind === k.kind}
              className={`rounded-lg border px-2 py-1.5 text-left text-[12px] disabled:cursor-default ${kind === k.kind ? "border-accent bg-accent/10" : "border-line hover:bg-hover"}`}
            >
              {k.label}
            </button>
          ))}
        </div>
        {spec.hint && <p className="mt-1.5 text-[11.5px] text-muted">{spec.hint}</p>}
      </div>
      <div className="grid grid-cols-2 gap-3">
        <div>
          <L>Name</L>
          <input className="field" value={name} placeholder={spec.label} onChange={(e) => setName(e.target.value)} />
        </div>
        <div>
          <L>Authentication</L>
          <select className="field" value={auth} onChange={(e) => setAuth(e.target.value as ProviderAuth)}>
            {spec.auth.map((a) => (
              <option key={a} value={a}>
                {AUTH_LABEL[a]}
              </option>
            ))}
          </select>
        </div>
      </div>
      <div>
        <L>{isKiro ? "kiro-cli path (optional)" : (spec.address?.label ?? `Base URL ${kind === "azure_openai" || kind === "openai_compatible" ? "(required)" : ""}`)}</L>
        <input
          className="field font-mono text-[12px]"
          value={baseUrl}
          aria-label={spec.address?.label}
          placeholder={isKiro ? "auto-detect (PATH, ~/.local/bin)" : (spec.address?.placeholder ?? (spec.base || "https://…"))}
          onChange={(e) => typeAddress(e.target.value)}
        />
      </div>
      {spec.routes && (
        <div>
          <L>Route</L>
          <select className="field" aria-label="Route" value={routeIdx} onChange={(e) => changeRoute(Number(e.target.value))}>
            {spec.routes.map((r, i) => (
              <option key={r.label} value={i}>
                {r.label}
              </option>
            ))}
          </select>
          {route?.note && <p className="mt-1 text-[11px] text-muted">{route.note}</p>}
        </div>
      )}
      {isKiro && (
        <KiroPanel
          status={kiro}
          auth={auth}
          saved={!!initial}
          pending={!!initial && (initial.config.auth !== auth || (auth === "api_key" && !!apiKey))}
          busy={busy}
          onSignIn={signIn}
          onRefresh={() => void refreshKiro()}
          onSignOut={async () => {
            if (!initial) return;
            try {
              await api.aiProviderSignOut(initial.id);
              toast(auth === "kiro_browser" ? "Signed out of kiro-cli" : "API key removed", "success");
              await onSaved(initial.id);
              await refreshKiro();
            } catch (e) {
              toast(toError(e).message, "error");
            }
          }}
        />
      )}
      {auth === "api_key" && (
        <div>
          <L>{isKiro ? "Kiro API key" : (spec.key?.label ?? "API key")}</L>
          <input
            type="password"
            className="field"
            autoComplete="off"
            value={apiKey}
            aria-label={spec.key?.label}
            placeholder={
              initial?.has_key ? "•••••••• (saved in keychain)" : isKiro ? "ksk_… (create one at app.kiro.dev → API Keys)" : (spec.key?.placeholder ?? "Paste key")
            }
            onChange={(e) => setApiKey(e.target.value)}
          />
          <p className="mt-1 text-[11px] text-muted">Stored in the OS keychain, never in the workspace database.</p>
        </div>
      )}
      {auth === "browser_openrouter" && (
        <div className="flex items-center gap-2 rounded-lg border border-line bg-panel-2 p-2.5">
          <Globe size={15} className="text-accent" />
          <div className="flex-1 text-[12.5px]">
            {initial?.has_key ? "Signed in (key stored in keychain)" : "Not signed in"}
          </div>
          <button className="btn-primary py-1" onClick={signIn} disabled={!!busy}>
            {busy === "signin" && <Loader2 size={12} className="animate-spin" />}
            {initial?.has_key ? "Sign in again" : "Sign in with browser"}
          </button>
        </div>
      )}
      {(auth === "azure_cli" || auth === "google_adc") && (
        <p className="rounded-lg border border-line bg-panel-2 p-2.5 text-[12px] text-muted">
          Uses your {auth === "azure_cli" ? "Azure CLI login (`az login`)" : "gcloud application-default login"} on this computer.
        </p>
      )}
      <div className="grid grid-cols-2 gap-3">
        <div>
          <L>{kind === "azure_openai" ? "Deployment" : isKiro ? "Model (auto = Kiro picks)" : (route?.modelLabel ?? "Default model")}</L>
          <div className="flex gap-1">
            <ComboInput className="field" options={models} value={model} placeholder={route?.model ?? spec.model} onChange={setModel} />
            {initial && (
              <button className="btn-ghost shrink-0 border border-line px-2" title="Load models" onClick={loadModels} disabled={!!busy}>
                {busy === "models" ? <Loader2 size={12} className="animate-spin" /> : <Server size={12} />}
              </button>
            )}
          </div>
        </div>
        <div>
          <L>Fast model (inline edits)</L>
          <ComboInput className="field" options={models} value={fastModel} placeholder="(optional)" onChange={setFastModel} />
        </div>
      </div>
      {kind === "azure_openai" && (
        <div className="w-48">
          <L>API version</L>
          <input className="field" value={apiVersion} onChange={(e) => setApiVersion(e.target.value)} />
        </div>
      )}
      {initial && <ProviderUsageSection id={initial.id} />}
      <div className="flex items-center justify-end gap-2 pt-1">
        {initial && (
          <button className="btn-ghost mr-auto text-danger" onClick={remove}>
            <Trash2 size={13} /> Remove
          </button>
        )}
        <button className="btn-primary" onClick={() => void save()} disabled={!!busy}>
          {busy === "save" ? <Loader2 size={13} className="animate-spin" /> : <KeyRound size={13} />} {initial ? "Save" : "Add provider"}
        </button>
      </div>
    </div>
  );
}

/** Budget (credits/balance) and token use of a saved provider. */
function ProviderUsageSection({ id }: { id: string }) {
  const entry = useAi((s) => s.usage[id]);
  const load = useAi((s) => s.loadUsage);
  useEffect(() => {
    void load(id);
  }, [id, load]);
  return (
    <div className="rounded-md border border-line p-2.5">
      <UsageDetails providerId={id} usage={entry?.data} error={entry?.error} loading={!entry || entry.loading} />
    </div>
  );
}

/** Where passwords, tokens and API keys are kept: OS keychain or local vault. */
function CredentialStore() {
  const toast = useStore((s) => s.toast);
  const askConfirm = useStore((s) => s.askConfirm);
  const [view, setView] = useState<CredentialStoreView | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    api.credentialStore().then(setView).catch((e) => toast(toError(e).message, "error"));
  }, [toast]);

  const apply = async (kind: CredentialStoreKind) => {
    setBusy(true);
    try {
      const r = await api.setCredentialStore(kind);
      setView(await api.credentialStore());
      toast(
        `Saved passwords now use the ${kind === "vault" ? "local vault" : "OS keychain"}` +
          (r.moved ? ` (${r.moved} moved)` : "") +
          (r.failed.length ? `. ${r.failed.length} could not be read and stay where they were; enter them again if needed.` : ""),
        r.failed.length ? "info" : "success",
      );
    } catch (e) {
      toast(toError(e).message, "error");
    } finally {
      setBusy(false);
    }
  };
  const choose = (kind: CredentialStoreKind) => {
    if (!view || view.kind === kind) return;
    askConfirm({
      title: kind === "vault" ? "Move saved passwords to the local vault?" : "Move saved passwords to the OS keychain?",
      reasons:
        kind === "vault"
          ? [
              "Every saved password, token and API key is copied from the keychain into an encrypted file in DataBrain's app-data folder, then removed from the keychain.",
              "macOS may ask for your login password once per item while they are read (choose “Always Allow”). After that, DataBrain no longer asks.",
            ]
          : ["Every saved secret is moved from the local vault into the OS keychain and the vault is emptied.", "macOS may ask for access when they are read later."],
      confirmLabel: "Move passwords",
      onConfirm: () => void apply(kind),
    });
  };

  const option = (kind: CredentialStoreKind, title: string, body: React.ReactNode) => (
    <label
      className={`flex cursor-pointer items-start gap-2.5 rounded-lg border p-3 ${view?.kind === kind ? "border-accent bg-accent/5" : "border-line hover:bg-hover"}`}
    >
      <input type="radio" name="credential-store" className="mt-0.5" checked={view?.kind === kind} disabled={busy || !view?.switchable} onChange={() => choose(kind)} />
      <div className="space-y-1">
        <div className="font-medium">{title}</div>
        <div className="text-[12px] text-muted">{body}</div>
      </div>
    </label>
  );

  return (
    <div className="space-y-3 text-[12.5px]">
      <div>
        <div className="text-[14px] font-semibold">Saved passwords</div>
        <p className="text-[12px] text-muted">Where database passwords, SSH passwords, OAuth tokens and AI API keys are stored. They are never written to the workspace database.</p>
      </div>
      {option(
        "keychain",
        "OS keychain (most secure)",
        <>macOS Keychain, Windows Credential Manager or the Linux Secret Service. macOS can ask for your login password when DataBrain reads an item, again after app updates.</>,
      )}
      {option(
        "vault",
        "DataBrain vault (no prompts, like DBeaver)",
        <>
          An encrypted file (AES-256-GCM) in DataBrain's app-data folder, with its key in a separate file only your user can read. No keychain prompts. Anyone who can read
          your user files, or a backup of that folder, can decrypt it, so prefer the keychain on shared or unmanaged computers.
          {view?.vault_dir && <span className="mt-1 block select-text font-mono text-[11px]">{view.vault_dir}/vault.json, vault.key</span>}
        </>,
      )}
      {busy && (
        <div className="flex items-center gap-1.5 text-muted">
          <Loader2 size={12} className="animate-spin" /> Moving saved passwords…
        </div>
      )}
    </div>
  );
}

function Mcp() {
  const toast = useStore((s) => s.toast);
  const connections = useStore((s) => s.connections);
  const [cfg, setCfg] = useState<string>("");
  useEffect(() => {
    api
      .mcpConfig()
      .then((c) => setCfg(JSON.stringify(c, null, 2)))
      .catch(() => {});
  }, []);
  const enabled = connections.filter((c) => c.ai_policy?.mcp_enabled);
  const command = useMemo(() => {
    try {
      return (JSON.parse(cfg) as { mcpServers: { databrain: { command: string } } }).mcpServers.databrain.command;
    } catch {
      return "";
    }
  }, [cfg]);
  return (
    <div className="space-y-3 text-[12.5px]">
      <p>
        DataBrain includes an MCP server (<span className="font-mono">databrain-mcp</span>), so any AI agent that supports the Model Context Protocol
        (Claude Code, Cursor, Claude Desktop, Windsurf, Kiro CLI, …) can search your schema, read and add knowledge, and run queries through
        DataBrain's policies. It runs over stdio on your machine only — it opens no network port.
      </p>
      <div>
        <div className="mb-1 text-[11.5px] font-medium text-muted">MCP client config</div>
        <div className="relative">
          <pre className="overflow-auto rounded-lg bg-panel-2 p-2.5 font-mono text-[11.5px] select-text">{cfg || "…"}</pre>
          <button
            className="icon-btn absolute right-1.5 top-1.5"
            aria-label="Copy config"
            onClick={() => void writeText(cfg).then(() => toast("Copied", "success"))}
          >
            <Copy size={13} />
          </button>
        </div>
        <p className="mt-1 text-[11.5px] text-muted">
          Add it to your agent's MCP settings, e.g. <span className="font-mono">.mcp.json</span> in a project (Claude Code),{" "}
          <span className="font-mono">~/.cursor/mcp.json</span> (Cursor), <span className="font-mono">claude_desktop_config.json</span> (Claude Desktop) or{" "}
          <span className="font-mono">~/.kiro/settings/mcp.json</span> (Kiro). Agents with another format: add a local (stdio) server that runs
          {command ? (
            <>
              {" "}
              <span className="font-mono select-text">{command}</span> with no arguments.
            </>
          ) : (
            " databrain-mcp with no arguments."
          )}
        </p>
      </div>
      <div>
        <div className="mb-1 text-[11.5px] font-medium text-muted">Connections exposed to MCP</div>
        {enabled.length === 0 ? (
          <p className="text-muted">None. Enable "Allow external agents (MCP)" in a connection's AI settings.</p>
        ) : (
          <ul className="list-disc pl-5">
            {enabled.map((c) => (
              <li key={c.id}>
                {c.name} <span className="text-muted">({c.ai_policy?.run_query === "auto_read" ? "reads auto-approved" : "schema only; queries need approval in DataBrain"})</span>
              </li>
            ))}
          </ul>
        )}
      </div>
    </div>
  );
}

function KiroPanel({
  status,
  auth,
  saved,
  busy,
  onSignIn,
  onRefresh,
  onSignOut,
  pending,
}: {
  status: KiroStatus | null;
  auth: ProviderAuth;
  saved: boolean;
  /** The form has a different sign-in method or a new key that is not saved yet. */
  pending: boolean;
  busy: string | null;
  onSignIn: () => void;
  onRefresh: () => void;
  onSignOut: () => void;
}) {
  const browser = auth === "kiro_browser";
  return (
    <div className="space-y-2 rounded-lg border border-line bg-panel-2 p-2.5 text-[12.5px]">
      <div className="flex items-center gap-2">
        {!saved ? (
          <span className="text-muted">Save the provider to check kiro-cli and sign in.</span>
        ) : pending ? (
          <span className="text-muted">
            {browser ? "Save, or use “Sign in with browser”, to switch to browser sign-in." : "Save to check this API key with kiro-cli."}
          </span>
        ) : !status ? (
          <span className="flex items-center gap-1.5 text-muted">
            <Loader2 size={12} className="animate-spin" /> Checking kiro-cli…
          </span>
        ) : status.signed_in ? (
          <span className="flex min-w-0 items-center gap-1.5">
            <Check size={13} className="shrink-0 text-success" />
            <span className="truncate">
              Signed in{status.identity ? ` as ${status.identity}` : ""}
              {status.account_type ? <span className="text-muted"> · {status.account_type}</span> : null}
            </span>
          </span>
        ) : (
          <span className="flex min-w-0 items-center gap-1.5">
            <AlertCircle size={13} className="shrink-0 text-warning" />
            <span className="truncate">{status.message ?? "Not signed in"}</span>
          </span>
        )}
        <div className="ml-auto flex shrink-0 items-center gap-1">
          {saved && (
            <button className="icon-btn h-7 w-7" title="Check again" aria-label="Check Kiro status" onClick={onRefresh} disabled={!!busy}>
              {busy === "status" ? <Loader2 size={12} className="animate-spin" /> : <RefreshCw size={12} />}
            </button>
          )}
          {!pending && browser && status?.signed_in && (
            <button className="btn-ghost py-1" onClick={onSignOut} disabled={!!busy}>
              <LogOut size={12} /> Sign out
            </button>
          )}
          {browser && (pending || !status || !status.signed_in) && status?.installed !== false && (
            <button className="btn-primary py-1" onClick={onSignIn} disabled={!!busy}>
              {busy === "signin" ? <Loader2 size={12} className="animate-spin" /> : <Globe size={12} />} Sign in with browser
            </button>
          )}
          {!pending && !browser && saved && status?.signed_in && (
            <button className="btn-ghost py-1" onClick={onSignOut} disabled={!!busy}>
              <Trash2 size={12} /> Remove key
            </button>
          )}
        </div>
      </div>
      {status?.installed === false && (
        <p className="text-[11.5px] text-muted">
          Install Kiro CLI: <span className="font-mono select-text">curl -fsSL https://cli.kiro.dev/install | bash</span>, then check again.
        </p>
      )}
      {status?.cli_path && <p className="truncate font-mono text-[11px] text-muted" title={status.cli_path}>{status.cli_path}</p>}
      <p className="flex items-start gap-1.5 text-[11px] text-muted">
        <Terminal size={12} className="mt-px shrink-0" />
        {browser
          ? "Sign-in opens a terminal running `kiro-cli login`; finish in the browser and DataBrain continues automatically."
          : "The key stays in the OS keychain and is only passed to kiro-cli for each request. A kiro-cli browser session, if present, takes precedence."}
      </p>
      <p className="text-[11px] text-muted">
        Kiro runs with a DataBrain-managed agent (<span className="font-mono">~/.kiro/agents/databrain-sql.json</span>) that can only use
        DataBrain's tools; queries and editor changes still ask you here.
      </p>
    </div>
  );
}

