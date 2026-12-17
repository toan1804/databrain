# Design: traces of the assistant's work and of each query

Status: approved (2026-12-03), with the decisions from three reviews
(§0). Built in the PRs of §9.

A trace answers two questions after the fact. What did the assistant (or an
MCP client) do in this conversation, and why was each step allowed? And
where did a query's time go: DataBrain, the network, the server or the
download? Today the answers are spread over the transcript
(`ai_messages`), the audit log (`ai_audit`), the history
(`query_history`) and the run's events, which the UI forgets. A trace
links them and adds the timings and reasons that are measured but thrown
away, or not measured at all.

## 0. Decisions from the first review

1. **On by default.** Tracing is on for everyone, with an off switch in
   Settings → Queries. There is one level: the "detailed" level of the
   first draft is gone (its parts are either cheap enough to keep always
   or moved to the Server details button).
2. **Server details is a button, for every database.** It reads what the
   server keeps about a run (§4.3), only when the user clicks it, never on
   its own, never for the assistant or MCP. A database with nothing to
   read says why.
3. **Exports leave out SQL and error text by default.** A checkbox adds
   them (redacted) (§5.5).
4. **One trace per MCP server process**, with the steps it keeps capped:
   the newest 2,000 in full, older ones folded into a summary per tool
   (§5.2).
5. **Every AI provider, not only Kiro.** The model side of a trace is the
   same for every provider; each adapter reports what its API gives
   (§3.5), and a provider added later must do the same.
6. **The session's server id is read only when the user asks for it.** By
   default it is read on the first Server details click for a run. A
   setting, "Find runs again on the server" (off by default), reads it when
   each session opens instead, so Server details also works after that
   session has closed (§4.2, §4.4).
7. **The button always shows.** When the login lacks a privilege, a click
   says which one and gives the statement a DBA can run to grant it
   (§4.3). DataBrain never hides the button after a check: the user would
   never learn why it was missing.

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
has no retry; a cut stream is the error "answer was cut off"). Three
HTTP adapters serve eight provider kinds (§3.5); Kiro runs whole turns in
`kiro-cli` and calls DataBrain's tools through `McpHttp` and the same
`ToolContext`.

## 3. The conversation trace

### 3.1 Shape

One `ai_traces` row per unit of work:

- App chat, with any provider: one per turn (`Agent::run`'s `run_id`),
  with the conversation's `session_id`, the provider and the model. The
  conversation's trace is its turns in order. A conversation that
  switches provider or model mid-way shows it per turn.
- MCP: one per MCP server process, which serves one client over stdio,
  opened at `initialize` with the client's `clientInfo` name and version
  (read in `handle_with`, ignored today) and the process's owner id (the
  `running_queries` owner).

Each row has ordered steps (`ai_trace_steps`). Step kinds:

| Kind | Recorded where | Fields (besides start and duration) |
|---|---|---|
| `user` | `Agent::run` after `add_ai_message(user)` | message id, mode, @-mentioned outputs, extra connections, knowledge tables retrieved (count, names) |
| `model` | around `provider.chat_stream` in the step loop (every HTTP provider) | the provider's `ModelReport` (§3.5): model, timings, tokens, request id; plus tool calls asked for, chars sent, tool results `fit_context` dropped, outcome: `ok`, `empty`, `cut_off`, `error` (redacted text, HTTP status), `cancelled` |
| `agent_tool` | a provider that runs its own agent (Kiro's `tool_call` updates that aren't DataBrain tools) | the tool's title, the length of its input and output (not their text: a shell or a file read can print data and secrets redaction can't tell), duration, status; DataBrain doesn't decide these, the provider does |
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

### 3.5 Model requests, for every provider

Each model request becomes one `model` step. What it holds is the same
for every provider; what fills it depends on what the provider's API
sends.

**Measured by DataBrain, for every HTTP provider** (in `agent.rs` around
`chat_stream`, and in the adapters where noted):

- `sent`: the request leaves (after the body is built).
- `headers`: the response's status line arrives (time to first byte;
  slow here means the provider queued it or the network is slow).
