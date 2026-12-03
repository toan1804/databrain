# Query engine

`crates/query-engine` is the one place that opens database sessions and runs statements on them. The UI commands (`crates/app/src/api/`), the AI tools (`crates/ai/src/tools/`), MCP and job steps (`crates/app/src/jobs.rs`) all call the same `QueryEngine`. This page says what the crate owns, which session runs what, how a run goes from `RunRequest` to events and stored rows, and which safety checks live here.

Main files:

| File | What it holds |
|---|---|
| `lib.rs` | `QueryEngine`, its shared state, `RunRequest`, `RunResponse`, `PlannedStatement`, `JobHandle`, `Live` |
| `connect.rs` | Credentials per connection, SSH tunnel, connect timeout, `test_connection` |
| `probe.rs` | DNS and TCP check before a driver connects (`target`, `reach`) |
| `sessions.rs` | `session_for`, idle close, `disconnect`, `reconnect`, `close_tab`, manual commit, `with_meta` / `with_tab` |
| `run.rs` | `plan`, `bind_parameters`, `safety_reasons`, `start_run`, `run_and_wait`, `run_job`, `collect_stream`, `cancel` |
| `events.rs` | `JobEvent`, `EventSink`, `EventHub`, `StatementOutcomeView`, export progress types |
| `outputs/registry.rs` | `OutputRegistry` (handles, names, versions, pinning, budget, snapshots); the only code that frees a result's rows (`release_result`, `drop_history_result`; `ResultStore::remove` is for it alone) |
| `outputs/duckdb.rs` | `OutputTables` (DuckDB `results.<name>`), the types SQL sees (`sql_ready`) |
| `compare.rs` | Compare SQL for two outputs (column pairs, canonical values, summary, key candidates) |
| `load.rs` | Load steps: `load_rows`, `write_output`, `dry_run_load`, `check_load_target` |
| `edit.rs` | Grid edits: `source_table`, `edit_target`, `edit_statements`, `apply_edits` |
| `guard.rs` | `guarded`: the one way work starts on a connection: the read-only and production rules for its `Intent` (`check_intent`), then the session's claim |
| `plan.rs` | `explain`, `estimate_cost`, plan parsers per engine |
| `export.rs` | Full export: `export_query`, `cancel_export` |
| `metadata.rs` | Catalog reads on the metadata session |
| `schema_diff.rs`, `related.rs` | Schema compare and its script; foreign-key links of a result |
| `testdata.rs`, `testdata_pattern.rs` | Made-up rows for a table |
| `error.rs` | `EngineError` and conversions |

## What the crate owns, and what it doesn't

Owns: live sessions and their tunnels, which run may use which session, running statements and stopping them, the read-only and confirmation checks of a run, run events, output handles and their memory budget, loads, grid edits, plans, full exports, catalog calls.

Does not own:

| Thing | Where |
|---|---|
| Talking to a database (`Session::execute`, catalog queries, server-side cancel) | `crates/connectors/*`, trait in `crates/connector-core/src/lib.rs` |
| Splitting and classifying SQL, `read_only_allows`, parameters | `crates/connector-core/src/sql/` |
| Whether a transaction is open (`Session::transaction_state`: open, none, or unknown, which counts as open) | each connector; `crates/connector-core/src/conn_state.rs` follows the statements for most |
| The rows of a result, views, paging | `crates/result-store` |
| INSERT / MERGE / CREATE TABLE text, file writers | `crates/export` |
| Saved connections, settings, history, the explorer cache | `crates/workspace` |
| AI policy, table rules, PII masking, approval | `crates/ai` |
| Tauri: the engine reports through `EventSink` and has no Tauri dependency | `crates/app` |

## `QueryEngine` and its shared state

One `Arc<QueryEngine>` per process (`QueryEngine::new` in `lib.rs`). Every map is behind its own `parking_lot::Mutex`; none is held across an `.await`.

