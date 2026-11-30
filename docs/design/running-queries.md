# Design: running queries — see and stop what DataBrain runs

Status: built (2026-11-30), revision 3, approved. As built, after the
code review: the MCP server stops its calls 5 s after its client's input
ends (a script that sends requests and closes its end still gets its
answers), not at once; a process removes its rows when it ends
(`QueryEngine::unpublish`), so rows are listed while written in the last
10 s, not 30 s; a stop request stays on its row until the run ends (the
other processes show it stopping; the owner stops the run once), and a
run stopping in its own process is published as stopping; a publish waits
at most 250 ms for another process's write; a statement's redacted SQL is
made once, when first listed; the assistant over MCP sees runs on the
Results connection (its `query_outputs` runs there); the History list
reloads when a run leaves that no tab followed. Revision 2 came
after a review against the code and a debate (records kept in memory and
published, a stop reason, what the assistant may see and stop, MCP's tools
without a connection); revision 3 folds in the final review (how the reason
travels, claims without a run, the tools' checks, the order `RunPlace` is
read in).

## 1. The problem

A query runs from many places: a query tab, a notebook cell, a dashboard
chart, the table explorer, a job step, the assistant's tools, the MCP
server, and `dbr -i` in a terminal. Only a query tab or a cell shows that
it runs, and only for itself. A query from the assistant, an MCP client,
`dbr -i` or a job step runs where nobody sees it, and only its starter can
stop it. The history shows it once it has ended.

Every run goes through `QueryEngine::start` → `run_job` (`run.rs:136-215,
325-520`; `rerun_output` and every `run_and_wait` caller too). Three
callers run in processes of their own, each with its own engine: the MCP
server (`cli/mcp.rs`), `dbr -i` (`cli/query.rs run`) and the background job
runner (`databrain-jobs tick|run`). What they share with the app is the
workspace file (SQLite, WAL, 5 s busy timeout, `workspace/src/lib.rs`).

One MCP server runs one query at a time: its run key is `ai:mcp`, busy
across connections (`sessions.rs:331-342`). A client that gives up on a
slow call without cancelling it, or disconnects (calls aren't cancelled at
EOF, `mcp.rs:374-381`), leaves the query running, and its next query is
refused as busy.

## 2. What we build

1. **Running now**, at the top of the History panel: every query running
   in a DataBrain process on this workspace, with who started it, where,
   on which connection, for how long, its statement, and **Stop**. The
   History icon in the side bar pulses while anything runs.
2. **Stop from anywhere**: in the app at once, in another process within
   2 s. The run is told who stopped it.
3. **The assistant** lists running queries (`list_running_queries`) and
   stops the ones an assistant started (`stop_query`).
4. **MCP leftovers**: a client that disconnects cancels its calls, and
   MCP's busy error names the running query and `stop_query`.

