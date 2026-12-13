# Design: combined queries, phase 3 — writing them comfortably

Status: approved (2026-11-27): revision 2 after a review and a debate, with
the final review's points folded in; revision 3 (2026-11-29): corrections
from a review against the code (§0's other senders and clipped windows,
completion that connects, the job share, typed parameters, the last-write
mark, MongoDB's scanner and dropped fields). Parent: [cross-connection-queries.md](cross-connection-queries.md)
§5, §8, §9, §11. Phases 1 and 2 are built, with their leftovers (errors in
place, pushdown that asks less, the per-tab Pushdown box, the cost preview
per part); what stays open is in docs/TODO.md.

Phase 3 makes a combined query pleasant to write and usable where SQL is
written elsewhere. Nothing here widens what a run may do: every part is one
read on its connection, the outer query a read in DuckDB (parent §6).

## 0. First: what the assistant sees of a combined statement (a leak today)

Ghost text sends the text around the cursor (4,000 characters before it,
1,500 after: `ghostText.ts`) to the AI after checking only the tab's
connection (UI `ghostExt.ts:121`: AI enabled; backend `ai/src/ghost.rs:90-106`:
AI enabled, provider allowed, not Kiro). In a combined statement that text
carries parts on connections where the AI is off (their SQL and connection
names).

- Every feature that sends editor text to the AI. In the UI, all but ghost
  text go through `aiStore.send`, whose context is the whole editor and the
  selection (`editorBridge.snapshot`) unless the caller overrides them:
  ghost text; inline AI edit (`InlineAi.tsx`); Ask AI and the chat panel;
  Explain (`EditorPane.tsx`); Fix error (`RunStatus.tsx`: the failed
  statement and the whole script); Optimize (`TipsBar.tsx`: the statement);
  Analyze result (`ResultToolbar.tsx`: the whole editor too, as its context
  doesn't override it); notebook cell AI (`CellAi.tsx`). In the backend, the
  `get_editor` tool (`ai/src/tools/mod.rs:163`) lets the model read the
  editor itself. There is no AI feature for plans.
- Ghost text inside a combined statement: the window is clipped to the part
  body the cursor is in and checked against that part's connection (AI
  enabled, provider allowed); in the outer query, the statement's parts must
  all be on such connections, else nothing is sent ("ghost text is off here:
  a part's connection doesn't allow the AI").
- Every combined statement the text sent overlaps must pass, not only the
  one at the cursor (ghost text's window, Ask AI's context may hold several).
  For the chat and the other `send` callers, editor text holding a statement
  that doesn't pass is left out of the context (the turn runs without it and
  says why, to the user and the model); `get_editor` refuses with the same
  reason.
- The backend checks it too: `ai/src/ghost.rs`, `agent.rs`'s context
  (`user_turn`) and `get_editor` resolve the parts in the text they receive
  (`parse_combined` with `find_connection`: both reachable from `crates/ai`)
  and refuse when any named connection doesn't allow the AI or the provider;
  the UI's clipping is not the only gate. It fails closed: a parse error (an
  unknown connection, a MongoDB part before §8) refuses rather than reading
  as "not combined". A ghost window need not start at a statement's `WITH`
  (`looks_combined` would then say no), so the backend refuses any window
  holding `AS (` followed by `@` (a part's reference, after comments) that
  doesn't read as a combined statement whose parts all pass. A window that
  starts inside a part's body, after its `@ref`, can't be told by the backend:
  there the UI's clipping is the gate (said in CHANGE_IMPACT).
- Tests both ways (AGENTS.md): allowed (all parts AI-enabled), refused (one
  part's connection off; one with another provider; a second combined
  statement in the window; a window that starts after the `WITH`; an unknown
  connection), in the UI and in the backend, for ghost text, `send`'s context
  and `get_editor`.

## 1. The parts, from the backend

The UI doesn't parse parts itself (a second reader would drift from
`parse_combined`, and Format and Run this part act on the spans):