| Field | Key → value | Entries leave when |
|---|---|---|
| `sessions` | `(connection_id, tab)` → `Live { session, _tunnel, sandboxed, last_used }` | idle close, `disconnect`, `reconnect`, `close_tab`, `release_sessions`, `drop_session` |
| `connecting` | same key → a `tokio::sync::Mutex` (`ConnectGate`): one connection attempt per key | the last waiter drops its gate |
| `jobs` | job id → `JobHandle { connection_id, tab_id, session_key, cancel, tab_closed }` | `run_job` ends (`JobGuard`, also after a panic); a `Claim` drops |
| `creds` | connection id → `CredentialSource` (token caches survive reconnects) | `forget_credentials`, `set_interaction` |
| `tests`, `exports` | id → `CancellationToken` | the test or export ends |
| `exported` | export id → file written | the oldest past the last 100 |
| `manual_commit` | set of session keys | `set_manual_commit(key, false)` (the app calls it on tab close) |
| `outputs` | `Arc<OutputRegistry>` (own lock, see below) | |

`jobs` is also the "busy" list. Every entry point starts with `guarded(connection, hold, intent)` (`guard.rs`): it reads the connection, applies the read-only and production rules for the `Intent` (`Run`, `Load`, `Edit`, `Inspect`, `EndTransaction`), and only then takes a `Claim` (`sessions.rs` `claim` / `claim_as`): the check and insert under one lock, removed when the claim drops (a run keeps it: its job ends it), so nothing else starts on the session meanwhile. A refused or unconfirmed start claims nothing. The cost preview only looks (it runs while you type, and must not make Run find the tab busy): it uses `Meta` (`__meta__`) when the tab is held.

## Sessions

A session is one database connection, found by `(connection_id, tab)`. `session_for` (`sessions.rs`) returns the live one or connects: `Connector::prepare`, `preflight` (`probe.rs`), then tunnel + stored secret + handshake inside the connect timeout (`connect_timeout_for`; not applied to browser sign-in or local files). A refused sign-in refreshes the credential once and tries again.

Keys are built and read as a `SessionRole` (`databrain_workspace::SessionRole`: `parse(key)` / `key()`); what happens to a session is decided by its role: `catalog_only` (Meta, Index, Scan: closed by Refresh and the DuckDB sandbox switch at any time), `one_off` (Load, Export, DryRun: closed by their owner, or at the next idle sweep when left over, even with idle disconnect off), `is_ai`.

| Role (key) | Used by | Closed by |
|---|---|---|
| `Tab` (the editor tab id) | runs of the tab, its plans, grid edits, Commit / Rollback | `close_tab`, idle close |
| `Notebook` (`nb:{notebook}`, cells `nb:{notebook}:{cell}`) | every cell of a notebook shares `nb:{notebook}` (`RunRequest::session_key`); each cell keeps its own `tab_id` for results | `close_tab` from `api/library.rs` |
| `Meta` (`__meta__`) | explorer, completion, `check_sql`, `describe`, test data's reads, cost preview while the tab is busy | `reconnect`, idle close |
| `Scan` (`__scan__`) | the explorer's background catalog work (`Lane::Background`): the fingerprint check after connecting or DDL (`explorer_fingerprints`, the listed schemas only), the refreshes it starts, listings ahead of time and of chosen schemas, re-checks of schemas shown from the cache, the object versions read after a listing. What someone waits for (Show DDL, Columns, completion, a click, Refresh) stays on `Meta` (`Lane::User`), so it never queues behind a scan. Local files use `Meta` (`scan_tab`) | `reconnect`, idle close |
| `Index` (`__index__`) | `bulk_metadata`: reading columns for the AI, schema compare, related rows. Local files use `Meta` (`index_tab`) | `end_index_session`, `reconnect` |
| `Ai { chat, part }` (`ai:`, `ai-outputs:`, `ai-sample:` + chat) | AI and MCP tools (`crates/ai/src/tools/query.rs`) | idle close; `close_tab` of each part when the chat is deleted |
| `JobStep` (`job:{job}:{node}`), `Load`/`Export` of a step, `DryRun` (`dryrun:…`) | job steps (`crates/app/src/jobs.rs`) | `release_sessions`, `close_tab` |
| `Load` (`__load__:{id}`, `__load__:check:{uuid}`) | "Load into…" and its dry run (`api/results.rs`) | `close_tab` right after |
| `Export` (`__export__:{id}`) | a full export on its own session | `drop_session` when it ends |
| `TestData` (`__testdata__:…`) | owns generated test data's output; no session | — |

Rules:

