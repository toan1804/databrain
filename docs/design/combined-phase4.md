# Design: combined queries, phase 4 — the assistant, MCP, history

Status: approved (2026-11-27): revision 2 after a review (§1 rejected as
first written) and a debate, with their final points folded in; revision 3
(2026-11-29): corrections from a review against the code (§3's "MCP
approval fix" was no bug and is dropped; the run's connection, Auto-approve,
view definitions before the run, masks for every part, the bench group).
As built: PR 0 (2026-12-01): audit entries are recorded on the connection
the code says a call used (`audit_on`), never one read from the call's
arguments. PR 1 (2026-12-01): Run in tab also waits for the user's Run when
the block holds SQL besides the combined query (it would run on the tab's
connection) or a part can't be read; comments around it are fine.
PR 2 (2026-12-01): the scope and the masks are one `RunRequest.ai_parts`
(`AiParts { scope, masks }`), so neither comes without the other; the
statement must be the SQL's only one; the join's values are masked as
DuckDB loads each part, so its summary isn't traced again; MCP keeps the
engine's refusal with a message of its own until PR 3. The assistant's
masked DuckDB sessions refuse SQL built from text (`refuse_built_queries`)
and drop the `results` tables a statement doesn't name (`evict_unnamed`),
except in a file instance the user's tabs share (AI external access on),
where the user's loads are kept (docs/TODO.md).
PR 3 (2026-12-01): over MCP, as in the chat, one approval always (a
part is read whole, a plain read is capped): "its decision is Ask" in §3
is that approval, so every part's connection must accept the client's
approval, else elicitation (its question lists each part's connection and
environment), else refused; the call's own connection counts only as a part's. The
refusal advises DataBrain's query tab (MCP has no Run in tab);
`run_query`'s tool description says how to write one.
PR 4 (2026-12-02): migration v30 (v28 and v29 went to other work);
`run_part` returns its history row, written as the part ends or, for an
attempt that may run again, with its held events once the attempt is
final (`Held`); a part run alone has no group. The join is marked
(`group_join`). History folds a group only when its join is on the page,
fetching its parts (`history_groups`: it can't tell a group is whole);
parts without their join on the page (still running, the join deleted,
filtered out) are listed each on its own. "Run again" opens a tab on the
first part's connection that still exists (any tab runs one); deleting a
join deletes the whole group (`delete_history_group`). Over MCP a combined query is one
running query; its parts run up to four at once, as in a tab (kept on
purpose, 2026-12-02).
Parent: [cross-connection-queries.md](cross-connection-queries.md)
§6, §9, §11. Phase 3: [combined-phase3.md](combined-phase3.md).

Phase 4 lets the assistant run combined queries under every part's
connection's AI rules (MCP after it), and groups a combined run's history.
Lineage across parts is deferred (phase 3 offers each part's lineage).

## 1. Why the assistant should run them

It can already run on other connections and join outputs (`query_outputs`),
but `run_query` caps rows at 1,000: two capped parts joined give a wrong
answer. Only a combined run, with parts read whole, is right. The cheap first
step comes first: a **Run in tab** button on a combined SQL block in the chat
(a user run in a query tab), after which the assistant reads the join's
output with the existing checks. The button opens the SQL in a new tab with
its parts' summary row showing, and runs it at once only when no part is on
a production connection; otherwise the user presses Run. (The assistant's
text can be steered by what it reads; a user run can only read, so the risk
is load and cost, which the summary row and the production rule keep in
view.)

## 2. The assistant's run (`run_query` with a combined statement)

### 2.1 Which connections it may name

- `crates/ai` resolves each part's reference only among the connections this
  caller may use (`ai_enabled`, and for MCP `mcp_enabled`: the set
  `list_connections` shows it), with `find_connection` over that set only, so
  its "did you mean" and "several are named X: give one's id" messages never
  name an out-of-scope connection. Any other reference, existing or not, gets
  the same message: "no connection the assistant may use is named \"crm\"".
- It rewrites each reference it resolved to `@id:<id>` and passes the ids as
  `RunRequest.part_scope` (`#[serde(skip)]`, `#[ts(skip)]`: only in-process
  callers set it, never the UI). For Ai/Mcp origins `plan_combined` accepts
  only `@id:` parts within the scope (else refused as today, before any
  lookup), and the splitter reads only those in their dialects.
- The approval card shows each part's resolved connection and environment.
- The assistant is shown the rewritten text as the SQL that ran (its error
  positions and spans count in it). `plan_from` gets the scope too (not only
  the origin), so the splitter reads only scoped parts in their dialects.
- The run's `RunRequest.connection_id` is the Results connection: none of
  the statement's text runs on the chat's connection (its rules apply only
  to a part on it), and `plan_combined`'s open-transaction check then never
  matches the assistant's own session. Without a `part_scope`, Ai and Mcp
  origins stay refused as today, so a job step run under `Origin::Ai`
  (phase 3 §6) is still refused.

### 2.2 The checks, per part and for the outer query

The combined branch of `run_query` comes before its `results.*` reroute to
`query_outputs` (query.rs:68-72). Per part:

- `learn_defaults` and `provider_allowed` for the part's connection.
- `policy::review_sql(&part_connection, &part_sql)`: AI enabled, its
  `run_query` mode (Never refuses the statement), table rules, unknown
  functions, read-only and production rules. A part whose review would be
  `Confirm`, or an Ask because it could write, is **refused** (a part is a
  read or nothing, parent §6), with why ("part `x` calls `f`, which DataBrain
  can't tell only reads: run it from a tab (Run in tab)"); a plain read on a
  production connection is allowed (tested).
- A part on a DuckDB connection (Results, a DuckDB file, MotherDuck) is
  refused for the assistant: it could read `results.<x>` without masks.
- The outer query: `review_sql` on Results as DuckDB SQL, `check_output_sources`
  (only the parts and outputs the assistant may read), the sandbox.

Then:

- **Always one approval** (v1), whatever each connection's mode: an AutoRead
  assistant never could cause a warehouse-sized read before. One card lists
  each part (name, connection, environment, its SQL) and the outer query.
  The app's Auto-approve must not answer it: `autoApprovable`
  (`aiStore.ts:315`) approves any detail whose `connection_id` is the chat's,
  so the detail carries `combined: true`, which `autoApprovable` refuses (not
  `only_user`: that comes from `Confirm`, which `gate` refuses outright for
  MCP, and §3 lets an MCP client approve).
- **Edited in the card:** the whole statement is parsed, resolved and
  reviewed again (its parts may have changed); any refusal refuses the run
  (today's re-review after an edit refuses only a `Deny`).
- **No pushdown for the assistant** (v1): the reviewed SQL is what runs
  (pushdown builds the sent SQL later, from a describe, and can't push a
  masked column right); `pushdown = Some(false)`.
- **Rows of the join:** capped at 1,000 as today's `run_query` (`row_limit`,
  and `cap_rows`, whose `LIMIT` ends the outer query).
- **A smaller part cap** for the assistant: 100,000 rows per part (setting
  `ai_combined_part_rows`, sent as `RunRequest.part_rows`), past it the part
  fails as for the user, with its own message (today's "run again without
  the limit" is something the assistant can't do: "a part is read whole, up
  to 100,000 rows for the assistant: filter it in the part, or run it from a
  tab").
- **Masks:** `RunRequest.part_masks` (serde skip): a callback the engine calls
  when a part's output exists, returning that output's masked columns
  (`pii_mask` on the part's SQL and connection); the engine merges them with
  the masks of any `results.*` the outer query names before running it.
  Every part's result id is listed, with an empty list when nothing is
  masked: `OutputMasks::apply` refuses an output it isn't given. It
  fails closed: an error, a panic or no answer for a part's output stops the
  statement before the outer query runs (never "no masks"; tested). The view
  definitions `pii_mask` traces are read for each part after the approval
  and before the run, so the callback needs none. Today's
  `read_view_definitions(result_id)` looks up an existing output, which a
  part doesn't have yet: it gets a variant taking the SQL and the connection.
  A view whose definition can't be read masks its part whole.
- **Rows to the model:** the join's rows are shared only when every part's
  connection shares result rows (or the user @-mentioned that part's output:
  `check_output_tables` checks `allowed_result` per part at depth > 0, so
  mentioning the join alone doesn't unlock a non-sharing part; tested);
  otherwise the summary gives the row count and columns
  only (not an error after the run). `max_rows_to_model` and sample values
  follow the strictest part's policy.
- **Audit:** the entry lists every part's connection, and its
  `connection_id` is the connection the query ran on. Today `audit()` records
  `self.profile.id` (the chat's) even when `run_query` ran on another
  `connection`: fixed first, for single-connection runs too (PR 0).

### 2.3 Tests (allowed and refused)

A part on an AI-disabled connection, an existing and a made-up name (same
message, no "did you mean" outside the scope); a part on a DuckDB connection;
a part reading a denied table; a part whose review would confirm; a part
whose provider isn't allowed; an edited statement in the card adding a part;
masked columns `***` in the join; a part with nothing masked next to one
with masks (the join runs); rows not shared when one part doesn't share
(count only); the outer query reading an output the assistant may not read;
Auto-approve on and the card still waiting; `part_scope` not settable from
the UI (deserialized request ignores it).

### 2.4 The prompt

"Run it with run_query: each part is checked against its connection's rules,
you ask the user once, parts are read whole (at most 100,000 rows each)."

## 3. MCP (its own PR, after §2)

The same branch. Approval: the one approval of §2.2 (the combined statement's
Ask) is the client's only when every part's connection allows client
approval (`mcp_client_approves`), else elicitation, else refused; any part
needing the user's own confirmation refuses the call.

`gate()` already reads `mcp_client_approves` from the connection the call
runs on: an MCP call names its connection (`mcp.rs:286-300` builds the
call's context from that argument, and `schema_target` returns the same
connection), so there is no chat connection to confuse it with. §3 only
extends the check to every part.

## 4. History of a combined run

- Migration v28: `query_history.group_id TEXT`, indexed. A combined
  statement's join and its parts are written with `"{job}:{index}"`; parts of
  an attempt that was discarded (a retry) aren't written: a part's history
  row is held with its held `PartFinished` event until the attempt is final
  (today `run_part` writes it as the part finishes); reused parts (phase 3)
  write none.
- `list_history` stays flat (paging and search as today) and returns
  `group_id`; the panel folds entries of one group under the join (parts
  fetched by `group_id IN (…)` when the page has only some), each part with
  its connection and sent SQL. A connection filter keeps a group when any of
  its entries is on that connection; "show AI" applies to the join.
- "Run again" on a group runs the combined statement; a part's "Open in a new
  tab" opens it on its connection.
- The `workspace/` bench group (history add, recent and search) runs
  (AGENTS.md).

## 5. Deferred

- Lineage across parts (the cost: a catalog and checks per connection, which
  may wake warehouses or ask for sign-in; masks already follow the join into
  its parts at run time). Phase 3 offers per-part lineage.
- AI-written combined job steps (unattended, scheduled, several connections:
  the riskiest combination; needs per-part `ai_rules_now` and the masks hook
  in `run_sql`).
- Pushdown and a larger cap for the assistant, once v1 has run.

## 6. What changes where

| Area | Change |
|---|---|
| `crates/ai` | Run in tab button; combined branch of `run_query` (scope, per-part review, approval, masks callback with every part listed, `read_view_definitions` by SQL and connection, rows sharing, the assistant's part-cap message); the audit entry's connection; MCP approval per part; the prompt |
| `query-engine` | `RunRequest.part_scope`, `part_masks` (serde skip); Ai/Mcp origins in `plan_combined` for scoped `@id:` parts; masks merged before the outer query |
| `workspace` | v28 `group_id`; history writes |
| `ui` | Run in tab on chat SQL blocks; approval card with parts; `autoApprovable` refuses a combined run; History panel groups |
| Docs | FEATURES, CHANGE_IMPACT (the AI policy, PII masks, history), TODO |

## 7. PRs

0. The audit entry's connection (§2.2, today's code), with a test.
1. Run in tab (chat SQL blocks).
2. The assistant's combined run (§2), with a security review of the policy
   paths and hooks.
3. MCP (§3).
4. History groups (§4).

Each PR: tests both ways, checks, a code review and a debate, then merge.
