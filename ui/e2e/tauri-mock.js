// A stand-in for the Tauri backend, injected into the page before the app
// loads (Playwright addInitScript). The app's `invoke` calls land here:
// answers come from `window.__DB_MOCK_DATA__` (set by the test before this
// script runs; a value, or for stateful commands a built-in handler below),
// every call is recorded in `window.__DB_MOCK__.calls`, and tests push
// backend events with `window.__DB_MOCK__.emit(event, payload)`.
//
// Type-checked (`tsc -p e2e/tsconfig.json`): the built-in answers against the
// backend's types, so a changed binding fails there.
// @ts-check
/** @typedef {import("../src/lib/bindings/Job").Job} Job */
/** @typedef {{ __error: { kind: string; message: string } }} MockError */
/**
 * @typedef {{
 *   get_settings: () => Record<string, unknown>;
 *   set_setting: (a: { key: string; value: unknown }) => null;
 *   list_jobs: () => import("../src/lib/bindings/JobListing").JobListing;
 *   get_job: (a: { id: string }) => Job | MockError;
 *   save_job: (a: { job: Job }) => Job | MockError;
 *   delete_job: (a: { id: string }) => null;
 * }} Builtins
 */
(() => {
  /** @type {any} */
  const win = window;
  /** @type {Record<string, any>} */
  const data = win.__DB_MOCK_DATA__ || {};
  /** @type {Map<number, (d: unknown) => unknown>} */
  const callbacks = new Map();
  /** @type {Map<string, number[]>} */
  const listeners = new Map();
  let nextId = 1;
  /** @param {unknown} v */
  const clone = (v) => (v === undefined ? null : JSON.parse(JSON.stringify(v)));

  const mock = {
    /** @type {{ cmd: string; args: any }[]} */
    calls: [],
    /**
     * Responses by command: a value or `(args, mock) => value` (set from the page).
     * @type {Record<string, any>}
     */
    handlers: {},
    /** In-memory tables the built-in handlers keep (jobs, settings). */
    db: {
      /** @type {Job[]} */
      jobs: clone(data.__jobs ?? []),
      /** @type {Record<string, unknown>} */
      settings: clone(data.get_settings ?? {}),
    },
    /** @type {Builtins | null} */
    builtins: null,
    /** @param {string} event @param {unknown} payload */
    emit(event, payload) {
      for (const id of listeners.get(event) ?? []) callbacks.get(id)?.({ event, id, payload });
    },
    /** @param {string} cmd */
    callsOf(cmd) {
      return mock.calls.filter((c) => c.cmd === cmd);
    },
  };
  win.__DB_MOCK__ = mock;

  /** @satisfies {Builtins} */
  const builtins = {
    get_settings: () => mock.db.settings,
    set_setting: (a) => {
      mock.db.settings[a.key] = a.value;
      return null;
    },
    list_jobs: () => ({
      jobs: mock.db.jobs.map((j) => ({
        id: j.id,
        name: j.name,
        node_count: j.nodes.length,
        step_names: j.nodes.map((n) => n.name),
        schedule: j.schedule,
        next_run_at: null,
        last_run: null,
        updated_at: j.updated_at,
      })),
      running: [],
      elsewhere: [],
    }),
    get_job: (a) => mock.db.jobs.find((j) => j.id === a.id) ?? { __error: { kind: "not_found", message: `job ${a.id} not found` } },
    save_job: (a) => {
      // As the app: a save made on an older version than the one saved is refused.
      const stored = mock.db.jobs.find((j) => j.id === a.job.id);
      if (stored && stored.updated_at !== a.job.updated_at)
        return { __error: { kind: "conflict", message: `"${stored.name}" was changed elsewhere since it was opened` } };
      const job = { ...a.job, id: a.job.id || `job-${nextId++}`, updated_at: Math.max(Date.now(), (stored?.updated_at ?? 0) + 1), created_at: a.job.created_at || Date.now() };
      mock.db.jobs = [...mock.db.jobs.filter((j) => j.id !== job.id), job];
      return job;
    },
    delete_job: (a) => {
      mock.db.jobs = mock.db.jobs.filter((j) => j.id !== a.id);
      return null;
    },
  };

  // A handler may wait (return a promise), e.g. to hold a save while
  // something else happens; it can still use the built-in answers.
  mock.builtins = builtins;

  /** @param {string} cmd @param {any} args */
  function answer(cmd, args) {
    if (cmd in mock.handlers) {
      const h = mock.handlers[cmd];
      return typeof h === "function" ? h(args, mock) : clone(h);
    }
    if (cmd in data && !cmd.startsWith("__")) return clone(data[cmd]);
    if (cmd in builtins) return /** @type {Record<string, (a: any) => unknown>} */ (builtins)[cmd](args);
    // Lists are empty, everything else is "nothing".
    if (/^(list_|load_tabs$|ai_list_|ai_sessions$|ai_session_messages$|complete_tables|complete_routines|job_runs$|job_run_log$|search_)/.test(cmd)) return [];
    return null;
  }

  win.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
    /** @param {string} event @param {number} id */
    unregisterListener(event, id) {
      listeners.set(event, (listeners.get(event) ?? []).filter((x) => x !== id));
    },
  };
  win.__TAURI_INTERNALS__ = {
    metadata: { currentWindow: { label: "main" }, currentWebview: { windowLabel: "main", label: "main" } },
    plugins: {},
    /** @param {((d: unknown) => unknown) | undefined} cb */
    transformCallback(cb, once = false) {
      const id = nextId++;
      callbacks.set(id, (d) => {
        if (once) callbacks.delete(id);
        return cb?.(d);
      });
      return id;
    },
    /** @param {number} id */
    unregisterCallback(id) {
      callbacks.delete(id);
    },
    /** @param {string} p */
    convertFileSrc: (p) => p,
    /** @param {string} cmd @param {any} args */
    async invoke(cmd, args = {}) {
      if (cmd === "plugin:event|listen") {
        listeners.set(args.event, [...(listeners.get(args.event) ?? []), args.handler]);
        return args.handler;
      }
      if (cmd === "plugin:event|unlisten" || cmd === "plugin:event|emit") return null;
      mock.calls.push({ cmd, args: clone(args) });
      const r = await answer(cmd, args);
      if (r && typeof r === "object" && r.__error) throw r.__error;
      return r;
    },
  };
})();