- **Sandbox.** SQL from `Origin::Ai` or `Origin::Mcp` on DuckDB runs in a session opened with `SANDBOX_OPTION` unless the connection's AI policy allows external access (`sandboxed`). A session opened without the sandbox is never handed to such a run: it is replaced. A DuckDB file has one database instance, so opening one kind closes idle sessions of the other kind.
- **In use.** A session is busy when a job names its key, when someone else holds its `Arc` (`Arc::strong_count > 1`: a catalog call, an export, a load) or when `in_transaction()` is true. `close_idle_with` and `reconnect` keep busy sessions; `disconnect`, `close_tab` and `release_sessions` drop the map entry regardless (a statement still running keeps its handle until it ends). `disconnect` and `close_tab` also cancel the jobs on it, so a script's next statement doesn't reconnect outside its transaction. Sessions are taken out of the map under the lock and dropped after it (`drop_sessions`); `with_tab`'s retry drops only the session that failed (`drop_session_if`).
- **Idle close.** The app calls `close_idle_with(idle_disconnect())` every minute (`crates/app/src/lib.rs`). Limit: the connection's `idle_disconnect_minutes` option, else the setting (default 60, `0` = never).
- **Reconnect.** `with_meta` / `with_tab` retry once on a connection error with a new session. Runs do not: a connection error fails the statement, `run_job` drops the session and the next run connects again. `reconnect(connection)` is the explorer's Refresh: closes `__meta__` and every session that is not busy.
- **Concurrency.** One run per tab and per session key (`busy` error otherwise). Catalog calls share `__meta__` and may overlap; the connector serializes them.

## Life of a run

```
RunRequest ──► start_run (run.rs, synchronous)
   1. plan: split_statements + Checked::new (classify)   (connector-core)
   2. bind_parameters (:name): Checked::bind, classify again
   3. output name: validate_name, check_owner (job steps own their names)
   4. guarded(Intent::Run): read-only connection → every statement must pass
      read_only_allows, else "invalid"; not confirmed and safety_reasons
      non-empty → RunResponse::NeedsConfirmation; then claim_as (jobs lock:
      tab or session key already there → "busy"; else insert JobHandle)
   5. outputs.begin_run(tab): the tab's previous outputs become evictable, except kept ones
   6. tokio::spawn(run_job)                       → RunResponse::Started { job_id, statements }

run_job, per statement, stops at the first error or cancel
   StatementStarted
   begin_if_manual: manual commit + DML/DDL + no transaction → BEGIN
   run_statement: session_for (cancellable) → Session::execute(batch 2000, max_rows = limit + 1)
   collect_stream: Schema → ResultStore::create("{job_id}:{index}")
                   Batch  → push; Progress at most every 150 ms; past the limit → cut, cancel, drain ≤ 15 s
                   Downloading / Notice
                   Done   → finish; any other way out removes the stored result (Unfinished guard)
   outputs.add → handle rN     history row (workspace.add_history)
   StatementFinished | StatementFailed (connection error: the session is dropped)
after the loop
   set_name on the last output, remove the JobHandle (free outputs if the tab closed meanwhile)
   OutputsChanged, then JobFinished { status, in_transaction }
```

- Events go to the `EventSink` given to `QueryEngine::new`. The app passes an `EventHub`, which forwards to the UI (`job-event`) and to a broadcast channel of 1,024 events.
- `run_and_wait` (AI, MCP, job steps, compare) passes a `Waiter`: an unbounded channel that gets only `StatementFinished`, `StatementFailed` and `JobFinished`, so a lagging broadcast subscriber can't lose the end of a run. `NeedsConfirmation` becomes an error there; these callers set `confirmed: true` after their own checks.
- `row_limit` `None` or `0` keeps every row. Rows stay in memory (`ResultStore`); there is no limit in bytes.

## Cancellation

