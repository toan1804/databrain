//! The assistant's combined query (docs/design/combined-phase4.md §2, and
//! over MCP §3): `run_query` with one statement whose parts run on other
//! connections (`@connection`), each part under its own connection's AI
//! rules, asked once, read whole up to the assistant's cap, its rows masked
//! as its connection says before the outer query reads them.

use std::sync::Arc;

use databrain_connector_core::ConnectorKind;
use databrain_connector_core::sql::{ConnectionRef, looks_combined, parse_combined, split_statements_with_parts};
use databrain_query_engine::{AiParts, PART_TOO_LARGE, RunRequest};
use databrain_workspace::{AiPolicy, ConnectionProfile, EnvTag, Origin, find_connection};
use serde_json::{Value, json};

use super::gate::McpApprovers;
use super::{Caller, ToolContext, ToolOutput, out};
use crate::policy::{self, CombinedWhy, Decision, Rule};
use crate::types::{AiError, Result};

/// Setting: the rows a part of the assistant's combined query may have
/// (0: no limit).
pub const AI_PART_ROWS_SETTING: &str = "ai_combined_part_rows";
/// Default for [`AI_PART_ROWS_SETTING`]: smaller than a tab's, as the
/// assistant asks without seeing the size of what it reads.
pub const AI_PART_ROWS_DEFAULT: usize = 100_000;

/// Rows of the join the assistant gets back, at most (as `run_query`).
const JOIN_ROWS: usize = 1000;

/// What to do instead when the assistant may not run a part.
const IN_A_TAB: &str = "run it from a tab instead (Run in tab under the SQL)";
/// [`IN_A_TAB`] for an MCP client, which has no Run in tab.
const IN_DATABRAIN: &str = "the user can run it from a query tab in DataBrain instead";

/// A part, resolved.
struct Part {
    name: String,
    profile: ConnectionProfile,
    sql: String,
}

/// A combined statement the assistant may run, as it will run.
struct Prepared {
    /// The statement, each part naming its connection by id (`@id:…`).
    sql: String,
    parts: Vec<Part>,
    /// The query around the parts, each part's body `(SELECT NULL)`.
    outer: String,
    results: ConnectionProfile,
}