- `combined_parts(text, kind)` → per combined statement its span and parts
  `{ name, body, sql, connection: { id, name, kind, env, read_only, color }
  | unknown(ref) }` (UTF-16: `parse_combined`'s spans are bytes, converted
  with `byte_to_utf16` as `statement_spans` does), from `parse_combined` with
  the workspace resolver (`find_connection` exactly). Called debounced (200 ms) only when
  the text has `WITH` and `@`, like `sql_parameters`; between answers the
  spans move with the edits (`ChangeSet.mapPos`). Actions that act on spans
  (Format, Run this part) ask once more at the moment they run.
- The editor's statement at the cursor already reads parts in their dialects
  (`split_for_editor`).

## 2. What the editor shows

- **Parts marked:** each part body gets a faint tint and a gutter mark in its
  connection's colour; after `@name` an inline badge with the environment
  (and read-only). An unknown connection is a red diagnostic on `@crm`
  ("no connection named crm; did you mean …", the run's message). The UI
  has no `@codemirror/lint`: the marks and the diagnostic are a state field
  of decorations (as `queryHintsExt.ts`, its positions moved with
  `mapPos`) and a `gutter()` of `@codemirror/view`, so no new dependency.
- **A summary row** under the toolbar for a combined statement at the cursor:
  one compact chip per connection (production in danger colours, read-only
  marked); clicking one selects that part.
- **Per-dialect highlighting** (CodeMirror `parseMixed`): deferred. The outer
  lexer decides where a `Parens` ends, so a part with `'it\'s)'` or `$$)$$`
  would be mounted wrongly, and the gain over the tint is small. In TODO.md.
- **After a run**, the part tab says what was read: "read 2.3 M rows, nothing
  pushed" (instead of a hint while typing, which couldn't know what
  pushdown will push).
- **Lineage tab:** a combined statement says why it isn't traced as a whole
  yet, and offers each part's lineage on its connection (today's analysis).
  Today `api/lineage.rs` analyses the whole text in the tab's dialect, so it
  draws `@"Sales PG"` and the parts as if they ran on the tab: a fix, in PR 1.

## 3. Format