| What | How |
|---|---|
| A run | `cancel(job_id)` cancels the job's token. Each statement runs with a child token passed to the connector in `ExecOptions::cancel`; the connector stops the server side and the stream ends with a `cancelled` error. The loop checks the token before each statement. Status `Cancelled`. |
| Row limit reached | `collect_stream` cancels only that statement's child token, then reads the stream to its end (15 s at most) so the cancel can't hit the next statement. When the rows kept reach half their share of the outputs budget (a tab's: three quarters of it; a job step's: a quarter, less what the other steps hold; counted with `memory_size`, each buffer once), or the computer's free memory drops below the floor (`low_memory`: the app's probe, read at most every 200 ms; a tenth of the memory, at least 500 MB), the result **moves to disk** (`ResultSet::spill_to`: Parquet files of 32,768 rows in this process's locked folder under `<app data>/results_spill`) and keeps loading; nothing is cut. It stops only when the disk's free space drops below its floor (`low_disk`: 5% of the disk, 1–4 GB) or a file can't be written, keeping its rows so far with a notice. Without a spill folder (or when the rows can't be written as Parquet) the old cut applies: the batch is cut to what fits (at least one row) and copied. A job export or load step refuses a capped output, its own or one it reads. |
| Closing a tab | `close_tab` cancels its jobs, drops its sessions, frees its unnamed, unpinned outputs. |
| `run_and_wait` | forwards the caller's token to `cancel` once. |
| At a time limit (`run_and_wait_within`: the assistant's and MCP clients' queries, Settings → Queries) | `cancel_with(job_id, limit.reason)` once the run has lasted `limit.after`, counted from its start for the whole run (a combined query's parts with it); the wait returns once the run has ended, so its tab and session are free. |
| For a reason (History's Stop, the assistant's `stop_query`, a stop asked through the workspace by another process) | `cancel_with(job_id, reason)` keeps the reason in the run's `RunInfo`: the statement fails with code `stopped` and the reason as its message (history keeps it as the error), `JobFinished.stop_reason` carries it, and `run_and_watch` gives it to the statements that didn't run (a plain `cancel` leaves them empty, as before). |
| Export, connection test | `cancel_export`, `cancel_test`: own token maps. |
| Load | the caller's token, checked before each statement and passed to it (`exec` in `load.rs`). |
| Indexing | `end_index_session` drops `__index__`; closing the connection stops the statement. |

`apply_edits`, `explain`, `end_transaction` and dry runs have no cancel; `begin_if_manual` watches the run's token while it connects. `disconnect` cancels the connection's runs (it is called when a connection's settings or secrets change, on sign-in and on delete, not for a new name or color); load steps aren't in `jobs`, so it doesn't stop them.

## Transactions

- **Auto-commit** is the default: the engine sends statements as written.
- **Manual commit** (`set_manual_commit`, per session key; the UI offers it for Postgres, MySQL, SQL Server, SQLite, DuckDB and Snowflake, `TX_KINDS` in `EditorPane.tsx`): before DML (and DDL, except on MySQL) `begin_if_manual` sends the engine's BEGIN (`edit::apply_style`) unless one is open (`needs_begin`: not for `Open`, nor for `Unknown` on SQL Server and Snowflake, where it means implicit transactions: the write opens one, and a BEGIN would nest).
- **Implicit transactions** (SQL Server `IMPLICIT_TRANSACTIONS ON`, also through `ANSI_DEFAULTS ON`; `AUTOCOMMIT = FALSE`, quoted or not) are followed from the statements (`ConnState`): the session reports `Unknown` (kept, as if open) until a write, then `Open` (Commit/Rollback show, closing the tab warns) until COMMIT or ROLLBACK. On SQL Server the session asks the server (`@@TRANCOUNT`, `exec::sync_depth`) after a batch that names transaction control, runs with implicit transactions, or failed inside a transaction, before the batch's end is reported: a one-batch `begin tran … commit`, a guarded `IF @@TRANCOUNT > 0 COMMIT` and an `XACT_ABORT` rollback come out right. Postgres `COMMIT PREPARED` / `ROLLBACK PREPARED` leave the session's transaction as it is; `PREPARE TRANSACTION` hands it over.
- **State** is `Session::transaction_state()`: the badge (`QueryEngine::in_transaction`, `JobFinished.in_transaction`) and Commit/Rollback use only a known open one; idle close and Refresh keep a session whose state is unknown.
- **Commit / Rollback**: `end_transaction` refuses while a job uses the session, then sends `COMMIT` (repeated while a transaction is still open, for SQL Server's nesting; 32 at most) or `ROLLBACK`.
- A session with an open transaction is never closed for being idle and survives `reconnect`. `disconnect` and `close_tab` drop it, which rolls back on the server.
- Loads and grid edits open their own transaction (below). Three places name the statements: `edit::apply_style` (manual commit, edits), `traits().load.transactions` (loads), and `COMMIT` / `ROLLBACK` in `end_transaction`.

## Safety checks: who checks what

| Check | Where | Applies to |
|---|---|---|
| Classification (`Read`, `Dml`, `Ddl`, `Session`, `Transaction`, `Other`, `Unknown`) | `connector-core/src/sql/classify.rs` | everything below |
| Read-only connection: only reads and harmless `USE` / `SET` | `check_intent` (`guard.rs`) for every entry point: `Run` (`read_only_allows`), `Load`, `Edit` (opening the editor and saving). Postgres also sets the transaction read-only in its connector | runs, loads, grid edits |
| UPDATE / DELETE without WHERE asks | `safety_reasons` | runs with `confirmed: false` |
| Production connection: all but reads, transaction control and harmless `USE` / `SET` ask | `prod_needs_confirmation`, `safety_reasons` | runs with `confirmed: false` |
| One run per tab / session | `guarded` → `claim` / `claim_as` (`jobs`) | runs, plans, grid edits, Commit/Rollback, exports and loads' source queries on a tab's session |
| Full export runs one read statement | `export_query` | export |
| Plans: one statement; `EXPLAIN ANALYZE` only for reads | `explain` | plans |
| Production connection: a load asks (`needs_confirmation`); job load steps count as confirmed | `check_intent` `Intent::Load` (`LoadSpec::confirmed`) | loads, not dry runs |
| A result keeps at most half its share of the outputs budget in memory (tabs: 3/4, job steps: 1/4) | `collect_stream` | runs |
| Cost preview: one statement, read or DML | `cost_statement` | cost preview |
| DuckDB sandbox for AI and MCP SQL | `sandboxed`, `session_for`; enforced in the DuckDB connector | runs and loads with `origin` Ai / Mcp |
| Output columns the AI must not see | `RunRequest::output_masks` → `ExecOptions` | AI runs on DuckDB |
| AI policy, table rules, approval, row cap, PII | `crates/ai/src/policy.rs`, `access.rs`, `pii.rs`, before `run_and_wait` | AI and MCP |

Grid edits (`apply_edits`) don't go through `safety_reasons`: they are refused on a read-only connection and asked on a production one (`Intent::Edit`, code `needs_confirmation` until the user confirmed). `end_transaction` checks read-only only. `rerun_output` runs one output's statement again as that result (saved edits shown again): the tab's other outputs stay active. A load asks on a production connection (above); its before / after SQL may not control the transaction (`check_user_sql`). Grid edits show their statements in the UI first; the app builds them again on the server (`api/results.rs` `apply_edits`), so the UI can't send SQL of its own.

## Outputs

Every result set of a run becomes an output (`OutputRegistry::add`): handle `rN` (counter saved in the `outputs_seq` setting), optional name, SQL, connection, limit, `truncated`. The rows are in the `ResultStore` under `result_id`; the registry holds metadata and decides when rows are freed.

| State | Meaning |
|---|---|
| `active` | From its tab's latest run (`begin_run` clears it), or kept. Never evicted. |
| kept | The user's "Keep" on a result (`set_kept`): `begin_run` leaves it active, so it stays in its tab's results (and is saved with them on quit) until let go or the tab closes. Letting go of one carried from an earlier run makes it recent at once. |
| on disk | A `Live` result whose rows are in its spill folder (`ResultInfo.on_disk`): pages read the file holding them (a few kept decoded); a sort or filter applies to the first rows only (`ViewSpec.first_rows`: the rows the grid has loaded, at most `WINDOW_BYTES`), read into memory once (a window: an in-memory `ResultSet`) and sorted and filtered there, with `Page.window_rows` saying how many; find in the plain result runs file by file with the in-memory code; `results.<name>` is a `read_parquet` view (streamed in, masked, for sandboxed or masked sessions); export and loads stream it. Long reads (reading the window, find, export, loads, `results.<name>` streaming) take a snapshot of the files (`spill::Files`, which keeps them until it's dropped) and run without the result's lock (`databrain_result_store::{prepare_view, for_each_batch, find, column_stats}`); one window read at a time per result. Files are at most 32,768 rows and about 64 MB; rows Parquet can't hold (intervals, unions) keep the result in memory (`spill::can_write`). The files are plain Parquet under `<app data>/results_spill/<process>/` with every column as it came from the database, sensitive ones included (masking applies only on the way to the AI: `results.<name>` for masked or sandboxed sessions streams masked rows, never the files); they're as readable as the user's other files, like pinned outputs' snapshots. Its folder is deleted with the result, and at start for folders no process holds (untouched for a minute: what a crash left). Charts and column statistics use the window too, never the files (`with_window`, `ChartData.window_rows`; a note in the chart and the column menu); pinning refuses it as too large (`OutputInfo.spilled`, `too_large_to_pin`), and the AI's local aggregate and statistics refuse it as a long read from disk, pointing to `query_outputs`. |
| recent | `Live`, not active, not pinned. Freed least recently used first above the budget (`enforce_budget`, counted from the size at registration). The app sets the budget at start (`apply_results_memory`): a quarter of the computer's memory between 512 MB and 16 GB (`auto_budget`; 1 GB when unknown), or the `results_memory_mb` setting. |
| pinned | Never evicted; `set_pinned` writes a Parquet snapshot under `<app data>/outputs/` and an `outputs` row. Loaded on first use after a restart (`OnDisk` → `ensure_loaded`). |
| `Evicted` | Rows gone, metadata kept; at most `MAX_ENTRIES` (400) entries in all, oldest evicted ones dropped first (`trim_entries`). |

- **Names.** `set_name` moves a name to the newest output; older ones become `name__1` … (`KEEP_VERSIONS` = 5). A job step's name belongs to it (`check_owner`).
- **Freed by:** `close_tab` (the tab's unnamed, unpinned outputs; an AI chat's tabs close when the chat is deleted; closing a chat in the panel, which keeps it in history, only makes its outputs evictable: `leave_tab`), `enforce_budget`, `remove` / `remove_unpinned`, `release_result` (the AI's sample rows, the UI's release: the output goes with its rows), a version past the fifth, an unfinished statement (`Unfinished` in `run.rs`). A pin whose snapshot can't be written is undone.
- **On quit** `persist_active` saves each tab's latest outputs (64 MB each, 512 MB in all; a result on disk isn't saved, so its tab is empty after a restart) and drops saved ones that are no longer current; `set_snapshot_dir` restores them for tabs that still exist.
- **SQL over outputs.** `OutputTables` implements `ExternalTables`: DuckDB sessions read `results.<handle or name>` through `ensure_loaded` and `sql_ready_all` (decimal text becomes `DECIMAL`).
- **Combined queries** (`combined.rs`; docs/design/cross-connection-queries.md). A statement whose `WITH` list has parts (`@connection`, `parse_combined`) is checked in `start` (`mark_combined`, `plan_combined`: each part a `Read` on its connection with `check_intent`, the outer query a `Read` in DuckDB, parameters bound in each dialect, no part on a connection where the run's session (the tab's, or a notebook's shared `nb:{id}`) has a transaction open) and becomes a `Checked::combined` read for the tab's own checks (none of its text runs there). `run_job` hands it to `run_combined`: first (pushdown, `push_down`, unless `combined_pushdown` or the run's `pushdown` is off, and only when `pushdown::may_push` finds something to push) each part's column types come from `pushdown::describe_sql` (no row; the parts asked at once) and `pushdown::plan` works out what each part is asked (used columns, filters, a limit, wrapped as written; checked again as a read on its connection, else the part runs as written: `PartPlan::sent`, `pushed`); then parts run four at a time (`run_part`, `SessionRole::Part`, results `{job}/{part}:0`, the row cap `combined_part_rows` as the statement's limit; a truncated part fails), each an output of the tab announced by `JobEvent::PartFinished` and a history entry on its connection; then the outer query, each part's body replaced by `(SELECT * FROM results.<handle>)` (`Combined::outer_sql`), runs on the Results connection with the tab's row limit, and is the statement's result. Part sessions close with their tab (`SessionRole::belongs_to`); a notebook cell's are keyed on its run key `nb:{id}:{cell}` (`part_session`), not the shared session, so they close with the cell and two cells' parts of one name don't share one. Dashboards (`dash:`) are refused. A MongoDB part (`parse_combined` reads its end with `mongo_text::matching_from`, the connector's own scanner) is refused in `plan_combined` when it holds a `:name` (`mongo_text::colon_parameter`) or isn't a find, aggregate, countDocuments or distinct read (`language::mongo_part_refusal`, through the connector's analyzer); `push_down` and `claim_part` skip it, and `read_whole` fails a part whose rows left fields out (`documents::left_fields_out`). A job step (`Origin::Job`) runs one like a tab (`plan_from` reads the parts in their dialects; `QueryEngine::plan`, the assistant's, reads them in the tab's); its parameters come typed (`ParamValue::typed`, rendered per dialect by `render_param`), and its parts share one reservation of the job budget (`PartRun::job_share`, reserved in `run_parts`).
- **Run this part, Run the join only** (`run_one_part`, `RunRequest::only_part`; `claim_part`, `RunRequest::reuse_parts`). A part run alone runs as bound on its part session, as the tab's result (`OutputInfo::part_of`), after the whole statement is checked. The join only reuses the tab's earlier output of a part (`OutputRegistry::claim_part_output`) when it was read with the same SQL, whole, and at the connection's current **write count**: `conn_writes` in the workspace (shared with the jobs runner) moves on with every write DataBrain runs on that server (`may_have_written`, `same_server`: from a run's first statement that may write, `may_write`: not a read nor a session setting, or a read calling a user function on PostgreSQL, MySQL or Oracle, `read_may_write`; loads, a load's dry run, grid edits, EXPLAIN ANALYZE and full exports of such reads through `write_mark`; Commit, DDL through `tables_may_have_changed`; saving new connection settings); a write going on (`conn_writes_open`, until the run, load or save ends; a run renews it every 30 minutes, rows older than 6 hours are a stopped process's) leaves the parts read meanwhile without a count (`write_seq`), so they're never reused. DuckDB parts and parts calling `now()`, `random()` and the like are never reused; a mark that couldn't be saved stops reuse on its connections (`unmarked`).
- **Compare.** `diff_sql_opts`, `compare_summary_sql`, `key_candidates`, `unique_check_sql` build DuckDB SQL over two outputs; the app runs it on the "Results (DuckDB)" connection (`results_connection`).

Code that removes rows from the `ResultStore` directly (`api::release_result`, the AI's `get_sample_rows`) leaves the output entry as it is.

## Load

`load_rows` / `write_output` (`load.rs`) write rows into a table on the session `tab` (its own: `__load__:…` or `job:…:load`).

1. `prepare_load`: read-only check, probe the table (`SELECT … WHERE 1 = 0`), match columns by name, `check_load_target` when it is missing, build the plan (`Act`): before SQL, create / drop / delete, INSERTs (or staging table, the check that no two staged rows share a key (`Act::DuplicateKeys`; the error names the values for a grid load, a job's run log lists them in an info line, which the assistant doesn't read), `MERGE` / `UPDATE` + `INSERT`), Sync's delete, after SQL. A new table's columns come from `sqlgen::create_schema` (exact decimals sized for the rows at hand) and `column_type`; past a dialect's limits the digits before the point are kept and decimal places dropped, and `sqlgen::rounded_decimals` turns each column that rounds into a load warning. On MySQL, with a zoned timestamp among the rows, the rows go in with the session's `time_zone` at `+00:00` (`utc_session`: set after the before SQL, put back before the after SQL), so an existing `TIMESTAMP` column gets the same instant.
2. `transaction(dialect, plan)`: one transaction when `traits().load.transactions` has one and, on MySQL, nothing in the plan is DDL. Else statements commit one by one and the report says so.
3. `run_plan` sends the statements; INSERT text is built batch by batch (`sqlgen::InsertSql`). Progress goes to a `LoadObserver`.
4. On failure `abandon` rolls back, drops a real staging table and drops the session.

Modes (`LoadMode`): Append, Truncate (delete rows, insert), Replace (drop, create, insert), Update, Merge, Sync (merge, then delete rows whose key is not among the rows). With no rows, Sync, Truncate and Replace into an existing table are refused (they would empty it) unless the load has "No rows empties the table" (`LoadSpec::empty_clears`, a job step's `load_empty_clears`).

`dry_run_load`: with a transaction the plan really runs on the sample rows and is rolled back; without one each read or DML statement is checked with `Session::check_sql` and the rest is listed as unchecked. The session is dropped afterwards.

## Grid edits, plans, export, and the rest

- **Grid edits** (`edit.rs`). `source_table` parses the result's SQL: one table, no join, grouping, DISTINCT or CTE. `resolve_source` describes it (explorer cache first when opening, live when saving) and `map_columns` says which result column shows which table column. `edit_target` needs a primary key in the result. `edit_statements` builds one UPDATE / INSERT / DELETE per change with `edit_literal`; `apply_edits` runs them on the result's session: in a transaction of its own, in one PL/SQL block on Oracle, inside the user's open transaction when there is one (behind a savepoint where the database has one, released when the apply succeeds, so a conflict undoes only this apply), else one by one. A statement that touches a number of rows other than 1 fails the apply (`conflict`).
- **Plans** (`plan.rs`). `explain` runs the engine's EXPLAIN on the tab's session (so temp tables and the open transaction are seen) and parses it into `PlanNode`s (`postgres_plan`, `arrow_tree`, `duckdb_plan`, `mssql_rows`, `oracle_rows`, `snowflake_plan`). `plan_support` says who can plan and analyze. `estimate_cost` asks `Session::estimate_cost`, 60 s at most.
- **Full export** (`export.rs`). `export_query` runs the output's SQL again without a limit and streams batches to a `FileWriter` (temp file, renamed at the end). Own session, except when the original session has an open transaction: then that one, and the tab is busy meanwhile.
- **Schema compare** (`schema_diff.rs`). `schema_diff` reads both sides with `bulk_metadata`, `diff_metadata` compares, `migration_script` writes a script for the target. Nothing runs; DROPs are comments.
- **Related rows** (`related.rs`). `result_links` lists foreign keys from the table (describe) and to it (knowledge index, else `bulk_metadata` of its schema); `related_rows_sql` builds the SELECT, which the UI runs like any query.
- **Test data** (`testdata.rs`, `testdata_pattern.rs`). `test_data_plan` describes the table, `generate_test_data` / `generate_test_data_with` make rows (keys from `MAX`, parent keys read on `__meta__`, patterns, optional AI values). It writes nothing: the app stores the rows as an output and the load path loads them. See ARCHITECTURE.md section 9.

## Errors

`EngineError { kind, message, code, position }` (`error.rs`) goes to the UI as is. `kind` is a string: `auth`, `connection`, `query`, `cancelled`, `unsupported`, `config`, `internal`, `not_found`, `invalid`, `busy`, plus `timeout`, `conflict`, `reauth_required`, `metadata`. `From` impls map `ConnectorError` (its `ErrorKind` name), workspace, result-store and auth errors. `code` carries cases the UI acts on (`missing_parameters`, `ssh_host_key_unknown`); `position` underlines the error in the editor together with `StatementFailed.statement_start`.

Refusals (read-only, busy, nothing to run) are returned by `start_run`. Statement errors arrive as `StatementFailed`; the script stops there.

## Tests

| Where | Covers |
|---|---|
| `crates/query-engine/src/tests.rs` (SQLite file, `CollectingSink`) | parameters, notebook sessions, history, row limit, manual commit, idle close, error offsets, cancel, one run per tab, confirmation, read-only, `reconnect`, credential-store timeout, unfinished results, outputs of a closed tab |
| Unit tests in `outputs/`, `compare.rs`, `load.rs`, `edit.rs`, `plan.rs`, `schema_diff.rs`, `related.rs`, `probe.rs`, `sessions.rs`, `testdata*.rs` | registry lifecycle and compare SQL, plan parsing, column mapping, script text, gates |
| `crates/app/tests/` (`load_result.rs`, `edit_result.rs`, `export_full.rs`, `plan.rs`, `jobs.rs`, `example_data.rs`) | the same paths through the app's API |
| `crates/ai/tests/agent_e2e.rs` | AI and MCP runs through `run_and_wait`, the sandbox |
| Connector live tests (`#[ignore]`, `DATABRAIN_*`) | real servers |

A change to a safety check needs a test for the allowed and the refused case (AGENTS.md).