impl ToolContext {
    /// What to do instead when the caller may not run a part.
    fn instead(&self) -> &'static str {
        if self.caller == Caller::Mcp { IN_DATABRAIN } else { IN_A_TAB }
    }

    /// Whether the assistant may name `c` in a part: its connections for
    /// this caller (as `list_connections` shows them), not Results.
    fn part_connection(&self, c: &ConnectionProfile, results: &str) -> bool {
        c.id != results && c.ai_policy.ai_enabled && (self.caller != Caller::Mcp || c.ai_policy.mcp_enabled)
    }

    /// `sql` as the assistant's combined statement: one statement, each
    /// part on a connection it may use (named or by id, looked up among
    /// those only, so no message names another), each part a read its
    /// connection's rules allow without the user's own confirmation, the
    /// outer query a read in DuckDB over outputs it may read. `None` when
    /// it isn't a combined query at all.
    async fn prepare_combined(&self, sql: &str) -> Result<Option<Prepared>> {
        let results = self.engine.results_connection().map_err(|e| AiError::Internal(e.message))?;
        let scoped: Vec<ConnectionProfile> = self.engine.workspace().list_connections()?.into_iter().filter(|c| self.part_connection(c, &results.id)).collect();
        let lookup = |r: &ConnectionRef| -> std::result::Result<ConnectionProfile, String> {
            match r {
                ConnectionRef::Id(id) => {
                    scoped.iter().find(|c| c.id == *id).cloned().ok_or_else(|| format!("no connection the assistant may use has the id {id:?}"))
                }
                ConnectionRef::Name(n) => {
                    find_connection(&scoped, n, "").cloned().map_err(|e| e.replacen("no connection named", "no connection the assistant may use is named", 1))
                }
            }
        };
        let stmts: Vec<_> = split_statements_with_parts(sql, ConnectorKind::Duckdb, &mut |r| lookup(r).ok().map(|c| c.config.kind))
            .into_iter()
            .filter(|s| !s.sql.trim().is_empty())
            .collect();
        let [stmt] = stmts.as_slice() else {
            if stmts.iter().any(|s| looks_combined(&s.sql)) {
                return Err(AiError::Policy(format!("run a query over several connections on its own: one statement (this SQL has {})", stmts.len())));
            }
            return Ok(None);
        };
        let text = stmt.sql.as_str();
        let mut found: Vec<ConnectionProfile> = Vec::new();
        let parsed = parse_combined(text, &mut |r| {
            let c = lookup(r)?;
            let kind = c.config.kind;
            found.push(c);
            Ok(kind)
        })
        .map_err(|e| AiError::Policy(e.message))?;
        let Some(parsed) = parsed else { return Ok(None) };
        // Each part names its connection by id: what runs is what was checked.
        let mut rewritten = text.to_string();
        for (p, c) in parsed.parts.iter().zip(&found).rev() {
            rewritten.replace_range(p.ref_span.clone(), &format!("@id:{}", c.id));
        }
        let mut parts = Vec::new();
        for (p, c) in parsed.parts.iter().zip(found) {
            let on = format!("part `{}` (on \"{}\")", p.name, c.name);
            let refuse = |why| super::note_rule(Rule::CombinedRefused { part: Some(p.name.clone()), why });
            if c.config.kind == ConnectorKind::Duckdb {
                refuse(CombinedWhy::DuckdbPart);
                return Err(AiError::Policy(format!(
                    "{on}: a DuckDB part could read results.<name> without their masks, so the assistant doesn't run it; {}",
                    self.instead()
                )));
            }
            super::unrecorded(|| self.provider_allowed(&c)).map_err(|e| {
                super::note_rule(Rule::Part {
                    name: p.name.clone(),
                    connection_id: c.id.clone(),
                    rule: Box::new(Rule::ProviderNotAllowed { connection_id: c.id.clone() }),
                });
                AiError::Policy(format!("{on}: {e}"))
            })?;
            crate::access::learn_defaults(&self.engine, &c).await;
            let review = policy::review_sql(&c, &p.sql);
            super::note_rule(Rule::Part { name: p.name.clone(), connection_id: c.id.clone(), rule: Box::new(review.rule.clone()) });
            match &review.decision {
                Decision::Deny(r) => return Err(AiError::Policy(format!("{on}: {r}"))),
                // Only the user may approve it (it may write through a function): never in one card with others.
                Decision::Confirm(r) => {
                    refuse(CombinedWhy::NeedsUser);
                    return Err(AiError::Policy(format!("{on}: {r}; {}", self.instead())));
                }
                Decision::Ask(r) if review.could_write || !review.kind.is_read() => {
                    refuse(CombinedWhy::MustRead);
                    return Err(AiError::Policy(format!("{on}: {r}, and a part must only read; {}", self.instead())));
                }
                _ => {}
            }
            parts.push(Part { name: p.name.clone(), profile: c, sql: p.sql.clone() });
        }
        let outer = parsed.outer_sql(text, |_| "(SELECT NULL)".into());
        let review = policy::review_sql(&results, &outer);
        super::note_rule(Rule::Outer { rule: Box::new(review.rule.clone()) });
        // It doesn't parse (so it would be refused as unknown): its syntax
        // error, for the model to fix.
        if !review.kind.is_read()
            && let Some((why, _)) = databrain_connector_core::sql::syntax_error(&outer, ConnectorKind::Duckdb)
        {
            super::note_rule(Rule::CombinedRefused { part: None, why: CombinedWhy::MustRead });
            return Err(AiError::Policy(format!(
                "syntax error in the query around the parts (DuckDB SQL): {why}. DataBrain reads it before it runs and refuses what it can't read: write it in plain SQL"
            )));
        }
        if let Decision::Deny(r) = &review.decision {
            return Err(AiError::Policy(format!("the query around the parts (DuckDB, on \"{}\"): {r}", results.name)));
        }
        if !review.kind.is_read() {
            super::note_rule(Rule::CombinedRefused { part: None, why: CombinedWhy::MustRead });
            return Err(AiError::Policy("the query that reads the parts must only read (it runs in DuckDB)".into()));
        }
        // Outputs it reads besides its parts: as query_outputs reads them.
        self.check_output_sources(&outer)?;
        Ok(Some(Prepared { sql: rewritten, parts, outer, results }))
    }

    /// `run_query` with a combined statement: `None` when `sql` isn't one
    /// (any statement of it may be: `looks_combined` reads a statement, not
    /// a script).
    pub(super) async fn run_combined_query(&self, args: &Value, sql: &str) -> Result<Option<ToolOutput>> {
        if !sql.contains('@') {
            return Ok(None);
        }
        let Some(prep) = self.prepare_combined(sql).await? else { return Ok(None) };
        let purpose = args.get("purpose").and_then(|p| p.as_str()).unwrap_or("");
        // One approval, always (an MCP client's too): an assistant allowed
        // to read alone could never read several connections' worth at
        // once before (a part is read whole, a plain read is capped).
        let detail = |p: &Prepared| {
            json!({
                "sql": p.sql,
                "purpose": purpose,
                "kind": "read",
                "combined": true,
                "connection": p.results.name,
                "connection_id": p.results.id,
                "parts": p.parts.iter().map(|x| json!({"name": x.name, "connection": x.profile.name, "connection_id": x.profile.id, "env": x.profile.env, "sql": x.sql})).collect::<Vec<_>>(),
                "outer": p.outer,
            })
        };
        let names: Vec<String> = prep.parts.iter().map(|p| format!("\"{}\"", p.profile.name)).collect();
        let summary = format!("{purpose} (parts on {})", names.join(", "));
        super::note_rule(Rule::CombinedOneApproval);
        let approved = if self.caller == Caller::Mcp {
            self.gate_parts_over_mcp(&prep, purpose, &detail(&prep)).await?
        } else {
            self.gate("run_query", &prep.results.id, Decision::Ask("Run a query over several connections".into()), &summary, &detail(&prep)).await?
        };
        // Edited in the card: read, resolved and checked again, whole.
        let edited = approved.get("sql").and_then(|s| s.as_str()).unwrap_or(&prep.sql);
        let prep = if edited == prep.sql {
            prep
        } else {
            self.prepare_combined(edited)
                .await?
                .ok_or_else(|| AiError::Policy("the edited SQL isn't a query over several connections any more: ask for it again".into()))?
        };
        // Views the parts read: their definitions, so masking traces them
        // (the masks are asked for as each part's rows arrive).
        for p in &prep.parts {
            self.read_view_definitions_of(&p.profile, &p.sql).await;
        }
        let (engine, chat) = (self.engine.clone(), self.profile.clone());
        let masks = move |o: &databrain_query_engine::OutputInfo| -> std::result::Result<Vec<String>, String> {
            let names: Vec<String> = o.columns.iter().map(|c| c.name.clone()).collect();
            let masked = super::query::pii_mask(&engine, &chat, &o.result_id, &names, 0);
            Ok(names.into_iter().zip(masked).filter(|(_, m)| *m).map(|(n, _)| n).collect())
        };
        let mut scope: Vec<String> = prep.parts.iter().map(|p| p.profile.id.clone()).collect();
        scope.dedup();
        let part_rows =
            self.engine.workspace().get_setting(AI_PART_ROWS_SETTING).ok().flatten().and_then(|v| v.as_u64()).map_or(AI_PART_ROWS_DEFAULT, |v| v as usize);
        let tab =
            databrain_workspace::SessionRole::Ai { chat: self.session_id.clone().unwrap_or_else(|| "mcp".into()), part: databrain_workspace::AiPart::Query }
                .key();
        // The whole statement, its parts and the query around them, within one limit.
        let limit = self.time_limit();
        let outcomes = self
            .engine
            .run_and_wait_within(
                &self.hub,
                RunRequest {
                    // None of its text runs on the chat's connection: the outer query is DuckDB's.
                    connection_id: prep.results.id.clone(),
                    tab_id: tab,
                    sql: policy::cap_rows(ConnectorKind::Duckdb, &prep.sql, JOIN_ROWS),
                    base_offset: 0,
                    row_limit: Some(JOIN_ROWS),
                    confirmed: true,
                    origin: if self.caller == Caller::Mcp { Origin::Mcp } else { Origin::Ai },
                    session_key: None,
                    output_name: None,
                    params: Default::default(),
                    output_masks: Some(self.output_masks(&prep.outer)),
                    part_rows: Some(part_rows),
                    // What was checked is what runs (pushdown rewrites parts later).
                    pushdown: Some(false),
                    only_part: None,
                    reuse_parts: false,
                    ai_parts: Some(Arc::new(AiParts { scope, masks: Box::new(masks) })),
                    ai_step: super::current_step(),
                },
                Some(self.cancel.clone()),
                limit.as_ref(),
            )
            .await
            .map_err(|e| self.run_error(e, databrain_workspace::AiPart::Query))?;
        if let Some(l) = super::running::over_limit(limit.as_ref(), &outcomes) {
            return Err(super::running::limit_error(l, ""));
        }
        let mut text = String::new();
        let mut display = Vec::new();
        // A part whose rows aren't shared: the outer query's failure isn't
        // either (DuckDB's message may quote the values it failed on).
        let closed: Vec<String> =
            prep.parts.iter().filter(|p| !p.profile.ai_policy.share_result_rows).map(|p| format!("part `{}` (\"{}\")", p.name, p.profile.name)).collect();
        for o in &outcomes {
            if let Some(e) = &o.error {
                // The query around the parts failed in DuckDB (marked so by the
                // engine): its message may quote a part's rows. DataBrain's own
                // refusal quotes none. A part's own failure is its connection's,
                // as when run there.
                let outer = e.code.as_deref() == Some(databrain_query_engine::OUTER_FAILED);
                let message = if !closed.is_empty() && outer {
                    format!(
                        "the query around the parts failed in DuckDB; its message isn't shared, as {} doesn't share result rows with the assistant: check the query (column names, types)",
                        closed.join(", ")
                    )
                } else if e.code.as_deref() == Some(PART_TOO_LARGE) {
                    let part = e.message.split_once("): ").map_or(e.message.as_str(), |(p, _)| p);
                    format!(
                        "{part}): a part is read whole, up to {} rows for the assistant: filter it in the part, or {}",
                        group_digits(part_rows),
                        self.instead()
                    )
                } else {
                    format!("{}{}", e.message, super::running::stopped_note(e))
                };
                text.push_str(&format!("The query failed: {message}\n"));
                display.push(json!({"index": o.index, "error": message}));
                continue;
            }
            let Some(r) = &o.result else { continue };
            self.results.lock().push(r.id.clone());
            let handle = self.engine.outputs().by_result(&r.id).map(|o| format!(" Output {} (query it as {}).", o.handle, o.reference())).unwrap_or_default();
            text.push_str(&format!(
                "The query over {} returned {} rows{} in {} ms. result_id={}{handle}\n",
                names.join(", "),
                r.total_rows,
                if r.truncated { " (capped)" } else { "" },
                o.duration_ms,
                r.id
            ));
            text.push_str(&self.join_summary(&r.id, &prep)?);
            display.push(json!({"index": o.index, "result": r, "duration_ms": o.duration_ms}));
        }
        self.audit_on(
            &prep.results.id,
            "run_query",
            &json!({"sql": prep.sql, "parts": prep.parts.iter().map(|p| json!({"name": p.name, "connection": p.profile.name, "connection_id": p.profile.id})).collect::<Vec<_>>()}),
            "executed",
            Some(text.lines().next().unwrap_or("")),
        );
        Ok(Some(out(text, json!({"sql": prep.sql, "statements": display, "connection_id": prep.results.id, "combined": true}))))
    }

    /// Over MCP (§3), the one approval of §2: the client's own tool approval
    /// stands in only where every part's connection accepts it
    /// (`mcp_client_approves`; the call's own connection counts only as a
    /// part's), else the user through the client (elicitation), else it is
    /// refused, naming the connections that would have to accept it. The
    /// question lists each part's connection (with its id where another
    /// connection has its name) and environment, the SQL naming them by id,
    /// then the purpose the model wrote, on one line; part names and the
    /// purpose lose what could forge another line or list (newlines, quotes,
    /// backticks). A part only the user may approve was refused already.
    async fn gate_parts_over_mcp(&self, prep: &Prepared, purpose: &str, detail: &Value) -> Result<Value> {
        let all = self.engine.workspace().list_connections()?;
        let mut refusing: Vec<&ConnectionProfile> = Vec::new();
        for p in prep.parts.iter().filter(|p| !p.profile.ai_policy.mcp_client_approves) {
            if !refusing.iter().any(|c| c.id == p.profile.id) {
                refusing.push(&p.profile);
            }
        }
        let help_for: Vec<String> = refusing.iter().map(|c| super::connection_label(c, &all)).collect();
        let parts: Vec<String> = prep
            .parts
            .iter()
            .map(|p| {
                let on = super::connection_label(&p.profile, &all);
                match env_word(p.profile.env) {
                    Some(env) => format!("part {} on {on} ({env})", name_word(&p.name)),
                    None => format!("part {} on {on}", name_word(&p.name)),
                }
            })
            .collect();
        let mut summary = format!("Parts: {}; each read whole.", parts.join(", "));
        if !purpose.trim().is_empty() {
            summary.push_str(&format!(" Purpose (from the agent): {}", plain(purpose)));
        }
        // No part (the parser never gives one): nobody stands in.
        let client_approves = !prep.parts.is_empty() && help_for.is_empty();
        let guide = move || help_for.clone();
        let approvers = McpApprovers { client_approves, help_for: &guide };
        self.gate_as("run_query", &prep.results.id, Decision::Ask("Run a query over several connections".into()), &summary, detail, &approvers).await
    }

    /// What the assistant is told of the join `result_id`: its rows only when
    /// every part's connection shares result rows (or the user mentioned
    /// that part's output), under the strictest part's policy; otherwise its
    /// columns and row count.
    fn join_summary(&self, result_id: &str, prep: &Prepared) -> Result<String> {
        let parts: Vec<databrain_query_engine::OutputInfo> =
            self.engine.outputs().by_result(result_id).map(|j| self.engine.outputs().referenced(&j.sql)).unwrap_or_default();
        let policy_of = |o: &databrain_query_engine::OutputInfo| prep.parts.iter().find(|p| p.profile.id == o.connection_id).map(|p| &p.profile);
        // Every part of the join must be found among the checked ones.
        if parts.len() != prep.parts.len() || parts.iter().any(|o| policy_of(o).is_none()) {
            return Ok("(Rows aren't shared: the parts of this result couldn't be matched to their connections.)\n".into());
        }
        let closed: Vec<String> = parts
            .iter()
            .filter(|o| !policy_of(o).is_some_and(|p| p.ai_policy.share_result_rows) && !self.allowed_result(&o.result_id))
            .map(|o| format!("part `{}` (\"{}\")", o.part.clone().unwrap_or_default(), o.connection_name))
            .collect();
        if !closed.is_empty() {
            // Not even its columns' names: a query can name columns after
            // the values it read (PIVOT … ON name).
            let rs = self.engine.results().get(result_id).map_err(|e| AiError::Internal(e.to_string()))?;
            let n = rs.lock().info().columns.len();
            return Ok(format!(
                "{n} column{}. (Rows and column names aren't shared: {} doesn't share result rows with the assistant.)\n",
                if n == 1 { "" } else { "s" },
                closed.join(", ")
            ));
        }
        let strictest = AiPolicy {
            share_result_rows: true,
            share_sample_values: prep.parts.iter().all(|p| p.profile.ai_policy.share_sample_values),
            max_rows_to_model: prep.parts.iter().map(|p| p.profile.ai_policy.max_rows_to_model).min().unwrap_or(0),
            ..prep.results.ai_policy.clone()
        };
        // Its parts' sensitive columns arrived as `***` (each part's masks,
        // and the other outputs' it reads, given to DuckDB, which refuses an
        // input it has none for): not traced through the join again.
        self.summarize_as(result_id, &strictest, true)
    }
}

