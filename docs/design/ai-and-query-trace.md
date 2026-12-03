# Design: traces of the assistant's work and of each query

Status: draft for review (2026-12-03). Nothing built.

A trace answers two questions after the fact. What did the assistant (or an
MCP client) do in this conversation, and why was each step allowed? And
where did a query's time go: DataBrain, the network, the server or the
download? Today the answers are spread over the transcript
(`ai_messages`), the audit log (`ai_audit`), the history
(`query_history`) and the run's events, which the UI forgets. A trace
links them and adds the timings and reasons that are measured but thrown
away, or not measured at all.

## 1. Goals, users, non-goals

Users:

- A DataBrain user checking what the assistant or an MCP client did: which
  tools it called, what SQL ran where, what the policy decided and on which
  rule, who approved it, what went back to the model.
- A user (or a DataBrain developer reading a bug report) finding out why a
  query was slow: waiting for a session or a sign-in, running on the
  server, queued in the warehouse, downloading, spilling to disk, or the
  DuckDB join of a combined query.

Goals:

- One timeline per conversation turn in the app, and per MCP client
  session; one trace per statement run, from every origin (editor,
  notebook, dashboard chart, table explorer, job step, assistant, MCP,
  `dbr -i`).
- Links both ways: a tool step opens its query's trace; a history entry
  opens the step that caused it.
- The cheap part always on, the costly part only when asked.
- Nothing stored that the workspace doesn't already keep: no result
  values, no secrets, no unmasked PII.

Non-goals (v1):

- Catalog calls (listing, describe, completion), full exports, "Load
  into…" and EXPLAIN ANALYZE: they don't go through `QueryEngine::start`
  (as in Running now, docs/TODO.md). Exports have `ExportPhase` already.
- Sending traces anywhere (no OpenTelemetry, no upload). Export is a file
  the user saves.
- The server's plan. The Plan tab stays the place for it.
- The MCP client's own model calls: DataBrain never sees them.
- Changing any decision. Traces record what the checks decided; they
  never take part in deciding.

## 2. What exists today

| Piece | Where | What it keeps | Gap |
|---|---|---|---|
| Transcript | `ai_messages` (`add_ai_message`, redacted by `redact_json`) | user turn, assistant text and tool calls, tool results as sent to the model, tokens per model reply | no timings, no model request errors, no link to the query; MCP has none |
| Audit | `ai_audit` (`add_audit`, `ToolContext::audit_on`, `gate.rs`) | tool, args, decision (`allowed`, `approved`, `denied`, `blocked`, `error`, `approved by MCP client`, `executed`), summary | the decision's reason is free text; no rule; "approved" doesn't say by the user or Auto-approve; no duration; MCP rows have `session_id` NULL; never pruned |
| Usage | `ai_usage`, `AgentEvent::Usage`, `Metering` (Kiro) | tokens, credits | per call, not per request in a turn |
| History | `query_history` (`add_history` in `run_job`) | SQL (redacted), `started_at`, `duration_ms`, rows, status, error, origin, `group_id` | no phases, no run id, no link to the AI step |
| Run events | `JobEvent::StatementFinished.server_ms`, `Downloading.elapsed_ms` | server time on Snowflake and Databricks only | `server_ms` counts from `run_statement`'s start, so it includes waiting for the session; lost after the run |
| Running now | `RunInfo`, `running_queries` (v29) | origin, statement, SQL, stop reason | no phase ("downloading"), no link to a conversation |
| Time limit | `run_and_wait_within`, `TimeLimit`, `ai_query_time_limit_secs` | stop via `cancel_with` and `STOPPED` | the trace should say "stopped at the 10 min limit" |

Agent loop facts this design relies on (`agent.rs` `Agent::run`): one
`provider.chat_stream` per step, up to `max_steps` (12, `ai_api.rs:401`);
tool results cut at 16,000 characters; `fit_context` drops old tool
results past 200,000 characters; providers do not retry (`providers.rs`
has no retry; a cut stream is the error "answer was cut off"). Kiro runs
whole turns: no per-request tokens, credits per turn, tools through
`McpHttp` and the same `ToolContext`.