A combined statement is formatted part by part, from `combined_parts`: each
body with its connection's formatter language, the outer query as DuckDB with
each body replaced by a unique placeholder (as `protectParams` tags
parameters: a tag that can't occur in the text), parameters protected per
part, then the bodies put back indented under their CTE. A part whose
formatting fails is left as written; MongoDB bodies are left as written.
Today Format runs the tab's dialect over `@"Sales PG"` and may mangle it:
this comes early.

As built: in the UI (`formatSql.ts`: `formatRange`, `formatScript`,
`formatCombined`), with `combined_parts` asked when Format runs. Each body
becomes `(SELECT <tag>i<tag>)` in the outer query, found again in the
formatted text, and replaced by `@connection` and the part's SQL on lines of
their own one indent deeper than the CTE. What is left as written (a part
that doesn't format, an unknown connection, quoted text across lines, which
indenting would change, a loose statement, one that doesn't parse) is named
in a note after formatting; a part is left exactly as written, parentheses
and all. A statement with a MongoDB part doesn't parse yet (§8), so all of it
is left as written. When `combined_parts` can't be asked, a text holding
`AS (@` outside strings and comments is refused, not formatted in the tab's
dialect. A selection inside a
part's SQL is formatted in that part's dialect; one cutting a combined
statement otherwise is refused. The whitespace between statements stays as
written (sql-formatter's blank line between statements isn't added there).

## 4. Completion (never connects)

- After `@` at the start of a CTE body: the connection names (quoted when
  needed), with kind and environment.
- Inside a part body: the part's connection's tables and columns, from what
  is known without asking its server: the explorer's cache, the local index
  (`completeTablesLocal`, `completeColumnsLocal`, `cachedIndex`). Today's
  `storeProvider` asks the server too whenever `canFetchMetadata` allows it
  (connected, or a sign-in that needs no browser: `completeTables`,
  `loadColumns`, `loadSchemas`), which on a part would wake its warehouse
  while typing in another connection's tab; it gets a cache-only mode
  (`storeProvider(partConnId, { live: false })`) for parts. The window is
  the body; ghost text as §0.
- In the outer query, a part's columns from, in order: the part's last
  output in this tab; the kept part types (pushdown's cache, in the backend
  only: keyed by connection and the part's bound SQL, holding type classes;
  a new command `kept_part_columns(connection, sql)` returns their names);
  the part's own select list (`SELECT id, total …`) or, for `SELECT * FROM t`,
  the explorer cache's columns of `t`. Nothing is asked of a server while
  typing (a describe would wake a warehouse or bill a query). An explicit
  "Describe parts" action (context menu) runs the parts' type queries on
  sessions of their own and keeps them.
- As built: in `sqlAssist.ts`'s `completionSource`, from `combinedField`'s
  parts (`partAt`). In the query around the parts the provider is the
  Results connection's (DuckDB; its outputs), with the part bodies blanked
  so their tables aren't this query's, and `MetaProvider.cteColumns` gives
  a part's columns (`partColumns`); the CTE's own column list comes first.
  `kept_part_columns(connection, sql)` is asked with the part's SQL as
  written, so a part with parameters isn't found there (its select list is
  read instead). "Describe parts" isn't built (TODO.md).

## 5. Run this part, Run the join only

- **Run this part** (context menu; ⌥⌘↵ inside a part): the part's SQL alone
  on its connection, on the part's own session (auto-commit, as parts run,
  never the tab's session), read whole up to the part cap (failing past it,
  as a part does; not the tab's row limit, so it can be reused), errors marked
  in place (`base_offset`). Its output is the tab's result (shown as any
  run's) and carries `part_of: Some(name)`, a new field apart from `part`
  (which marks a combined statement's own parts, shown under its join);
  `claim_part_output` takes either.
- **Run the join only** (Run's menu): `RunRequest.reuse_parts`. For each part
  the engine claims, atomically under the registry's lock
  (`claim_part_output(tab, name, connection, sql)`), an output of this tab
  for that part that is: on the same connection; read as **bound** (the
  part's SQL with its parameters, no pushdown: its rows are a superset, and
  the outer query applies every term again) or with exactly this run's sent
  SQL; not truncated; without a checked limit; not evicted; and not older
  than the last statement that may have written on that connection's
  database (DML, DDL or anything not a read, from any tab). That mark is new:
  today's `tables_may_have_changed` (`describe_cache.rs:138`, over
  `same_database`'s connections) fires only for DDL, Other, Unknown and
  Transaction statements (`run.rs` `changes_tables`), not DML. Like v27's
  `meta_tables_changed` it is kept in the workspace database, so writes the
  background jobs runner (a process of its own, the same engine code) makes
  count too. As built (after review): the mark is a **count** per connection
  (`conn_writes.seq`, not a time, so a clock set back can't hide a write),
  kept with each part's output when it is read (`OutputInfo.write_seq`, never
  saved, so an output restored after a restart isn't reused), and compared
  when it would be reused. A run that may write (anything not a read nor a
  session setting, or a read calling a user function on PostgreSQL, MySQL or
  Oracle) holds a write open from its first such statement to its end (`conn_writes_open`, also loads and grid
  edits); a part read while one is open on its server isn't reused, as a
  load committing batch by batch may be half done. A write marks every
  connection to the same server (file, host, every BigQuery connection,
  Snowflake account), saving a connection's new settings marks it, and DuckDB parts
  and parts calling `now()`, `random()` and the like are never reused.
  Claimed outputs are active again, never dropped by a retried
  attempt (`drop_attempt` leaves them; one a later attempt didn't claim
  again is let go), and write no history row. Parts not
  claimed run. The notice and the part tabs say which parts are reused and
  how old they are (changes made outside DataBrain can't be told: the age is
  the warning; both in the notice and TODO.md).

## 6. Jobs

Moved up: "schedulable" is why combined queries exist.

- A query step may be a combined query (any step connection; the join on
  Results). `plan_combined` accepts `Origin::Job`; the splitter reads parts in
  their dialects for Job runs (a job's user owns its connections).
- **What the assistant may see of a job** (a leak once steps have parts):
  `visible()`, `sources_of()`, `copy_confirms()` and `step_writes()`
  (ai/jobs.rs:1005-1149) resolve a combined step's parts: a job is hidden
  from the assistant and MCP when any part's connection is, and copying a
  combined step's rows asks as for a masked or non-sharing connection. Tests
  both ways.
- **Runs the assistant started:** every step of such a run is `Origin::Ai`
  (jobs.rs:540-543, 1759); a user's combined step then fails as "not from
  the assistant yet" until phase 4. The run's review and `follower_problems`
  say so before it runs.
- A combined step counts as reading outputs (`on_results`): its outer query
  runs on DuckDB and may read `results.*` (the AI-rows and truncated-input
  checks apply).
- **Parameters:** the watermark and run-moment values are passed as typed
  values (not raw literals in the step's dialect), so each part renders them
  in its own dialect. Today `Tracer::params_for(kind)` and `type_run_moment`
  render them once, for the step's connection kind, as raw literals
  (`MarkType::literal`, `ParamValue { raw: true }`). `ParamValue` gains an
  optional `typed: Option<MarkType>` (serde default; `ParamValue.ts`
  regenerated), the job passes the value with its type, and `bind` renders
  the literal for the kind it binds in, so `plan_combined`'s per-part `bind`
  gets each part's own literal.
- `retry_refused`'s read check uses `Checked::combined` and each part's
  `unknown_functions` in its dialect.
- Usage: the table Usage tab (`table_usage`, `api/jobs.rs`) finds a job step
  that reads a table in its parts on their own connections; the browser
  sign-in warning (UI `browserSignInConnections`, backend `sign_in_warning`)
  covers every part's connection.
- **Names that change:** a step's parts are resolved when the job is saved
  (unknown: refused with the run's message); renaming a connection offers to
  update the `@name` references of the job steps that use it; deleting one
  lists those steps; export keeps the references as written.
- Part results count against the job budget as one statement: the
  combined statement reserves one job share (`reserve_job_share`) that its
  parts share through the statement's memory counter (`PartRun.bytes`, from
  PR #181). Without that, `run_part` keeps the job's tab id, so each part
  would reserve a share of its own (a quarter of the job budget each, four
  at once) while the counter compares all of them against one share.
- The step panel shows the parts' chips (§2).
- As built: the save-time check was left out. The job tab saves as you
  type, so refusing a save while `@name` is half typed would lose the edit
  when the tab closes; the step editor underlines an unknown connection and
  the run refuses it (TODO.md). `QueryEngine::plan` (the assistant's)
  moved from `Origin::Job` to `Origin::Ai` so it keeps the tab's dialect.
  One reader of a step's parts, `databrain_workspace::sql_pieces`, serves
  every check above; `rename_part_refs` rewrites the references.

## 7. Notebooks

- A notebook SQL cell may be a combined query: `plan_combined` no longer
  refuses notebook sessions. The cell's connection picker shows "combined
  (Results + n parts)" for it.
- Part sessions are keyed on the cell's run key (`Part { tab: "nb:{id}:{cell}" }`),
  so two cells with a part named `orders` don't share one: `run_part` uses
  the run's tab id for notebooks, not `req.session_key()` (`nb:{id}`). Closing
  the cell (`closeTab(cellKey)`) releases them through `belongs_to` (test).
- The open-transaction rule checks every part's connection against the
  shared notebook session (`in_transaction(part.connection_id, session_key)`),
  not only the tab's connection; query tabs get the same check.
- `runCell` sends a combined cell as is (no redirect to Results for its
  `results.` references: the engine decides).
- Dashboards stay refused (a chart pin holds one connection).
- As built: one helper, `part_session`, keys a part's session for the
  join's parts, Run this part and the types query. The transaction check
  drops `plan_combined`'s `tab_connection` (every part's connection is
  checked against the run's session). The cell's editor marks the parts
  (`CellEditor` `parts`), and its label comes from the same `combined_parts`
  answer (`onParts`). `runCell` still moves a cell to Results when a plain
  statement beside the combined one reads `results.`
  (`readsOutputsOutsideParts`). Run this part and Run the join only aren't
  offered in cells yet (TODO.md).

## 8. MongoDB parts

- **Body's end:** the mongosh reading of `shell.rs::matching` (json5
  arguments: `'…'`, `"…"`, `` `…` `` with backslash escapes), plus `//` and
  `/* */` comments; no regex literals (mongosh's parser takes none).
  `shell.rs` is in `crates/connectors/mongodb`, which `connector-core`'s
  parser can't call, and a second scanner would drift from it (§1's reason
  against a second reader): `matching` moves to `connector-core` (with the
  comments) and `shell.rs` uses it from there.
- **Safety:** classified with `language::classify`, then an allow-list of
  its own: a part is `find`, `aggregate` without `$out`/`$merge`,
  `countDocuments` or `distinct`, nothing else. `classify` calls more reads
  (`count`, `listCollections`, `listIndexes`, `explain`, an inline
  `mapReduce`), and some of those give no rows to join. Tests both ways,
  including `runCommand` and the JSON form of `aggregate` with
  `$out`/`$merge`, `mapReduce`, `explain`, and a pipeline that only reads.
- **Parameters:** `:name` in a MongoDB part is refused ("parameters aren't
  bound in MongoDB parts yet").
- **Rows:** as `RowBatcher` gives them; nested values as JSON text, read in
  the outer query with DuckDB's JSON functions (the bundled DuckDB has the
  extension; the no-DuckDB build needs a library with it: said in the docs).
  The part cap's truncation is detected as for SQL parts (test). `RowBatcher`
  infers columns from the first 1,000 documents and drops a field that only
  appears later, with a notice (`documents.rs`): a part with dropped fields
  fails ("it couldn't be read whole"), as one cut for memory does (test).
- **Pushdown:** skipped for non-SQL parts explicitly ("asked as written").
- As built: `connector-core/src/mongo_text.rs` holds the scanner (with
  comments) and `colon_parameter`; `MongoInfo` gained the command it runs,
  and `language::mongo_part_refusal` checks the allow-list against the shell
  method and the command it runs, both from the connector's parser (so
  `find().count()` and `runCommand({find})` are refused); the JSON forms of
  find and aggregate are allowed (JSON `distinct` gives one row holding the
  values), and an `explain` option, a change stream or a tailable cursor
  are refused.
  Without the connector's analyzer in the process, MongoDB parts are
  refused. "Run the join only" never reuses a MongoDB part. Format leaves
  it as written with a note, completion offers nothing inside it, and the
  Lineage tab shows it as not traced.
- **Neo4j parts:** deferred to TODO.md (no live fixture; few users join
  Cypher with SQL). When built: read access mode sessions, `--` as a
  relationship, `$p` parameters.

## 9. What changes where

| Area | Change |
|---|---|
| `ai` ghost text and editor context | clip to the part, check its connection; `send`'s context and `get_editor` checked too; the backend's fail-closed window check (§0) |
| `app` | `combined_parts`; `kept_part_columns`; lineage per part; jobs: visibility, copy checks, table usage, sign-in, save/rename checks, typed parameters, retry check |
| `connector-core` | `matching` moved from `shell.rs` (with comments); MongoDB parts and their allow-list; `ParamValue.typed` |
| `connectors/mongodb` | `shell.rs` uses the moved `matching`; a part fails on dropped fields |
| `query-engine` | notebooks and jobs allowed; per-part transaction check; one job share per combined statement; reuse (`reuse_parts`, `claim_part_output`, a last-write mark per database kept in the workspace) |
| `ui` | part marks, badges, diagnostic, summary row; Format per part; completion per part (cache-only `storeProvider`); Run this part; Run the join only; notebook cells; job step chips; Lineage tab notice |
| Docs | FEATURES, QUERY_ENGINE, CHANGE_IMPACT (ghost text and editor text sent to the AI, and what only the UI's clipping guards; job visibility; the outputs registry's claim), TODO |

No new dependency. App size: code only.

## 10. PRs, in order

0. Ghost text, `send`'s context and `get_editor` per part (§0): a fix of
   today's leak.
1. `combined_parts`; part marks, badges, the unknown-connection diagnostic, the
   summary row; Run this part; the Lineage tab notice (a fix of today's
   tab-dialect analysis).
2. Run the join only (reuse).
3. Jobs (§6).
4. Notebooks (§7).
5. Format per part (§3).
6. Completion per part (§4).
7. MongoDB parts (§8).

Each PR: tests (both ways where a safety check changes), the checks of
AGENTS.md, a code review and a debate of the change, then merge.

## 11. Not in phase 3

Per-dialect highlighting; Neo4j parts; dashboards with combined charts; the
assistant and MCP running combined queries, history grouping (phase 4);
lineage across parts (deferred, see phase 4); a whole-table shorthand.