- `first_token`: the first `ChatEvent` (text or tool call).
- `done`: `ChatEvent::Done`, or the error.
- Characters sent and received, number of tool calls, the stop reason.

**Reported by the provider**, through a `ChatEvent::Report(ModelReport)`
next to `Usage` (adapters that don't know a field leave it empty, and the
trace says "not reported"):

```
ModelReport {
    request_id,          // the provider's id, to quote to its support
    model,               // the model that answered (may differ from the one asked: routers, aliases)
    input_tokens, output_tokens,
    cached_input_tokens, // prompt cache hits
    reasoning_tokens,    // thinking tokens, billed as output
    cost,                // when the provider returns it
    rate_limit,          // remaining requests/tokens, and Retry-After on a 429
}
```

| Provider kind (`ProviderKind`) | Adapter | Request id | Tokens | Cached / reasoning | Cost | Rate limits |
|---|---|---|---|---|---|---|
| OpenAI | OpenAI | `x-request-id` header | `usage` (`stream_options.include_usage`, sent today) | `prompt_tokens_details.cached_tokens`, `completion_tokens_details.reasoning_tokens` | no | `x-ratelimit-*` headers |
| Azure OpenAI | OpenAI | `apim-request-id` / `x-request-id` | `usage` | as OpenAI | no | `x-ratelimit-*` where the deployment sends them |
| OpenRouter | OpenAI | the generation id (`id` in the stream) | `usage` | as reported by the routed model | `usage.cost` with usage accounting on in the request | `429` with Retry-After |
| Databricks | OpenAI | the chunks' `id` | `usage` on the last chunk (`stream_options` is refused, so not asked for) | if sent | no | if sent |
| Snowflake Cortex | OpenAI | the chunks' `id` | `usage` (`stream_options.include_usage`) | if sent | no | if sent |
| Snowflake Cortex AI Gateway, Claude models | Anthropic (Messages API, bearer token) | as Anthropic | `message_start` / `message_delta` usage | as Anthropic | no | if sent |
| Ollama, LM Studio, other OpenAI-compatible (vLLM, llama.cpp, gateways) | OpenAI | whatever `id` the server sends | `usage` if the server sends it | if sent | no | if sent |
| Anthropic | Anthropic | `request-id` header | `message_start` / `message_delta` usage (read today) | `cache_read_input_tokens`, `cache_creation_input_tokens`; thinking tokens are part of output | no | `anthropic-ratelimit-*` headers |
| Gemini | Gemini | `responseId` in the body | `usageMetadata` (read today) | `cachedContentTokenCount`, `thoughtsTokenCount` | no | `429` with the retry delay in the error body |
| Kiro | `kiro.rs` (ACP over `kiro-cli`) | Kiro's session id | not sent | not sent | credits per turn (`_kiro_metadata`), context used % | not sent |

Kiro differs in shape, not in what the trace shows: DataBrain sends one
prompt and Kiro runs its own loop. So a Kiro turn has one `model` step
for the whole turn (start, first text chunk, end, credits, context %),
then DataBrain's tool steps as for any provider (they come through
`McpHttp` and `ToolContext::call`, with the same policy, rules and
approvals), and `agent_tool` steps for the tools Kiro runs itself. The
trace says "Kiro runs its own steps; DataBrain sees the tools it calls and
the credits".

A provider added later fills `ModelReport` from its API or leaves fields
empty; the adapter's SSE fixture test (as `providers.rs` tests do today)
checks each field it claims. This goes in docs/CHANGE_IMPACT.md and
docs/ARCHITECTURE.md next to the provider list.

Inline completion (`ghost.rs`) and test data's "Generate values with AI"
use the same adapters but are single calls counted in `ai_usage`; they
get no trace in v1.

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
| `fetch` | first batch → `Done`: rows, bytes kept, batches, the longest gap between batches | yes (one clock read per batch) |
| `spill` | the result moved to disk (`spill_start`): when, bytes written | yes |
| `finish` | `Done` → files flushed (`flush_deferred`, `write_files`) | yes |
| `stop` | cancel asked → the stream ended: who (Stop, History Stop from another process, the time limit, `stop_query`, MCP cancel, the job runner), reason, how long the driver took to stop | yes |