Not in this design (docs/TODO.md): catalog calls (listing, describe,
completion), full exports, "Load into…" loads, plans (EXPLAIN ANALYZE) and
connection tests, none of which goes through `start` (the activity bar
shows exports and loads, with Stop); rows read so far; opening the tab or
job a running query belongs to; stopping a statement its driver can't
interrupt (Stop does what the tab's Stop does).

## 3. A run's record, in memory

`JobHandle` (`lib.rs:190`) gains `run: Option<RunInfo>`, set in `start`
once the claim is kept (`run.rs:192`). It is `None` for the other claims
(edits, plans, exports: `sessions.rs:343`), which `running()` skips.
`RunInfo` holds:

| Field | Value |
|---|---|
| `origin` | `RunRequest.origin` |
| `run_key` | `RunRequest.tab_id` (the tab, `nb:{id}:{cell}`, `dash:{dash}:{chart}`, `{tab}#…` for the explorer, `ai:{chat}`, `job:{job}:{node}`, `cli:{uuid}`, …) |
| `started_at` | ms, wall clock |
| `statement`, `statements` | the running statement's place in the run (1-based, its position in the plan: a refreshed result's index can be past the plan's length) and the plan's length |
| `sql` | the running statement's SQL as written, set at `StatementStarted` (the event clones it already) |
| `stop_reason` | why it was stopped, when it was (§5) |

`QueryEngine::running() -> Vec<RunningQuery>` lists them, the SQL
redacted then (`redact_text`, as history) and cut at 4,000 characters. The
run loop does no more work than storing a clone: no redaction, no I/O.

`RunningQuery` (ts export) adds `owner` (the process, §4), `connection_id`
and `place`, read in Rust from `run_key` and `origin` so the UI doesn't
parse keys:

```rust
enum RunPlace {
    Tab { tab: String },                         // a query tab (the UI has its title)
    Notebook { notebook: String, cell: String },
    Dashboard { dashboard: String, chart: String },
    Explorer { tab: String },                    // origin Explorer: the key before `#`
    Assistant { chat: String },                  // SessionRole::Ai, chat != "mcp"
    Mcp,                                         // SessionRole::Ai, chat == "mcp"
    Terminal,                                    // origin Cli
    JobStep { job: String, node: String },       // also a step's export, `__export__:job:…`
    Other,                                       // compare, dry run, test data…: "DataBrain"
}
```

Read in this order (keys and origins overlap: a job step whose SQL the
assistant wrote has origin `ai`; explorer and `cli:` keys parse as tabs):
1. a `JobStep` key, or an `Export` key holding one → `JobStep`;
2. an `Ai` key → `Mcp` when its chat is `mcp`, else `Assistant`;
3. origin `Cli` → `Terminal`;
4. origin `Explorer` → `Explorer`;
5. `nb:{id}:{cell}` → `Notebook`;
6. `dash:{dash}:{chart}` → `Dashboard`;
7. any other `Tab` key → `Tab`;
8. the rest → `Other`.

`get_sample_rows` over MCP gets chat `mcp` like the other two tools
(`tools/query.rs:669` uses `unwrap_or_default()`, which gives `ai-sample:`).

## 4. Other processes: published to the workspace

`running_queries` in `workspace.db` (new migration): `id` (the `job_id`,
primary key), `owner`, `origin`, `run_key`, `connection_id`, `statement`,
`statements`, `sql` (redacted, cut), `started_at`, `heartbeat_at`,
`stop_asked_at`, `stop_reason`; an index on `owner`.

- **Owner**: `{kind}:{pid}:{8 hex}`, `kind` one of `app`, `mcp`, `cli`
  (`dbr -i`), `jobs` (the background runner). `QueryEngine::set_owner_kind`
  is called in each process's entry point (`cli/mcp.rs serve`,
  `cli/query.rs run`, the `databrain-jobs` commands), not in the shared
  `headless_state`; the default is `app`.
- **Publisher**: one task per engine, spawned with its first run, holding a
  `Weak<QueryEngine>` (it ends with the engine). Every 2 s, when the engine
  has runs or rows it published, one workspace transaction:
  1. upserts its runs that started over 2 s ago (`heartbeat_at = now`); a
     shorter query is never written;
  2. deletes its rows whose run has ended (so an ended run stays listed
     elsewhere up to 2 s; there is no wake-up);
  3. takes its rows' stop requests and calls `cancel_with(id,
     stop_reason)` for each (only the app asks, §5);
  4. deletes any owner's rows with `heartbeat_at` older than 60 s (a
     process that died).
  An idle engine does no I/O. Upserting from memory, a row deleted while
  its process slept (a laptop's lid) comes back on its next tick.
- Every process publishes, the app too, so an MCP server lists the app's
  runs and the app lists the MCP server's.
- **Listing** in a process: its engine's `running()`, plus the table's
  rows of other owners with `heartbeat_at` in the last 30 s (a plain
  SELECT). `api::running::list()` in the app, the tools in the AI crate.

Cost: none on the run loop. A query over 2 s adds one upsert every 2 s
while it runs and one delete after; an idle process writes nothing (the
app reads the table every 2 s, §6; WAL reads take no write lock). `engine/` is
benched before and after (no new path: the publisher is off the run loop).

## 5. Stop

`QueryEngine::cancel_with(job_id, reason)`: `cancel` that keeps `reason`
in the handle.

- `run_job` reads the reason from the handle (and where it removes it,
  `run.rs:495`). A statement that ends `cancelled` while a reason is set
  fails with `EngineError { kind: "cancelled", message: reason }`; history
  stores that message as its error (`run.rs:426` stores none for a
  cancelled statement today). The tab and `dbr -i` show it.
- `JobEvent::JobFinished` gains `stop_reason: Option<String>` (bindings
  regenerated).
- `run_and_watch` remembers which statements got `StatementFinished` or
  `StatementFailed`; when `JobFinished` brings a `stop_reason`, each other
  statement gets that error, instead of reading "Statement N OK" to the
  assistant and "done" to `dbr`. A job step still returns the first error
  (kind `cancelled`) and logs one line per statement that didn't run.
- Without a reason (a tab's Stop, Ctrl-C, a job step's own stop) nothing
  changes.

Reasons: "Stopped by the user in DataBrain (History)", "Stopped by the
assistant". The assistant's tools (`run_query`, `query_outputs`,
`get_sample_rows`) add "Don't run it again unless the user asks." to a
statement stopped with a reason.

`api::running::stop(id)` in the app, for the History panel:

1. A job step's run (`RunPlace::JobStep`): `jobs::request_stop_step(job,
   node, "app")`, so the job records the step as stopped and its downstream
   steps as cancelled, wherever the job runs (that path exists). When it
   answers `NotRunning` (a try left behind after `STOP_GRACE`, still on the
   server), go on to 2.
2. In this process (`engine.is_running(id)`): `cancel_with`.
3. Else, `running_ask_stop(id, "Stopped by the user in DataBrain
   (History)")`: the owner's publisher stops it within 2 s; the answer is
   `asked` and the row shows "Stopping…". Only the app asks; the
   assistant's tools never write to the table.
4. No record anywhere: `not_running`.

A stopped run ends as a cancelled one does today, with its reason: history
says `cancelled`, `dbr -i` reports the reason and exits 1 (130 stays for
the user's own Ctrl-C: a stop from DataBrain fails the script, like an
error).

## 6. In the History panel

**Running now**, above the history list, while something runs. It ignores
the panel's search, connection, status and "Show AI" filters (off by
default, they would hide MCP's queries). One row per run that has run over
1 s (shorter ones would flicker; a run in another process shows once
published, after 2–6 s, and one shorter than 2 s there never shows),
oldest first:

- the origin badge the history list uses (Job, Terminal, Explorer, AI, MCP);
- where: from `place`, the tab's title (open) or "Closed tab", the
  notebook's name and cell number, the dashboard's name, "Assistant", "MCP
  client", "Terminal (dbr)", the job's and step's names (jobs store);
- the connection's name, the elapsed time (ticking), "statement 2 of 5"
  when there are several;
- the SQL on one line (all of it on hover);
- **Stop**, then "Stopping…" until the row goes.

The History icon in the rail pulses while anything runs, its title "History
· 2 running", the way Jobs shows its running jobs (`Sidebar.tsx`). A job
step shows here as its query and in the activity bar as its job.

Live updates: the app emits `running-queries` (the whole list; it is short)
when it changes: on its own engine's `StatementStarted` and `JobFinished`
(`EventHub::subscribe`, debounced 250 ms) and from a read of the table every
2 s. `runningStore.ts` loads the list at start and keeps it. When a run
leaves the list, the history list reloads: `runsSlice` gains
`bumpHistory()` (it alone sets `historyVersion` today), which
`runningStore` calls, so another process's finished query shows there too.

## 7. The assistant

Two tools in `crates/ai/src/tools/running.rs`, for the chat and MCP. They
take no connection: over MCP they are handled before the connection lookup
and listed without a `connection` argument, like `list_connections`
(`mcp.rs:240-268`); annotations: `list_running_queries` read-only and
idempotent, `stop_query` not read-only, not destructive (it changes no
data), idempotent.

Both are plain functions in `running.rs` taking the engine, the caller and
the chat's provider; the chat's `ToolContext::call` calls them too. For a
run's SQL they build a `ToolContext` on the run's connection, as
`call_tool` does (`mcp.rs:292-302`), and check it with `check_output_tables`'
body taken out as `check_sql_sources(src, sql, depth)` (`tools/query.rs:197-252`).
The audit row is `Workspace::add_audit` (`workspace/src/ai.rs:281`) on the
run's connection.

**`list_running_queries {}`** lists the runs on connections this caller may
use (AI on; over MCP, shared with MCP; for the chat, allowing its
provider); runs on other connections are left out, not counted. Each with
its id, `place` (without names: "a query tab", "notebook cell", "MCP
client", "job step"), origin, connection name, elapsed seconds, statement
`i of n`, and `stoppable` (whether `stop_query` would stop it: the rule
below). Its SQL (at most 300 characters) only when an assistant started it (`place` is `Assistant` or `Mcp`) and it
passes the checks the assistant's outputs pass (`tools/query.rs:180-252`)
and, for a combined statement, `combined_text::refusal` with this caller's
rules (over MCP, every part's connection shared with MCP: a check
`refusal` gains). The checks run on the whole statement: a record whose
SQL was cut at 4,000 characters (another process's) shares none ("SQL not
shared: too long to check"). The user's, a job's and the terminal's SQL is never
shown: its literals (emails, ids) would go to an AI provider, which no
feature does today.

**`stop_query {id}`** stops a run an assistant started in this process:
`place` is `Assistant` or `Mcp` and `engine.is_running(id)`; then
`cancel_with(id, "Stopped by the assistant")`. Refused otherwise:
- a job step's: "Stop the job in DataBrain (the job records why it
  stopped)";
- the user's, the terminal's, another process's: "That query wasn't started
  by the assistant here: stop it in DataBrain (History → Running now)".
Allowed without asking (it stops an assistant's own work, and changes no
data), audited (`add_audit`, `stop_query`, the id and its SQL's first line).

What this serves: an MCP client sees and stops its own query left running
(§1). The chat waits for each tool call, so its own query never runs while
it could stop it; it can tell the user what runs and stop a query left by
another chat in the app.

**MCP busy error**: `run_query` refused because `ai:mcp` is busy says
"Your query on Sales PG (running 3 min) is still running: wait, or stop it
with stop_query {id}".

**MCP disconnect**: at EOF the server cancels its calls in flight
(`Peer.calls`), then waits for them as it does now.

## 8. Safety

- A record holds what history holds: the SQL redacted.
- Stop only cancels; it starts and changes nothing. Any process that opens
  the workspace can ask one, as it can already for jobs (`request_job_stop`).
- The assistant sees no SQL but an assistant's, under the outputs' checks,
  and stops only an assistant's runs in its own process.
- Tests for each allowed and refused case (AGENTS.md), §10.

No new dependency; nothing bundled.

## 9. Changes by file

| File | Change |
|---|---|
| `crates/query-engine/src/lib.rs`, `run.rs`, `running.rs` (new) | `JobHandle` fields, `running()`, `RunPlace`, `cancel_with` and the reason in `run_job` / `run_and_watch`, the publisher, `set_owner_kind` |
| `crates/workspace/src/migrations.rs`, `running.rs` (new) | the table; `running_publish` (steps 1-4 in one transaction), `running_others`, `running_ask_stop` |
| `crates/app/src/api/running.rs` (new), `commands/`, `lib.rs` | `list_running_queries`, `stop_running_query`, the `running-queries` event and its 2 s read |
| `crates/app/src/cli/mcp.rs`, `cli/query.rs run`, `cli/jobs.rs run` (after `headless_state`; it also serves `dbr jobs`) | `set_owner_kind` |
| `crates/ai/src/tools/running.rs` (new), `specs.rs`, `mod.rs`, `mcp.rs`, `tools/query.rs`, `combined_text.rs` | the tools, MCP's no-connection tools and annotations, the busy message, cancel at EOF, `refusal`'s MCP check, `check_sql_sources`, MCP's sample chat (`query.rs:669`), "don't run it again" |
| `ui/src/runningStore.ts` (new), `components/sidebar/HistoryPanel.tsx`, `Sidebar.tsx` | Running now, the pulsing icon, the history reload |
| docs | FEATURES (History, the assistant's tools), ARCHITECTURE (§7 run flow, the AI tools table), QUERY_ENGINE (the record, `cancel_with`), CHANGE_IMPACT (a "Running queries" row: the publisher, `RunPlace`, the assistant's checks; owner kinds in "Command-line modes"; the migration in the schema-version test), CHANGELOG, TODO (§2's leftovers; after a failed statement, the statements not run still read as done in `run_and_watch`); generated bindings |

## 10. Tests

- Engine: a run's record while it runs, gone after it ends, fails, is
  cancelled or panics; `statement` moves and stays within `statements`
  after a refresh; `cancel_with`'s reason on the failed statement, in
  history and on the statements that didn't run, and a plain `cancel`
  unchanged; `RunPlace` for every key kind (`ai-sample:mcp` → `Mcp`, an
  AI-written job step → `JobStep`); a claim without a run isn't listed.
- Workspace and publisher: a run over 2 s is published and removed after
  it ends, a shorter one never; a row deleted while it runs comes back; a
  stop asked through the table stops it with its reason; rows of a dead
  owner go after 60 s; two engines on one workspace file list and stop
  each other's runs; each of the four processes has its owner kind.
- App `stop`: a job step to `request_stop_step`, its left-behind try to the
  engine, an in-process run to `cancel_with`, another process's to the
  table, a missing one `not_running`.
- AI, allowed and refused: the list leaves out runs on a connection with
  the AI off, not shared with MCP, or not allowing the chat's provider;
  shows SQL for an assistant's run and none for the user's, a job's or the
  terminal's; hides an assistant's SQL that fails the outputs' checks or a
  combined statement with a part not shared with MCP. `stop_query` stops
  MCP's own run and a chat's run, and refuses a user's run, a job step
  (one whose SQL the AI wrote too), a terminal run and a run in another
  process; the reason and "don't run it again" reach the tool result; MCP
  lists both tools without `connection`; the busy message; cancel at EOF.
- UI: Running now from the store with its labels, ignoring the filters and
  "Show AI"; a run under 1 s not shown; Stop then "Stopping…"; the icon
  pulses; the history list reloads when a run leaves.