/// Text the model wrote, for DataBrain's question, on one line: letters and
/// digits of any script (with their combining marks, after NFC: see
/// [`clean`]), spaces and ASCII punctuation other than
/// double quotes and backticks (DataBrain's list uses them); anything else
/// (quotes of every kind, invisible characters, ones that turn the text
/// around) is a space. At most 200 characters (`…` where it was cut).
fn plain(text: &str) -> String {
    let t = clean(text, |c| c.is_ascii_punctuation() && !matches!(c, '"' | '`'), ' ');
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() > 200 { format!("{}…", t.chars().take(200).collect::<String>()) } else { t }
}

/// A part's name in DataBrain's question: one word of letters (with their
/// marks), digits, `_` and `$` (anything else is `_`), at most 64
/// characters, so a quoted CTE name can't read as more of the list.
fn name_word(name: &str) -> String {
    let w: String = clean(name, |c| matches!(c, '_' | '$'), '_').chars().take(64).collect();
    if w.is_empty() { "_".into() } else { w }
}

/// `text` in NFC with what [`plain`] and [`name_word`] keep: letters and
/// digits (not [`look_alike`]), the combining marks after one, and what
/// `also` allows; anything else is `other`. A letter keeps at most 3 marks
/// that stack (a nonzero combining class: accents) and 8 in all (Burmese
/// puts 4 of class 0 on one consonant); a mark past that, or after
/// anything else, is dropped.
fn clean(text: &str, also: impl Fn(char) -> bool, other: char) -> String {
    use unicode_normalization::UnicodeNormalization;
    use unicode_normalization::char::{canonical_combining_class, is_combining_mark};
    let mut out = String::new();
    let (mut letter, mut stacked, mut marks) = (false, 0, 0);
    for c in text.nfc() {
        if is_combining_mark(c) && !look_alike(c) {
            let stacks = canonical_combining_class(c) != 0;
            if letter && marks < 8 && !(stacks && stacked >= 3) {
                out.push(c);
                marks += 1;
                stacked += usize::from(stacks);
            }
            continue;
        }
        letter = c.is_alphanumeric() && !look_alike(c);
        (stacked, marks) = (0, 0);
        out.push(if letter || also(c) { c } else { other });
    }
    out
}

/// Characters `is_alphanumeric` or `is_combining_mark` accept that show
/// nothing (Hangul fillers, variation selectors, Mongolian free variation
/// selectors, the combining grapheme joiner) or read as a quote or a
/// backtick (ʺ ˮ ײ ˋ).
fn look_alike(c: char) -> bool {
    matches!(
        c,
        '\u{02BA}'
            | '\u{02CB}'
            | '\u{02EE}'
            | '\u{05F2}'
            | '\u{034F}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FFA0}'
            | '\u{E0100}'..='\u{E01EF}'
    )
}

/// The environment a question names, none when the connection has none.
fn env_word(env: EnvTag) -> Option<&'static str> {
    match env {
        EnvTag::None => None,
        EnvTag::Dev => Some("dev"),
        EnvTag::Staging => Some("staging"),
        EnvTag::Prod => Some("production"),
    }
}

/// `1234567` as `1,234,567`.
fn group_digits(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}