While the statement runs, each phase is sent as it begins
(`JobEvent::PhaseStarted`: the phase, a session step `wait`, `prepare`,
`tunnel`, `credentials` or `connect`, and its offset), so a slow statement
shows where it is before its trace comes with its finished or failed
event. Only with traces on, and only once the statement has run 200 ms
(the phases so far go out then, in order): a quick statement sends
nothing more than before. A combined statement's parts say nothing of
their own (the statement says `parts`, then `join` and the join's phases).

`server_ms` becomes the `server` phase measured from `submit`, so waiting
for a session no longer counts as server time (RunStatus's "on the
server" line reads it).

Combined statements: each part gets its own trace (its history row is
written by `run_part`, and its trace goes with the held row, `Held`, so a
discarded attempt drops both), plus on the join: `pushdown` (describes),
per part `load` (into DuckDB, `load_outputs`), `join` (the outer query),
`reused` parts. Notebook cells, dashboard charts, the table explorer and
job steps go through the same loop and need nothing of their own.

### 4.2 What each run captures from the server

A new `StreamEvent::Server(ServerReport)` in `connector-core/src/stream.rs`,
sent any number of times before `Done` (merged): `query_id`, the
session's server id, `elapsed_ms`, `bytes_scanned`, `rows_produced`,
`cache_hit`, `retries: Vec<(what, ms)>`. A variant, not a field of
`ExecSummary`, so connectors that report nothing don't change. Its
consumers (`collect_stream`, `export.rs`, `load.rs`, `outputs.rs`,
`QueryStream::collect`) ignore it except the first.

Only what comes free with the result is captured with every run. The
session's server id, which some databases need for Server details to find
the run again (§4.3), is read only when the user asks (§4.4's setting).

| Connector | With every run (free) | The session's server id (only on request) |
|---|---|---|
| Snowflake | `queryId`; server time (to `Downloading`) | |
| Databricks | `statement_id`; server time; link refreshes as retries (`download.rs`) | |
| BigQuery | job id, `totalBytesProcessed`, `cacheHit` (read in `stream` today) | |
| ClickHouse | `query_id` (DataBrain sets it), `X-ClickHouse-Summary` (rows and bytes read), `send`'s retries | |
| PostgreSQL, Redshift | | backend pid (`pg_backend_pid()`) |
| MySQL / MariaDB | | `CONNECTION_ID()` |
| SQL Server | | `@@SPID` |
| Oracle (both drivers) | | SID (`SYS_CONTEXT('USERENV','SID')`) |
| MongoDB | DataBrain's run id sent as the command's `comment` (find, aggregate, count, distinct) | |
| DuckDB, SQLite | local: `server` = execution | |
| Neo4j | | |

When the session's server id is read:

- **Default (setting off):** never. *Changed while building:* the design
  read it on the first Server details click, on the session that ran the
  run; that read is itself a statement there, and it changes what the
  session says of its last one (MySQL's `ROW_COUNT()` and `SHOW WARNINGS`,
  SQL Server's `@@ROWCOUNT`, the query PostgreSQL's `pg_stat_activity`
  and Oracle's `PREV_SQL_ID` show for it), and holds the tab while it
  runs. Server details now runs nothing on the user's session: without
  the id it finds the run by its text from the metadata session (below),
  PostgreSQL through the session whose last query is that text.
- **Setting on:** when each session opens, with the session's setup
  statements where the connector has some (time zone, `SET` options),
  else as one small query. Never per statement.

Without the session id, the button still matches by the statement's text
where the server keeps statistics by text: PostgreSQL
(`pg_stat_statements`), SQL Server (`sys.dm_exec_query_stats`), Oracle
(`V$SQL` by `SQL_FULLTEXT`) and Redshift (`SYS_QUERY_HISTORY` by text and
start time). Those are totals for that text, said so. MySQL and MariaDB
keep each open session's recent statements: without the id, this user's
sessions are searched for the text, the newest run first.

DataBrain never adds a comment to the SQL to find a run again: on Oracle
and SQL Server a different text is a new cursor and a new plan.

The Oracle thin helper's own exec and per-page fetch times would come in
its exec reply in the next helper release after 0.1.11 (downloaded, not
bundled); until then Oracle shows wall time as Instant Client does.

### 4.3 The Server details button

In the query trace (and in RunStatus for a finished run). It runs only
when the user clicks it, as a read of the server's own statistics, on the
connection's metadata session (`Meta`), never on the session the user is
working in, and never runs the user's query again. The assistant and MCP
clients can't call it (`server_details` is an app-only command; a test
refuses it for both). It is a `Session::server_details(run: &RunRef)`
method on every connector, returning the details or `Unsupported(reason)`.

| Database | What it reads | What it shows | Needs; otherwise it says |
|---|---|---|---|
| PostgreSQL | `pg_stat_statements` for the run's `query_id` (PG 14+, read from `pg_stat_activity` for the session's pid while it still shows that query), else for the normalized text | calls, mean and total time, rows, shared blocks hit and read: totals for this query text, not this run alone (said so) | the extension installed; "pg_stat_statements isn't installed on this server" |
| Redshift | `SYS_QUERY_HISTORY` by the session's pid and start time | queue, compile, execution time, rows, bytes scanned | nothing extra |
| MySQL | `performance_schema.events_statements_history` for the session's thread | time, lock time, rows examined vs sent, temporary tables, "no index used" | performance_schema on (the default); the server keeps the last 10 statements per session: "no longer in the server's recent history" after that |
| MariaDB | as MySQL | as MySQL | performance_schema is off by default on MariaDB: "turn on performance_schema to see this" |
| SQL Server | `sys.dm_exec_query_stats` (`last_*` columns) for the statement's text | last run's elapsed and CPU time, logical reads, rows, executions | `VIEW SERVER STATE` (`VIEW SERVER PERFORMANCE STATE` on 2022); "your login can't read query statistics" |
| Oracle | `V$SQL` for the session's `PREV_SQL_ID` (from `V$SESSION`) | executions, elapsed and CPU time per run and in total, buffer gets, disk reads, rows | read access to `V$SESSION` and `V$SQL`; `V$SQL_MONITOR` is not used (it needs the Tuning Pack licence) |
| ClickHouse | `system.query_log` for the `query_id`, `type = 'QueryFinish'` | rows and bytes read, memory, duration | the log is written every few seconds: "not in the server's log yet, try again in a moment" |
| Snowflake | `INFORMATION_SCHEMA.QUERY_HISTORY_BY_SESSION` for the `queryId` | compile, queued, execution time, bytes scanned, partitions scanned of total | it needs the warehouse: the button says so before it runs, if the warehouse is suspended |
| Databricks | Query History API (`/api/2.0/sql/history/queries`, by statement id, with metrics) | execution, compilation, queue time, bytes read, rows | nothing extra |
| BigQuery | `jobs.get` for the job id | queued and run time, slot time, bytes processed and billed, cache hit | nothing extra (free) |
| MongoDB | `system.profile` by the run's `comment` | docs examined vs returned, keys examined, plan summary, time | the profiler on for that database; "turn on the profiler (level 1) to see this" |
| DuckDB, SQLite | nothing | "the time shown is DuckDB's (SQLite's) own: there is no server" | |
| Neo4j | nothing | "Neo4j keeps no record of past queries to read; PROFILE runs the query again" | |

**When a privilege is missing**, the button stays and a click explains:
which privilege, why the server needs it, and a statement for a DBA, with
a Copy button:

| Database | Message | Statement for a DBA |
|---|---|---|
| SQL Server | "Your login can't read query statistics: it needs VIEW SERVER STATE (VIEW SERVER PERFORMANCE STATE on SQL Server 2022 and later)." | `GRANT VIEW SERVER STATE TO [login];` (2022+: `GRANT VIEW SERVER PERFORMANCE STATE TO [login];`) |
| Oracle | "Your user can't read V$SESSION and V$SQL, where Oracle keeps statement statistics." | `GRANT SELECT ON V_$SESSION TO user; GRANT SELECT ON V_$SQL TO user;` (or `SELECT_CATALOG_ROLE`) |
| PostgreSQL | "pg_stat_statements isn't installed" / "your user can't see other users' statements in it" | `CREATE EXTENSION pg_stat_statements;` (and `shared_preload_libraries`); `GRANT pg_read_all_stats TO user;` |
| MySQL | "Your user can't read performance_schema." | `GRANT SELECT ON performance_schema.* TO 'user'@'%';` |
| MariaDB | "performance_schema is off on this server." | `performance_schema=ON` in the server's config, then a restart |
| Redshift | "Your user sees only its own queries in SYS_QUERY_HISTORY." (still shown for its own) | `GRANT ROLE sys:monitor TO user;` for others' |
| Snowflake | "Reading query history needs the warehouse, which is suspended." (asks before resuming) | |
| Databricks | "Your token can't read this statement in query history." (its own statements need no extra permission) | a warehouse permission that shows other users' queries (CAN MANAGE, or CAN MONITOR where the workspace has it) |
| BigQuery | "Your account can't read this job's details." (the job's creator usually can) | a role with `bigquery.jobs.get`, e.g. BigQuery Resource Viewer |
| ClickHouse | "Your user can't read system.query_log." | `GRANT SELECT ON system.query_log TO user;` |
| MongoDB | "The profiler is off for this database." / "your user can't read system.profile" | `db.setProfilingLevel(1)`; the `dbAdmin` role on the database |

The message comes from the server's own error (permission denied, unknown
table, the extension missing), mapped per connector, never guessed
beforehand; an error the map doesn't know is shown as the server wrote
it. A test per connector covers the allowed case and each refusal.

The button's SQL per database is fixed text with the ids bound as
parameters (never built from the user's SQL), tested per connector with
its mock (`mock_http.rs` for the HTTP ones, the offline test patterns
for the others), plus live tests in CI's live job for PostgreSQL, MySQL,
MariaDB, SQL Server, Oracle, ClickHouse and MongoDB.

### 4.4 On or off

Two settings in Settings → Queries, read per run as
`ai_query_time_limit` is, so the MCP server and the job runner follow
them without a restart:

- **Trace queries and assistant work** (`trace_enabled`, default on):
  §4.1's phases, §4.2's free captures, §3's steps. Off: nothing new is
  stored or sent; the audit, history and transcript stay as today (the
  audit is a safety record, not a trace).
- **Find runs again on the server** (`trace_session_ids`, default off):
  reads the session's server id when each session opens (§4.2), so Server
  details finds the run by its session. Off: by its text (§4.2). Its help text says what
  it costs: one small query per new session on MySQL/MariaDB,
  PostgreSQL/Redshift, SQL Server and Oracle.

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
    caller        TEXT NOT NULL,      -- app, mcp
    owner         TEXT NOT NULL,      -- process (running_queries.owner)
    client        TEXT,               -- MCP clientInfo "name version"
    provider_id   TEXT,               -- NULL: MCP (the client's model isn't seen)
    provider_kind TEXT,               -- openai, anthropic, gemini, kiro, …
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
    kind          TEXT NOT NULL,      -- user, model, tool, agent_tool, answer, end, summary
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
- MCP traces: one per server process, however many calls it serves.
  Deleted past the same retention, on `started_at`, in `prune_ai_history`.
- Steps per trace: the newest 2,000 are kept in full. When a trace passes
  that, its oldest steps are folded into `summary` steps, one per tool
  (and one for `agent_tool`): calls, refused, approved by whom, errors,
  stopped by the time limit, total and longest time, first and last time.
  An app conversation rarely reaches it (12 steps per turn at most); a
  busy MCP client does. The fold runs every 100 calls past the cap and
  when the process ends (§5.4), not per step.
- At most 50,000 steps across all traces; past that the oldest traces go
  first. Checked once per flush or trace end.
- The safety record isn't lost by any of this: `ai_audit` keeps every tool
  call and its decision, unpruned, as today (its pruning is a separate
  decision). A summary step links to the audit rows it folded (by the
  range of audit ids).
- Query traces live in `query_history.trace_json` and are pruned with
  their row (5,000 rows, 30 days).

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
and writes each call's step as the app does: begun before the call runs
(so the queries it runs name it in their history rows), finished after,
each a small write under the workspace's write lock; the trace ends when
the client closes the connection (`serve_on`). (A background writer was
planned; it would leave a step's id unknown while its query runs.) A
killed process leaves its trace open and its steps written so far; the
audit row, written at once by `gate`, stays.
The app reads MCP traces from the workspace and reloads an open one every
2 s while its `ended_at` is NULL and its owner is alive (seen in
`running_queries`' owners or within 60 s).

### 5.5 Export

"Export trace…" on a conversation, a turn, an MCP session or a run writes
one JSON file: app version, OS, connector kinds, provider kinds and
models, the steps, the linked query traces, connections by name and kind
only. By default the SQL and the error and notice texts are left out:
each is replaced by its length and kind (`select`, `insert`, `error
ORA-00942`'s code). A checkbox, "Include SQL and error text (redacted)",
adds them, redacted again when exported. The file is written only where
the user picks.

## 6. UI

- **AI panel:** a "Trace" button in the conversation header (and in
  Sessions.tsx for past ones) opens a timeline. Each turn is a row group:
  the question, then each step as a bar on a shared time axis (model
  requests in one colour, tools in another, the wait for an approval
  hatched). A busy trace loads its newest 200 steps first and more as it
  scrolls; folded steps show as "1,240 earlier steps (summary)", opened
  per tool. A row shows: kind, tool and connection, decision and rule in
  words ("Asked: read on a production connection" / "Refused: table
  `hr.salaries` is not in the read list"), approval ("by you, edited",
  "Auto-approve", "by the MCP client"), tokens and TTFT for a model
  request, rows sent and masked columns for a result, the time limit and
  whether it stopped the query. A model row shows what §3.5 says the
  provider reported, and "not reported" for the rest; a Kiro turn shows
  its credits and Kiro's own tools. A query step links to its query
  trace.
- **MCP sessions:** listed in the AI panel's History under "MCP clients"
  with the client's name, start, end and tool count. Same timeline, no
  model rows ("The client's model is not visible to DataBrain").
- **Run status:** a "Trace" section in `RunStatus.tsx` per statement: a
  waterfall of §4.1's phases with the server's report (query id with copy,
  bytes scanned, queued), the connector's note when it reports nothing,
  and the Server details button (§4.3), for every database. The section
  opens on its own when the statement ran past `slow_query_seconds`, next
  to the column-type tips (`TipsBar.tsx`); the button still waits for a
  click. The live run shows the phase it is in.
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
- Per row: nothing. Per batch: one `Instant::now` (about 25 ns).
- Per session open: nothing by default. With "Find runs again on the
  server" on, the server id read with the setup statements, or one small
  query (MySQL/MariaDB, PostgreSQL/Redshift, SQL Server, Oracle). Nothing
  per statement either way.
- Per token stream: four stamps per model request (sent, headers, first
  event, done), the response headers read once, and one counter;
  nothing per `TextDelta`.
- Per tool call: the step is kept in memory and written with the step's
  other rows in one transaction when the model step ends, through
  `blocking`; `redact_json` of its args (the same cost as the audit, which
  already does it).
- MCP: two small writes per call (§5.4), and a fold every 100 calls past 2,000 steps.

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

- **AI providers** (`providers.rs`, `kiro.rs`): every adapter sends
  `ChatEvent::Report` with what its API gives (§3.5); a new provider kind
  must fill it or leave fields empty, with an SSE fixture test.
- **Connectors:** every connector implements `server_details` (§4.3) or
  returns `Unsupported` with its reason, and captures the id it needs
  (§4.2); docs/ADDING_A_CONNECTOR.md gets the step.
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
Generate, Edit, Fix, Explain, Analyze, Optimize) with every provider kind, and MCP. Inline
completion and test data's "Generate values with AI" are single calls
counted in `ai_usage`; they get no trace (v1).

## 9. PRs

0. **Rule codes.** `SqlReview.rule`, access refusals, the rules around
   `call`, combined parts; `add_audit` returns its id. Tests: a table of
   SQL × policy covering each rule, allowed and refused (read on
   auto-read, read on ask, write with writes off, read-only, production,
   unknown functions Confirm, table denied, tables unknown, provider not
   allowed); the existing policy tests pass unchanged.
1. **Query trace.** v31, §4.1 phases, `trace_enabled` (default on),
   `history_trace`, the RunStatus section and History's "Trace", `server` measured from
   `submit`. Tests: off stores NULL; a run that waits for a session shows
   it in `session`, not `server`; a stopped run records who and why (time
   limit, Stop, another process); `trace_json` holds no SQL, error or
   notice text (a failing `CREATE USER u IDENTIFIED BY 'pw'`: neither its
   SQL nor `pw` is in it) while numbers and DataBrain's own codes are,
   and the history row keeps its redacted error as today; combined
   parts' traces dropped with a discarded attempt. Bench.
2. **Server captures.** `StreamEvent::Server` and §4.2's captures for
   every connector (query ids, MongoDB's `comment`), the session id on
   request and the `trace_session_ids` setting; Running now's phase.
   Tests: each connector's capture with its mock or offline test; with
   the setting off no id is read when a session opens (counted with the
   mock), with it on exactly one read per session; tracing off reads
   nothing. The Oracle helper's timings as
   their own PR.
3. **App conversation trace.** `ChatEvent::Report` in the three HTTP
   adapters (an SSE fixture per provider kind of §3.5's table, both with
   and without each field), Kiro's turn step and `agent_tool` steps,
   tables, agent-loop steps, tool steps,
   approvals (`auto` flag), result summaries, links, the AI panel's
   timeline, `AgentEvent::TraceStep`. Safety tests, both ways: a
   `pii_columns` column's value never appears in any trace row or export,
   and its name does; a masked-whole result lists `whole`, an unmasked
   column's count appears; a secret in a tool argument is `***`, a plain
   argument is kept; the `auto` flag doesn't let a `Confirm` card through.
4. **MCP.** MCP session trace, the background writer and flush, the
   2,000-step fold into summary steps, elicitation and client approvals,
   Confirm blocked. Tests: the app reads an MCP process's trace (in
   `mcp_cli.rs`); a killed process leaves its audit rows; 2,500 calls
   leave 2,000 steps plus summaries whose counts add up, and every call
   is still in `ai_audit`.
5. **Export and filters.** Export with redaction (both ways; SQL and
   error text left out by default, included only with the checkbox),
   History filters, retention and the 50,000-step cap.
6. **Server details button.** `Session::server_details` for every
   connector (§4.3's table), its UI, and the refusal for the assistant and
   MCP (tested both ways). The text match without an id, and each missing
   privilege's message and grant statement (from the server's real error
   in the live job, with a login lacking it). Live tests in CI for the
   servers the live job runs; mocks for the cloud ones; each
   `Unsupported` reason tested.
7. **Docs.** FEATURES, ARCHITECTURE (§7, §10, §13), CHANGE_IMPACT (a
   "Traces" row: what must emit one; providers and connectors), PERFORMANCE rows, TODO for what is
   deferred (exports and loads, catalog calls, inline completion).

Each PR: tests both ways where it touches safety, the checks in AGENTS.md,
a code review, then merge.

## 10. Open questions

None left from the reviews so far. Questions that come up while building
are asked in the PR that meets them.