## 3. The conversation trace

### 3.1 Shape

One `ai_traces` row per unit of work:

- App chat: one per turn (`Agent::run`'s `run_id`), with the conversation's
  `session_id`. The conversation's trace is its turns in order.
- Kiro: the same, `caller = kiro`.
- MCP: one per MCP server process, which serves one client over stdio,
  opened at `initialize` with the client's `clientInfo` name and version
  (read in `handle_with`, ignored today) and the process's owner id (the
  `running_queries` owner).

Each row has ordered steps (`ai_trace_steps`). Step kinds:

| Kind | Recorded where | Fields (besides start and duration) |
|---|---|---|
| `user` | `Agent::run` after `add_ai_message(user)` | message id, mode, @-mentioned outputs, extra connections, knowledge tables retrieved (count, names) |
| `model` | around `provider.chat_stream` in the step loop | provider id and kind, model, tokens in/out, time to first event (TTFT), stop reason, tool calls asked for, chars sent, tool results `fit_context` dropped, outcome: `ok`, `empty`, `cut_off`, `error` (redacted text), `cancelled` |
| `tool` | `ToolContext::call` | tool, connection used (`connection_used`, never the model's argument), args (redacted, SQL cut at 8 KB), decision and **rule** (§3.2), audit id, approval (§3.3), time limit, history ids or group id of the query it ran, result summary (§3.4), error |
| `answer` | where `AgentEvent::Finished` is sent | message id, characters |
| `end` | every way out of `run` | `done`, `steps_limit` ("Stopped after 12 steps"), `stopped` (Stop, the chat closed, MCP `notifications/cancelled`), `failed` |

The transcript keeps the text; a step points at the message by id and
never copies it.

### 3.2 Why the policy decided as it did

`Decision` carries only a sentence for the model. Add a code next to it,
so the trace (and later the UI) can say which rule applied without
parsing text:

- `SqlReview.rule: Rule`, set at each return in `decide`,
  `read_only_decision` and `function_writes` (`policy.rs`): `AiOff`,
  `RunQueryNever`, `NoSql`, `ReadOnly { keyword }`, `WritesOff { kind }`,
  `Production`, `AskWrite { missing_where }`, `AskSession`,
  `AskRead`, `AutoRead`, `UnknownFunctions { names }` (Confirm or Ask).
- Table rules: `access::check_sql`'s refusal becomes `TableDenied {
  table, list: read|write }` or `TablesUnknown` (rules set, tables can't be
  told).
- Around them: `ProviderNotAllowed`, `OtherConnection { id }` (a tool's
  `connection` argument; its own policy applied), `McpNotShared`,
  `AppOnlyTool`, `EditorTool`, `Malformed` (cut-off arguments).
- Combined queries (`tools/combined.rs`): one rule per part (`Part {
  name, connection_id, rule }`) plus the outer query's, and
  `CombinedOneApproval`.
- Masks applied (§3.4) and the time limit are recorded with the step, not
  as rules: they don't refuse.

`Rule` is set after the decision is made, from the same branch. Policy
tests stay as they are (decisions unchanged) and a table test checks that
each refusing and allowing path reports its rule.

### 3.3 Approvals

The step records the card and its answer:

- kind: `ask`, `confirm` (`only_user`), `combined`; the question text.
- asked at and answered at (the wait, up to `ANSWER_WAIT`, 10 min; MCP
  elicitation up to `DATABRAIN_MCP_ELICIT_SECS`).
- by: `user`, `auto` (Auto-approve), `mcp_client` (`mcp_client_approves`),
  `mcp_user` (elicitation accepted), or the reason for no approval:
  `declined`, `no_answer`, `expired`, `stopped`, `blocked` (Confirm over
  MCP, no elicitation).
- edited: the proposed and the approved SQL, both redacted; the UI shows
  the diff. A re-review after the edit is a second rule on the same step.

The backend can't tell Auto-approve from a click today:
`respondApproval` in `aiStore.ts` sends `{ approved, detail }`. It adds
`auto: true` when Auto-approve answered. This is a record only: `gate`
never reads the flag, and `autoApprovable` still refuses `only_user` and
`combined` cards (a test checks that the same answer with and without
`auto` gives the same outcome).

### 3.4 What went back to the model

Per tool result: rows in the result, rows sent (`max_rows_to_model`, the
1,000-row cap of `cap_rows`, the 200 of `query_result`), whether rows were
shared at all (`share_result_rows`, for a combined query every part,
`join_summary`), characters sent and whether the 16,000 cut applied,
masked column names (from `pii_mask`'s `Vec<bool>` and the names), and
`whole: true` when the result was masked whole (a hidden or opaque table,
a view without a definition). Never a value.

## 4. The query trace

### 4.1 Phases

Recorded per statement in `run_job` / `run_statement` / `collect_stream`
with `Instant` stamps. Times are offsets from the statement's start.

| Phase | Measured from → to | Always |
|---|---|---|
| `plan` | `start`'s split, classification, binding, checks (`safety_reasons`, read-only), once per run, shown on its first statement | yes |
| `confirm` | `NeedsConfirmation` → the confirmed run (production, write without WHERE) | yes (a flag, the wait is the user's) |
| `session` | `session_for`: `cached` (≈0) or `opened`, split into `prepare` (Oracle thin download), `credentials` (keychain, browser sign-in, token exchange), `tunnel`, `connect`; also waiting on `ConnectGate` for another opener | yes |
| `begin` | `begin_if_manual` | yes |
| `submit` | `session.execute(…)` → it returns a stream | yes |
| `server` | → `Downloading` where the connector sends it (Snowflake, Databricks), else → first event | yes |
| `first_row` | → the first `Batch` | yes |
| `fetch` | first batch → `Done`: rows, bytes kept, batches, the longest gap between batches | gap only when detailed |
| `spill` | the result moved to disk (`spill_start`): when, bytes written | yes |
| `finish` | `Done` → files flushed (`flush_deferred`, `write_files`) | yes |
| `stop` | cancel asked → the stream ended: who (Stop, History Stop from another process, the time limit, `stop_query`, MCP cancel, the job runner), reason, how long the driver took to stop | yes |

`server_ms` becomes the `server` phase measured from `submit`, so waiting
for a session no longer counts as server time (RunStatus's "on the
server" line reads it).

Combined statements: each part gets its own trace (its history row is
written by `run_part`, and its trace goes with the held row, `Held`, so a
discarded attempt drops both), plus on the join: `pushdown` (describes),
per part `load` (into DuckDB, `load_outputs`), `join` (the outer query),
`reused` parts. Notebook cells, dashboard charts, the table explorer and
job steps go through the same loop and need nothing of their own.

### 4.2 What the server says

A new `StreamEvent::Server(ServerReport)` in `connector-core/src/stream.rs`,
sent any number of times before `Done` (merged): `query_id`,
`elapsed_ms`, `queued_ms`, `compile_ms`, `bytes_scanned`, `rows_produced`,
`cache_hit`, `retries: Vec<(what, ms)>`. A variant, not a field of
`ExecSummary`, so connectors that report nothing don't change. Its
consumers (`collect_stream`, `export.rs`, `load.rs`, `outputs.rs`,
`QueryStream::collect`) ignore it except the first.

| Connector | Free with the result (basic) | Extra call (detailed, or the "Server details" button) | Otherwise |
|---|---|---|---|
| Snowflake | `queryId` in the response `data`; server time (to `Downloading`) | `INFORMATION_SCHEMA.QUERY_HISTORY_BY_SESSION` for the query id: compile, queued, execution, bytes scanned; on the `Meta` session; button only (may need the warehouse) | |
| Databricks | `statement_id`; server time; link refreshes as retries (`download.rs`) | Query History API (`/api/2.0/sql/history/queries`, by statement id): execution, compilation, queue, read bytes; button only | |
| BigQuery | job id, `totalBytesProcessed`, `cacheHit` (already read in `stream`) | `jobs.get`: creation/start/end times (queued, run), slot ms, bytes billed; not billed, one GET: in detailed mode | |
| ClickHouse | `query_id` (DataBrain sets it), `X-ClickHouse-Summary` (read rows and bytes, elapsed where the server sends it), `send`'s retries | `system.query_log` for the id: button | |
| PostgreSQL, Redshift | backend pid once per session (detailed, at connect) | Redshift `pg_last_query_id()`: detailed | no server time in the protocol: `first_row` is the best measure |
| MySQL / MariaDB | `CONNECTION_ID()` once per session (detailed) | | as PostgreSQL |
| SQL Server | `@@SPID` once per session (detailed) | | `SET STATISTICS TIME` changes the messages the user sees: not used |
| Oracle (Instant Client) | SID once per session (detailed) | `V$SQL` needs privileges: not used | `first_row` |
| Oracle (thin helper) | the helper's exec and per-page fetch times and the XMLTYPE convert-and-retry, in the exec reply: the next helper release after 0.1.11 (downloaded, not bundled) | | until then wall time, as Instant Client |
| DuckDB, SQLite | local: `server` = execution | | no id |
| MongoDB | driver command events (`mongodb` 3.6 `CommandSucceededEvent` duration per `find`/`getMore`) where cheap to attach | | wall time |
| Neo4j | | | `neo4rs` 0.8 doesn't expose the result summary: wall time, said in the trace |

Where a row says "no", the trace says why in one line ("PostgreSQL doesn't
report server time; the time to the first row is the closest measure"),
from a `server_timing_note()` on the connector's `SourceTraits`
(`ui/src/lib/sourceTraits.json` regenerates).

The button runs only on the user's click, on the `Meta` session, as a read
of the server's own history views; it is not offered to the assistant or
MCP.

### 4.3 Basic and detailed

- **Off:** nothing new is stored or sent. The audit, history and
  transcript stay as today (the audit is a safety record, not a trace).
- **Basic (default, open question 1):** §4.1 stamps, §4.2's free column,
  §3 steps.
- **Detailed:** adds batch gaps, session ids at connect, BigQuery
  `jobs.get`, Redshift's query id. For a time of debugging, it turns
  itself back to basic after 24 hours.

Setting `trace_level` (`off`, `basic`, `detailed`) in Settings → Queries,
read per run as `ai_query_time_limit` is, so the MCP server and the job
runner follow it without a restart.

## 5. Storage

### 5.1 Migration v31

```sql
-- one statement's trace, kept and pruned with its history row
ALTER TABLE query_history ADD COLUMN run_id TEXT;        -- the engine's job id
ALTER TABLE query_history ADD COLUMN stmt_index INTEGER;
ALTER TABLE query_history ADD COLUMN trace_json TEXT;    -- QueryTrace; NULL when off
ALTER TABLE query_history ADD COLUMN ai_step INTEGER;    -- ai_trace_steps.id that ran it
ALTER TABLE running_queries ADD COLUMN phase TEXT;       -- connecting, on the server, downloading, fetching
ALTER TABLE running_queries ADD COLUMN ai_step INTEGER;
CREATE TABLE ai_traces (
    id            TEXT PRIMARY KEY,
    session_id    TEXT REFERENCES ai_sessions(id) ON DELETE CASCADE, -- NULL: MCP
    caller        TEXT NOT NULL,      -- agent, kiro, mcp
    owner         TEXT NOT NULL,      -- process (running_queries.owner)
    client        TEXT,               -- MCP clientInfo "name version"
    provider_id   TEXT,
    model         TEXT,
    connection_id TEXT,
    started_at    INTEGER NOT NULL,
    ended_at      INTEGER,
    status        TEXT,
    end_reason    TEXT
);
CREATE INDEX ai_traces_session ON ai_traces (session_id, started_at);
CREATE INDEX ai_traces_started ON ai_traces (started_at);
CREATE TABLE ai_trace_steps (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    trace_id      TEXT NOT NULL REFERENCES ai_traces(id) ON DELETE CASCADE,
    seq           INTEGER NOT NULL,
    kind          TEXT NOT NULL,
    started_at    INTEGER NOT NULL,
    duration_ms   INTEGER,
    tool          TEXT,
    connection_id TEXT,
    decision      TEXT,
    rule          TEXT,
    audit_id      INTEGER,
    message_id    INTEGER,
    group_id      TEXT,
    data_json     TEXT NOT NULL       -- redacted, at most 8 KB
);
CREATE INDEX ai_trace_steps_trace ON ai_trace_steps (trace_id, seq);
```

The query trace is a column, not a table: one INSERT per statement as
today, pruned with the row (`HISTORY_LIMIT` 5,000, `history_retention_days`
30), deleted with it, and never read by `list_history` (`HISTORY_COLUMNS`
leaves it out; `history_trace(id)` reads it). Typical size 300 to 800
bytes; capped at 4 KB (`retries` and notices are counted past that).
`add_audit` returns its id for `audit_id`. A step's query is found by
`query_history.ai_step` (several statements, or a combined group's
`group_id`), so the step holds no copy of the history.

### 5.2 Retention and size

- App turns go with their conversation (`ON DELETE CASCADE`;
  `prune_ai_history` already deletes conversations past
  `ai_history_retention_days`).
- MCP traces: the same retention on `started_at`, in `prune_ai_history`.
- At most 50,000 steps in all, oldest traces deleted first, checked once
  per trace end (not per step). An MCP trace past 2,000 steps continues
  as a new trace with the same client (open question 4).
- `ai_audit` is unchanged here (kept, not pruned). Its pruning is a
  separate decision.

### 5.3 What is never stored

- Result values: no step or trace holds a value from a result. Only
  counts, column names and masked column names.
- Secrets: every text goes through `redact_text` (SQL, errors, notices,
  the question) and `redact_json` (args) before it is written, as the
  audit and the transcript do. Provider errors go through it too (a key
  echoed in a 401 body).
- Connection hosts, user names, URLs: not in the trace; it names the
  connection id, and the UI and the export show its name.
- Model text: stays in `ai_messages`; the trace points to it.

SQL literals the model wrote (`where email = 'a@b.c'`) are kept as
History keeps them; PII rules mask result columns, not literals. The
export can leave SQL out (§5.5).

### 5.4 The MCP process and the job runner

The MCP server (`cli/mcp.rs`), `dbr -i` and `databrain-jobs` write the
same workspace (WAL). The query trace needs nothing more: it rides on
`add_history`. The MCP process opens its `ai_traces` row at `initialize`
and queues steps to one background writer (as `meta_writer.rs` does for
the explorer cache), which writes every second or every 50 steps in one
transaction and flushes in `cli::end_process`. A killed process loses at
most a second of steps; the audit row, written at once by `gate`, stays.
The app reads MCP traces from the workspace and reloads an open one every
2 s while its `ended_at` is NULL and its owner is alive (seen in
`running_queries`' owners or within 60 s).

### 5.5 Export

"Export trace…" on a conversation, a turn, an MCP session or a run writes
one JSON file: app version, OS, connector kinds, the steps, the linked
query traces, connections by name and kind only. The text is redacted
again when exported. A checkbox, "Leave out SQL and error text", replaces
them by their length and kind (open question 3). The file is written only
where the user picks.

## 6. UI

- **AI panel:** a "Trace" button in the conversation header (and in
  Sessions.tsx for past ones) opens a timeline. Each turn is a row group:
  the question, then each step as a bar on a shared time axis (model
  requests in one colour, tools in another, the wait for an approval
  hatched). A row shows: kind, tool and connection, decision and rule in
  words ("Asked: read on a production connection" / "Refused: table
  `hr.salaries` is not in the read list"), approval ("by you, edited",
  "Auto-approve", "by the MCP client"), tokens and TTFT for a model
  request, rows sent and masked columns for a result, the time limit and
  whether it stopped the query. A query step links to its query trace.
- **MCP sessions:** listed in the AI panel's History under "MCP clients"
  with the client's name, start, end and tool count. Same timeline, no
  model rows ("The client's model is not visible to DataBrain").
- **Run status:** a "Trace" section in `RunStatus.tsx` per statement: a
  waterfall of §4.1's phases with the server's report (query id with copy,
  bytes scanned, queued), the connector's note when it reports nothing,
  and "Server details" where §4.2 offers it. It opens on its own when the
  statement ran past `slow_query_seconds`, next to the column-type tips
  (`TipsBar.tsx`). The live run shows the phase it is in.
- **History:** an entry's menu gets "Trace" (the same waterfall); an
  AI/MCP entry also "Open in the conversation trace". Filters: origin,
  phase that took longest (session, server, download), "slower than N s",
  "stopped".
- **Running now:** each row shows its phase (`running_queries.phase`) and,
  for an assistant or MCP run, a link to its step.

The `StatementFinished` and `StatementFailed` events carry the
`QueryTrace` (so the Trace section needs no call); `AgentEvent::TraceStep`
sends steps of an app turn as they are recorded. New commands:
`history_trace`, `ai_traces`, `ai_trace_steps`, `export_trace`,
`server_details` (contracts test, bindings). The waterfall is plain
elements and CSS; no chart library.

## 7. Performance and size

Budget:

- Per statement: at most 5 µs more on `engine/select_1` (today about
  140 µs): about ten `Instant::now` (25 ns each), one `QueryTrace`
  serialized (1 to 2 µs), and its bytes in the INSERT `add_history` already
  makes. No extra statement, no extra lock.
- Per row: nothing. Per batch: one `Instant::now` in detailed mode only.
- Per token stream: two stamps per model request (sent, first event) and
  one counter; nothing per `TextDelta`.
- Per tool call: the step is kept in memory and written with the step's
  other rows in one transaction when the model step ends, through
  `blocking`; `redact_json` of its args (the same cost as the audit, which
  already does it).
- MCP: the background writer above.

Bench paths (crates/bench/src/paths.rs, docs/PERFORMANCE.md rows):

- `workspace/history_add_traced`: `history_add` with a 600-byte trace
  (budget as `history_add`: the trace is numbers and DataBrain's own
  codes, with no SQL or server text to redact).
- `workspace/ai_trace_steps_write`: one model step and five tool steps in
  one transaction.
- `workspace/ai_trace_load`: a conversation of 40 turns, 400 steps.
- `ai/trace_step_redact`: a tool step with a 4 KB SQL argument.
- `engine/` group before and after; compare with the baseline.

Size: no new dependency. `serde`, `serde_json`, `rusqlite`, `uuid`,
`parking_lot` and `tokio` are already in `Cargo.lock`. Code only, well
under 100 KB in the no-DuckDB build. The Oracle helper release is a
download, not in the bundle.

## 8. Change impact

Per docs/CHANGE_IMPACT.md:

- **Running queries:** `RunInfo.phase`, published as `phase`; `RunPlace`
  unchanged. MCP and `dbr` publish it too (`cli::as_process`).
- **Combined queries:** a part's trace travels with its held history row
  (`Held`); a new retry path must drop or keep both. Reused parts have no
  trace of their own (the join says `reused`).
- **The assistant's combined run:** per-part rules and masks in the step.
- **Statement classification / AI policy:** `Rule` codes (§3.2); allowed
  and refused tests; decisions unchanged.
- **PII masking:** the step lists masked names; `pii_mask`'s result is read,
  not changed.
- **Password redaction:** every trace text goes through it; the export
  redacts again; the `redact/` bench.
- **Connector and Session traits, streams:** `StreamEvent::Server`, its
  consumers; `SourceTraits.server_timing_note` (regenerated JSON).
- **Result store:** `spill_start` reports when and how much.
- **Command-line modes, driver setup:** MCP's trace session and writer;
  `dbr` and `databrain-jobs` need nothing beyond `add_history`.
- **Workspace schema:** v31; the version guard and backup test; MCP and
  the job runner open the same file.
- **AI usage counting:** model steps hold tokens; `ai_token_totals` keeps
  reading `ai_messages` and `ai_usage` (no double count).
- **Tauri commands and events, bindings:** §6's commands, the event
  payloads, the e2e mock.
- **Jobs:** a step's history row carries its trace; the job run log links
  to it by history id.

Features that emit a query trace: query tabs, notebooks, dashboard charts,
table explorer (`Origin::Explorer`), job steps, `dbr -i`, the assistant,
MCP. Features that emit a conversation trace: chat (all modes:
Generate, Edit, Fix, Explain, Analyze, Optimize), Kiro, MCP. Inline
completion and test data's "Generate values with AI" are single calls
counted in `ai_usage`; they get no trace (v1).

## 9. PRs

0. **Rule codes.** `SqlReview.rule`, access refusals, the rules around
   `call`, combined parts; `add_audit` returns its id. Tests: a table of
   SQL × policy covering each rule, allowed and refused (read on
   auto-read, read on ask, write with writes off, read-only, production,
   unknown functions Confirm, table denied, tables unknown, provider not
   allowed); the existing policy tests pass unchanged.
1. **Query trace.** v31, §4.1 phases, `trace_level`, `history_trace`, the
   RunStatus section and History's "Trace", `server` measured from
   `submit`. Tests: off stores NULL; a run that waits for a session shows
   it in `session`, not `server`; a stopped run records who and why (time
   limit, Stop, another process); `trace_json` holds no SQL, error or
   notice text (a failing `CREATE USER u IDENTIFIED BY 'pw'`: neither its
   SQL nor `pw` is in it) while numbers and DataBrain's own codes are,
   and the history row keeps its redacted error as today; combined
   parts' traces dropped with a discarded attempt. Bench.
2. **Server reports.** `StreamEvent::Server`; Snowflake, Databricks,
   BigQuery, ClickHouse with `mock_http.rs`; DuckDB and SQLite; the notes
   for the rest; Running now's phase. the Oracle helper release as its own PR.
3. **App conversation trace.** Tables, agent-loop steps, tool steps,
   approvals (`auto` flag), result summaries, links, the AI panel's
   timeline, `AgentEvent::TraceStep`. Safety tests, both ways: a
   `pii_columns` column's value never appears in any trace row or export,
   and its name does; a masked-whole result lists `whole`, an unmasked
   column's count appears; a secret in a tool argument is `***`, a plain
   argument is kept; the `auto` flag doesn't let a `Confirm` card through.
4. **MCP and Kiro.** MCP session trace, the background writer and flush,
   elicitation and client approvals, Confirm blocked; Kiro tool steps and
   credits. Tests: the app reads an MCP process's trace (in
   `mcp_cli.rs`); a killed process leaves its audit rows.
5. **Export, server details, filters.** Export with redaction (both ways,
   and the "leave out SQL" checkbox), "Server details" (user only: a call
   from the assistant or MCP is refused, tested), History filters,
   retention and the 50,000-step cap.
6. **Docs.** FEATURES, ARCHITECTURE (§7, §10, §13), CHANGE_IMPACT (a
   "Traces" row: what must emit one), PERFORMANCE rows, TODO for what is
   deferred (exports and loads, catalog calls, inline completion).

Each PR: tests both ways where it touches safety, the checks in AGENTS.md,
a code review, then merge.

## 10. Open questions

1. Default level: basic on for everyone (timings and steps kept locally,
   with history and conversations), or off until the user turns it on?
2. "Server details" for Snowflake and Databricks: a button only (they may
   wake a warehouse or count against API limits), or also automatic for
   statements past the slow-query threshold in detailed mode?
3. Export: include SQL and server error text (redacted) by default, or
   leave them out by default for reports shared outside the team?
4. MCP: one trace per MCP server process (one client), or a new trace
   after an idle gap (say 30 minutes) for clients that stay connected for
   days?
