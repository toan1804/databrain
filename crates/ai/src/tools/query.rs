use databrain_connector_core::external::OutputMasks;
use databrain_query_engine::RunRequest;
use databrain_result_store::ViewSpec;
use databrain_workspace::Origin;
use serde_json::{Value, json};

use super::{Caller, ToolContext, ToolOutput, arg, out, trunc};
use crate::policy::{self, Decision, Rule, is_pii};
use crate::resultsql;
use crate::types::{AiError, Result};

/// The connection's views as masking reads them, from the explorer cache: a
/// view with its kept definition; one without is added to `opaque` (lower
/// case `schema.name`), and one whose definition isn't tied to a version
/// to `unversioned` (it may have changed: read again before masking).
/// Tables aren't given (their rules match by name).
fn view_catalog<'a>(
    ws: &'a databrain_workspace::Workspace,
    connection_id: &'a str,
    opaque: &'a std::cell::RefCell<std::collections::HashSet<String>>,
    unversioned: Option<&'a std::cell::RefCell<std::collections::HashSet<String>>>,
) -> impl Fn(&[String]) -> Option<databrain_lineage::CatalogTable> + 'a {
    move |parts: &[String]| {
        let reference = parts.join(".");
        // A view only kept for the AI (the cache lost it) has no kept
        // definition. When the name means it, or may mean it (a bare name
        // that also names a cached table elsewhere), or may mean a cached
        // view as well as something else, which one the server reads isn't
        // known here: opaque, so masking fails closed rather than taking
        // a view for a table and checking its columns by their own names.
        let kept = ws.kept_view(connection_id, &reference).ok().flatten();
        let cached = ws.meta_find_named(connection_id, &reference).unwrap_or_default();
        let cached_view = cached.iter().find(|(s, n)| ws.meta_is_view(connection_id, s, n).unwrap_or(false)).cloned();
        let ambiguous = cached.len() + usize::from(kept.is_some()) > 1 && (kept.is_some() || cached_view.is_some());
        if kept.is_some() || ambiguous {
            let (schema, name, columns) = match (&kept, &cached_view) {
                (Some((s, n, c)), _) => (s.clone(), n.clone(), c.clone()),
                (None, Some((s, n))) => (s.clone(), n.clone(), ws.kn_column_names(connection_id, s, n).ok().flatten().unwrap_or_default()),
                (None, None) => return None,
            };
            let full = format!("{schema}.{name}");
            opaque.borrow_mut().insert(full.to_ascii_lowercase());
            return Some(databrain_lineage::CatalogTable { name: full, columns, view_sql: None });
        }
        let (schema, name) = ws.meta_get(connection_id, &reference).ok().flatten()?;
        if !ws.meta_is_view(connection_id, &schema, &name).unwrap_or(false) {
            return None;
        }
        let full = format!("{schema}.{name}");
        let view_sql = ws.meta_view_sql(connection_id, &schema, &name).ok().flatten();
        if view_sql.is_none() {
            opaque.borrow_mut().insert(full.to_ascii_lowercase());
        } else if let Some(u) = unversioned
            && !ws.meta_view_sql_versioned(connection_id, &schema, &name).unwrap_or(false)
        {
            u.borrow_mut().insert(full.to_ascii_lowercase());
        }
        let columns = ws.kn_column_names(connection_id, &schema, &name).ok().flatten().unwrap_or_default();
        Some(databrain_lineage::CatalogTable { name: full, columns, view_sql })
    }
}

/// How much approval a decision needs: none, the user's or a host's
/// (Auto-approve, an MCP client), the user's own only. A refusal is above all.
fn strictness(d: &Decision) -> u8 {
    match d {
        Decision::Allow => 0,
        Decision::Ask(_) => 1,
        Decision::Confirm(_) => 2,
        Decision::Deny(_) => 3,
    }
}

/// Record the rule that refused an output the call reads.
fn note_output(handle: &str, rule: Rule) {
    super::note_rule(Rule::Output { handle: handle.to_string(), rule: Box::new(rule) });
}

impl ToolContext {
    /// [`ToolContext::provider_allowed`] for an output's source, recorded as the output's.
    fn output_provider_allowed(&self, handle: &str, src: &databrain_workspace::ConnectionProfile) -> Result<()> {
        super::unrecorded(|| self.provider_allowed(src)).inspect_err(|_| note_output(handle, Rule::ProviderNotAllowed { connection_id: src.id.clone() }))
    }

    pub(super) async fn run_query(&self, args: &Value) -> Result<ToolOutput> {
        let sql = arg(args, "sql")?.to_string();
        // A query over several connections: each part under its own connection's rules.
        if let Some(o) = self.run_combined_query(args, &sql).await? {
            return Ok(o);
        }
        // `connection`: another connection (its own policy applies).
        let target = self.schema_target(args)?;
        // results.<output> only exists on the Results (DuckDB) connection:
        // such SQL runs there, never on the current connection.
        let duckdb = target.config.kind == databrain_connector_core::ConnectorKind::Duckdb;
        if !duckdb && !self.engine.outputs().referenced(&sql).is_empty() {
            return self.query_outputs(args).await;
        }
        // Any DuckDB session (the Results connection too) can read outputs
        // as results.<name>: the same checks as query_outputs.
        if duckdb {
            self.check_output_sources(&sql)?;
        }
        let purpose = args.get("purpose").and_then(|p| p.as_str()).unwrap_or("");
        // Table rules complete unqualified names with the server's current schema.
        crate::access::learn_defaults(&self.engine, &target).await;
        let mut review = policy::review_sql(&target, &sql);
        super::note_rule(review.rule.clone());
        let on = if target.id == self.profile.id { String::new() } else { format!(" (on \"{}\")", target.name) };
        let detail = |sql: &str, kind: databrain_connector_core::sql::StatementKind| json!({"sql": sql, "purpose": purpose, "kind": kind, "connection": target.name, "connection_id": target.id});
        let mut approved = self.gate("run_query", &target.id, review.decision.clone(), &format!("{purpose}{on}"), &detail(&sql, review.kind)).await?;
        let mut sql = sql;
        // The answer may carry SQL the user edited in the card: it runs as
        // what it is now. What the policy refuses is refused; what needs a
        // stronger approval than the one given (only the user's own, where
        // the card could be approved by Auto-approve) is asked again, about
        // the edited SQL. The approval was given for the SQL the card
        // showed, which was the edited one, so an edit needing no more than
        // that runs on it.
        while let Some(edited) = approved.get("sql").and_then(|s| s.as_str()).filter(|e| *e != sql).map(str::to_string) {
            // Parts on other connections are checked only as a combined
            // query the assistant proposes, each on its own connection.
            if databrain_connector_core::sql::looks_combined(&edited) {
                super::note_rule(Rule::CombinedRefused { part: None, why: policy::CombinedWhy::EditedParts });
                return Err(AiError::Policy(
                    "the edited SQL reads other connections (@ parts): ask the assistant to run it, so each part's connection is checked".into(),
                ));
            }
            let again = policy::review_sql(&target, &edited);
            super::note_rule(again.rule.clone());
            if let Decision::Deny(r) = &again.decision {
                return Err(AiError::Policy(format!("the edited SQL can't run: {r}")));
            }
            let stronger = strictness(&again.decision) > strictness(&review.decision);
            sql = edited;
            review = again;
            if !stronger {
                break;
            }
            approved = self
                .gate("run_query", &target.id, review.decision.clone(), &format!("The SQL was edited{on}; run it as it is now?"), &detail(&sql, review.kind))
                .await?;
        }
        // The outputs the SQL reads, as it runs.
        if duckdb {
            self.check_output_sources(&sql)?;
        }
        let cap = 1000usize;
        let run_sql = if review.kind.is_read() { policy::cap_rows(target.config.kind, &sql, cap) } else { sql.clone() };
        let tab =
            databrain_workspace::SessionRole::Ai { chat: self.session_id.clone().unwrap_or_else(|| "mcp".into()), part: databrain_workspace::AiPart::Query }
                .key();
        let limit = self.time_limit();
        let outcomes = self
            .engine
            .run_and_wait_within(
                &self.hub,
                RunRequest {
                    connection_id: target.id.clone(),
                    tab_id: tab,
                    // DuckDB loads results.<name> masked; other databases have none.
                    output_masks: duckdb.then(|| self.output_masks(&sql)),
                    sql: run_sql,
                    base_offset: 0,
                    row_limit: Some(cap),
                    confirmed: true,
                    origin: if self.caller == Caller::Mcp { Origin::Mcp } else { Origin::Ai },
                    session_key: None,
                    output_name: None,
                    params: Default::default(),
                    part_rows: None,
                    pushdown: None,
                    only_part: None,
                    reuse_parts: false,
                    ai_parts: None,
                    ai_step: super::current_step(),
                },
                Some(self.cancel.clone()),
                limit.as_ref(),
            )
            .await
            .map_err(|e| self.run_error(e, databrain_workspace::AiPart::Query))?;
        let over = super::running::over_limit(limit.as_ref(), &outcomes);
        let mut text = String::new();
        let mut display = Vec::new();
        for o in &outcomes {
            if let Some(e) = &o.error {
                // Said once, as the tool's error (below).
                if over.is_some_and(|l| super::running::is_limit_stop(e, l)) {
                    continue;
                }
                text.push_str(&format!("Statement {} failed: {}{}\n", o.index + 1, e.message, super::running::stopped_note(e)));
                display.push(json!({"index": o.index, "error": e.message}));
                continue;
            }
            match &o.result {
                Some(r) => {
                    self.results.lock().push(r.id.clone());
                    let handle =
                        self.engine.outputs().by_result(&r.id).map(|o| format!(" Output {} (query it as {}).", o.handle, o.reference())).unwrap_or_default();
                    text.push_str(&format!(
                        "Statement {} returned {} rows{} in {} ms. result_id={}{handle}\n",
                        o.index + 1,
                        r.total_rows,
                        if r.truncated { " (capped)" } else { "" },
                        o.duration_ms,
                        r.id
                    ));
                    // Views it reads: their definitions, so masking traces them.
                    self.read_view_definitions(&r.id).await;
                    text.push_str(&self.summarize(&r.id)?);
                    display.push(json!({"index": o.index, "result": r, "duration_ms": o.duration_ms}));
                }
                None => {
                    text.push_str(&format!("Statement {} OK{}.\n", o.index + 1, o.rows_affected.map(|n| format!(", {n} rows affected")).unwrap_or_default()));
                    display.push(json!({"index": o.index, "rows_affected": o.rows_affected}));
                }
            }
        }
        if let Some(l) = over {
            return Err(super::running::limit_error(l, &text));
        }
        self.audit_on(&target.id, "run_query", &json!({"sql": sql, "connection": target.name}), "executed", Some(text.lines().next().unwrap_or("")));
        Ok(out(
            format!("{}{text}", if on.is_empty() { String::new() } else { format!("Ran{on}.\n") }),
            json!({"sql": sql, "statements": display, "connection_id": target.id}),
        ))
    }

    /// Schema + stats + (optionally) first rows, masked per policy.
    /// Policy that governs a result: its source connection's (data is
    /// shared on that connection's terms), falling back to this one's.
    pub(super) fn source_policy(&self, result_id: &str) -> Result<databrain_workspace::AiPolicy> {
        let Some(o) = self.engine.outputs().by_result(result_id) else { return Ok(self.policy().clone()) };
        // The tables the output was read from must be readable by the AI
        // (a query the user ran on a table the AI may not read stays hidden).
        self.check_output_tables(&o, 0)?;
        if o.connection_id == self.profile.id {
            return Ok(self.policy().clone());
        }
        let src = self.engine.workspace().get_connection(&o.connection_id).map_err(|_| {
            note_output(&o.handle, Rule::SourceGone);
            AiError::Policy(format!("source connection of {} no longer exists", o.handle))
        })?;
        if !src.ai_policy.ai_enabled {
            note_output(&o.handle, Rule::AiOff);
            return Err(AiError::Policy(format!("{} comes from \"{}\", where AI is disabled", o.handle, src.name)));
        }
        if self.caller == Caller::Mcp && !src.ai_policy.mcp_enabled {
            note_output(&o.handle, Rule::McpNotShared { connection_id: src.id.clone() });
            return Err(AiError::Policy(format!("{} comes from \"{}\", which is not shared with MCP", o.handle, src.name)));
        }
        self.output_provider_allowed(&o.handle, &src)?;
        Ok(src.ai_policy)
    }

    /// The output's SQL reads only tables its connection lets the AI read;
    /// outputs combined on DuckDB (`results.<x>`) are checked through their inputs.
    pub(super) fn check_output_tables(&self, o: &databrain_query_engine::outputs::OutputInfo, depth: usize) -> Result<()> {
        let src = if o.connection_id == self.profile.id {
            self.profile.clone()
        } else {
            self.engine.workspace().get_connection(&o.connection_id).map_err(|_| {
                note_output(&o.handle, Rule::SourceGone);
                AiError::Policy(format!("source connection of {} no longer exists", o.handle))
            })?
        };
        if let Err(r) = crate::access::check_sql_rule(&src, &o.sql) {
            note_output(&o.handle, r.rule);
            return Err(AiError::Policy(format!("{} can't be shared with the assistant: {}", o.handle, r.reason)));
        }
        // An input (a job step, a query on Results that reads another
        // output): its own connection's rules hold through the output built
        // on it, or a step on Results would open any connection's rows.
        if depth > 0 {
            if !src.ai_policy.ai_enabled {
                note_output(&o.handle, Rule::AiOff);
                return Err(AiError::Policy(format!("{} is built on rows from \"{}\", where AI is disabled", o.handle, src.name)));
            }
            if self.caller == Caller::Mcp && !src.ai_policy.mcp_enabled {
                note_output(&o.handle, Rule::McpNotShared { connection_id: src.id.clone() });
                return Err(AiError::Policy(format!("{} is built on rows from \"{}\", which is not shared with MCP", o.handle, src.name)));
            }
            self.output_provider_allowed(&o.handle, &src)?;
            if !src.ai_policy.share_result_rows && !self.allowed_result(&o.result_id) {
                note_output(&o.handle, Rule::RowsNotShared { connection_id: src.id.clone() });
                return Err(AiError::Policy(format!(
                    "{} is built on rows from \"{}\", which does not share result rows with the assistant; mention it with @ to allow it",
                    o.handle, src.name
                )));
            }
        }
        if src.config.kind == databrain_connector_core::ConnectorKind::Duckdb {
            self.check_sql_inputs(&o.sql, Some(&o.result_id), depth + 1, &o.handle)?;
        }
        Ok(())
    }

    /// The outputs DuckDB SQL `sql` reads (`results.<x>`) may be shared, each
    /// checked as an input at `depth` (deeper than 5: not checked further);
    /// `label` names what is built on them, `own` its own result (skipped).
    pub(super) fn check_sql_inputs(&self, sql: &str, own: Option<&str>, depth: usize, label: &str) -> Result<()> {
        if depth > 5 {
            return Ok(());
        }
        // An input that is no longer kept (dropped, not saved at quit,
        // trimmed) can't be checked: its rows' connection is unknown, so
        // the output isn't shared (a combined query's join reads its parts so).
        let names = databrain_connector_core::external::referenced_results(sql);
        let inputs = self.engine.outputs().referenced(sql);
        if inputs.len() < names.len() {
            super::note_rule(Rule::SourceGone);
            return Err(AiError::Policy(format!(
                "{label} is built on a result that is no longer kept, so where its rows came from can't be checked; run its query again"
            )));
        }
        for input in inputs {
            if Some(input.result_id.as_str()) != own {
                self.check_output_tables(&input, depth)?;
            }
        }
        Ok(())
    }

    /// Accept a result id or an output reference (`r12`, `revenue`, `results.x`).
    pub(super) fn resolve_result(&self, r: &str) -> Result<String> {
        if self.engine.results().contains(r) {
            return Ok(r.to_string());
        }
        let o = self.engine.outputs().ensure_loaded(r).map_err(|e| AiError::Policy(e.message))?;
        Ok(o.result_id)
    }

    /// Which columns of a result hold PII under its source connection's
    /// rules, traced through the SQL that made it (aliases, expressions,
    /// `SELECT *`, and outputs combined on DuckDB through their inputs).
    pub(super) fn pii_mask(&self, result_id: &str, columns: &[String], depth: usize) -> Vec<bool> {
        pii_mask(&self.engine, &self.profile, result_id, columns, depth)
    }
}

/// [`ToolContext::pii_mask`] for a conversation on `chat` (a result that
/// isn't an output is masked by its rules): also what the engine asks for
/// each part of the assistant's combined query, outside the tool call.
pub(crate) fn pii_mask(
    engine: &databrain_query_engine::QueryEngine,
    chat: &databrain_workspace::ConnectionProfile,
    result_id: &str,
    columns: &[String],
    depth: usize,
) -> Vec<bool> {
    {
        let Some(o) = engine.outputs().by_result(result_id) else {
            // Not an output: no SQL to trace and no table to match a rule against.
            return policy::masked_by_name(&chat.ai_policy, columns);
        };
        let src = if o.connection_id == chat.id { Ok(chat.clone()) } else { engine.workspace().get_connection(&o.connection_id) };
        let Ok(src) = src else { return vec![true; columns.len()] };
        let pol = &src.ai_policy;
        let mut rule_columns: Vec<String> = pol.pii_columns.iter().filter_map(|p| crate::policy::name_parts(p).pop()).collect();
        // Inputs (`results.<x>`): their masked columns, by every name the SQL may use.
        let mut inputs: std::collections::HashMap<String, Vec<String>> = Default::default();
        if depth < 5 {
            for input in engine.outputs().referenced(&o.sql) {
                if input.result_id == o.result_id {
                    continue;
                }
                let names: Vec<String> = input.columns.iter().map(|c| c.name.clone()).collect();
                let masked: Vec<String> = names
                    .iter()
                    .zip(pii_mask(engine, chat, &input.result_id, &names, depth + 1))
                    .filter(|(_, m)| *m)
                    .map(|(n, _)| n.to_ascii_lowercase())
                    .collect();
                if masked.is_empty() {
                    continue;
                }
                rule_columns.extend(masked.iter().cloned());
                let mut keys = vec![input.handle.clone(), input.reference()];
                keys.extend(input.name.clone());
                for k in keys {
                    let k = k.to_ascii_lowercase();
                    let bare = k.strip_prefix("results.").unwrap_or(&k).trim_matches('"').to_string();
                    inputs.insert(bare.clone(), masked.clone());
                    inputs.insert(format!("results.{bare}"), masked.clone());
                }
            }
        }
        let check = |t: Option<&str>, c: &str| match t.map(|t| t.to_ascii_lowercase().replace('"', "")) {
            Some(t) if inputs.contains_key(&t) => inputs[&t].contains(&c.to_ascii_lowercase()),
            Some(t) if t.starts_with("results.") => false,
            t => is_pii(pol, t.as_deref(), c),
        };
        let opaque = std::cell::RefCell::new(std::collections::HashSet::new());
        let catalog = view_catalog(engine.workspace(), &o.connection_id, &opaque, None);
        // A view whose definition isn't known hides where its columns come
        // from: masked whole, when a rule names a table (a rule on a column
        // alone already matches by name).
        let table_rules = pol.pii_columns.iter().any(|p| crate::policy::name_parts(p).len() > 1);
        let is_opaque = |t: &str| table_rules && opaque.borrow().contains(&t.to_ascii_lowercase());
        crate::pii::masked_columns(&o.sql, src.config.kind, columns, &rule_columns, &check, &crate::pii::Views { catalog: &catalog, opaque: &is_opaque })
    }
}

impl ToolContext {
    /// Read the definitions of the views the SQL of result `result_id` reads
    /// (and the views those read, a few levels down) that aren't kept yet,
    /// so masking traces them; at most a few seconds. Only when the source
    /// connection has a PII rule naming a table.
    pub(super) async fn read_view_definitions(&self, result_id: &str) {
        let Some(o) = self.engine.outputs().by_result(result_id) else { return };
        let ws = self.engine.workspace();
        let Ok(src) = (if o.connection_id == self.profile.id { Ok(self.profile.clone()) } else { ws.get_connection(&o.connection_id) }) else { return };
        self.read_view_definitions_of(&src, &o.sql).await;
    }

    /// [`Self::read_view_definitions`] for `sql` on `src`, before it runs (a
    /// combined query's part has no output yet).
    pub(super) async fn read_view_definitions_of(&self, src: &databrain_workspace::ConnectionProfile, sql: &str) {
        let ws = self.engine.workspace();
        if !src.config.kind.traits().language.is_sql() || !src.ai_policy.pii_columns.iter().any(|p| crate::policy::name_parts(p).len() > 1) {
            return;
        }
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
        let mut tried = std::collections::HashSet::new();
        for _ in 0..4 {
            let opaque = std::cell::RefCell::new(std::collections::HashSet::new());
            let unversioned = std::cell::RefCell::new(std::collections::HashSet::new());
            databrain_lineage::analyze(sql, src.config.kind, &view_catalog(ws, &src.id, &opaque, Some(&unversioned)));
            // Not kept, or kept without a version the database gives (a
            // change wouldn't be seen): read now, once per view.
            let missing: Vec<String> = opaque.into_inner().into_iter().chain(unversioned.into_inner()).filter(|v| tried.insert(v.clone())).collect();
            if missing.is_empty() {
                return;
            }
            for v in missing {
                let Some((schema, name)) = ws.meta_get(&src.id, &v).ok().flatten() else { continue };
                // Fresh: masking follows the view as it is now, never a
                // description kept from before it was redefined.
                let read = self.engine.object_ddl_with(&src.id, &schema, &name, databrain_connector_core::ObjectKind::View, true);
                if tokio::time::timeout_at(deadline, read).await.is_err() {
                    return;
                }
            }
        }
    }

    pub(super) fn summarize(&self, result_id: &str) -> Result<String> {
        let pol = self.source_policy(result_id)?;
        self.summarize_as(result_id, &pol, false)
    }

    /// [`Self::summarize`] under `pol` (what may be shown of its rows), for a
    /// result whose sources were checked otherwise (a combined query's join:
    /// the strictest of its parts' policies). `masked_at_load`: its values
    /// were masked as DuckDB read its inputs (every input given masks, else
    /// refused), so nothing more is masked.
    pub(super) fn summarize_as(&self, result_id: &str, pol: &databrain_workspace::AiPolicy, masked_at_load: bool) -> Result<String> {
        let rs = self.engine.results().get(result_id).map_err(|e| AiError::Internal(e.to_string()))?;
        // Before locking the result: tracing looks outputs up (and their results).
        let names: Vec<String> = rs.lock().info().columns.iter().map(|c| c.name.clone()).collect();
        let mask = if masked_at_load { vec![false; names.len()] } else { self.pii_mask(result_id, &names, 0) };
        let mut g = rs.lock();
        let info = g.info();
        // What goes back, for the trace: counts and column names, never a value.
        let masked: Vec<&String> = names.iter().zip(&mask).filter(|(_, m)| **m).map(|(n, _)| n).collect();
        super::note(|r| {
            r.results.push(json!({
                "rows": info.total_rows,
                "rows_sent": if pol.share_result_rows { (pol.max_rows_to_model as usize).min(info.total_rows) } else { 0 },
                "shared": pol.share_result_rows,
                "masked": masked,
                "whole": !names.is_empty() && masked.len() == names.len(),
            }))
        });
        let view = ViewSpec::default();
        let mut s = String::from("Columns:\n");
        if info.on_disk {
            // A full read per column: SQL does it better for a result this size.
            s = String::from(
                "Columns (no statistics: the result is larger than memory, so its rows are on disk and statistics would read them all, a long-running query; use query_outputs on results.<name> for the ones you need):\n",
            );
        }
        for (i, c) in info.columns.iter().enumerate() {
            let pii = mask.get(i).copied().unwrap_or(true);
            s.push_str(&format!("- {} ({})", c.name, c.db_type.clone().unwrap_or_else(|| c.data_type.clone())));
            if !pii && info.total_rows > 0 && !info.on_disk {
                if let Ok(st) = g.column_stats(&view, i) {
                    s.push_str(&format!(" nulls={} distinct={}", st.nulls, st.distinct));
                    if (pol.share_sample_values || pol.share_result_rows)
                        && let (Some(mn), Some(mx)) = (&st.min, &st.max)
                    {
                        s.push_str(&format!(" min={} max={}", trunc(mn, 40), trunc(mx, 40)));
                    }
                }
            } else if pii {
                s.push_str(" [PII]");
            }
            s.push('\n');
        }
        if pol.share_result_rows && info.total_rows > 0 {
            let n = (pol.max_rows_to_model as usize).min(info.total_rows);
            let page = g.page(&view, 0, n).map_err(|e| AiError::Internal(e.to_string()))?;
            s.push_str(&format!("First {n} rows (TSV):\n"));
            s.push_str(&info.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>().join("\t"));
            s.push('\n');
            for row in page.rows {
                let cells: Vec<String> = row
                    .iter()
                    .zip(&mask)
                    .map(|(v, m)| if *m { "***".into() } else { v.as_deref().map(|x| trunc(x, 80)).unwrap_or_else(|| "NULL".into()) })
                    .collect();
                s.push_str(&cells.join("\t"));
                s.push('\n');
            }
        } else if info.total_rows > 0 {
            s.push_str("(Raw rows are not shared on this connection; use query_result to aggregate locally.)\n");
        }
        Ok(s)
    }

    pub(super) fn result_summary(&self, args: &Value) -> Result<ToolOutput> {
        let id = args
            .get("result_id")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .or_else(|| self.host.current_result())
            .ok_or_else(|| AiError::Policy("no result available".into()))?;
        let id = self.resolve_result(&id)?;
        let text = self.summarize(&id)?;
        self.audit("result_summary", args, "allowed", None);
        Ok(out(format!("result_id={id}\n{text}"), json!({"result_id": id})))
    }

    pub(super) fn allowed_result(&self, id: &str) -> bool {
        self.results.lock().iter().any(|r| r == id) || self.host.current_result().as_deref() == Some(id)
    }

    pub(super) async fn query_result(&self, args: &Value) -> Result<ToolOutput> {
        let id = self.resolve_result(arg(args, "result_id")?)?;
        let id = id.as_str();
        self.read_view_definitions(id).await;
        let sql = arg(args, "sql")?;
        // Results of this conversation, the user's current/mentioned ones,
        // or any output the source connection lets the AI read. The source
        // connection's own rules (AI on, its table rules, its providers)
        // hold for all of them: the result in the grid may come from a
        // connection or a table the AI may not read.
        let source = self.source_policy(id)?;
        if !self.allowed_result(id) && !source.share_result_rows {
            return Err(AiError::Policy("this output was not shared with the assistant (mention it with @, or enable result rows on its connection)".into()));
        }
        let rs = self.engine.results().get(id).map_err(|e| AiError::Internal(e.to_string()))?;
        let (names, batches) = {
            let mut g = rs.lock();
            if g.is_on_disk() {
                return Err(AiError::Internal(format!(
                    "not run: this result ({} rows) is larger than memory, so its rows are on disk; a local aggregate loads every row into memory first, which would be a long-running query (or run out of memory). Query it with query_outputs as results.<name> instead: DuckDB reads its files in batches rather than all at once (still a long read for every row, so filter or aggregate in the SQL)",
                    g.total_rows()
                )));
            }
            let names: Vec<String> = g.schema().fields().iter().map(|f| f.name().clone()).collect();
            (names, g.view_batches(&ViewSpec::default(), 50_000).map_err(|e| AiError::Internal(e.to_string()))?)
        };
        let mask = self.pii_mask(id, &names, 0);
        let masked: Vec<String> = names.iter().zip(&mask).filter(|(_, m)| **m).map(|(n, _)| n.to_ascii_lowercase()).collect();
        // Block PII columns from being selected in local aggregates' output.
        if masked.iter().any(|n| sql.to_ascii_lowercase().contains(n.as_str())) {
            return Err(AiError::Policy("the query references a PII column".into()));
        }
        // The values themselves are masked before the query sees them: a
        // CTE column list, `SELECT *` under another name or any expression
        // can rename a column, never unmask it.
        let batches = resultsql::mask_columns(&batches, &mask)?;
        // SQLite blocks: on a blocking thread, within the time limit, and
        // stopped at once when the turn is (Stop).
        let limits = resultsql::Limits::new(resultsql::QUERY_TIMEOUT);
        let stop = limits.stop.clone();
        let (q_names, q_sql) = (names.clone(), sql.to_string());
        let task = tokio::task::spawn_blocking(move || resultsql::query(&q_names, &batches, &q_sql, 200, &limits));
        let mut t = tokio::select! {
            r = task => r.map_err(|e| AiError::Internal(e.to_string()))??,
            _ = self.cancel.cancelled() => {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
                return Err(AiError::Cancelled);
            }
        };
        // `SELECT *` and the like return them under their own names.
        for (i, c) in t.columns.iter().enumerate() {
            if masked.contains(&c.to_ascii_lowercase()) {
                for r in &mut t.rows {
                    if let Some(v) = r.get_mut(i) {
                        *v = Value::String("***".into());
                    }
                }
            }
        }
        let mut text = t.columns.join("\t");
        text.push('\n');
        for r in &t.rows {
            text.push_str(
                &r.iter()
                    .map(|v| match v {
                        Value::String(s) => trunc(s, 80),
                        Value::Null => "NULL".into(),
                        o => o.to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join("\t"),
            );
            text.push('\n');
        }
        if t.truncated {
            text.push_str("(first 200 rows)\n");
        }
        self.audit("query_result", args, "allowed", Some(&format!("{} rows", t.rows.len())));
        Ok(out(text, json!({"columns": t.columns, "rows": t.rows, "truncated": t.truncated})))
    }

    pub(super) fn list_outputs(&self, args: &Value) -> Result<ToolOutput> {
        let filter = args.get("filter").and_then(|f| f.as_str()).unwrap_or("").to_lowercase();
        let mut lines = Vec::new();
        let mut shown = Vec::new();
        for o in self.engine.outputs().list() {
            if o.state == databrain_query_engine::OutputState::Evicted || super::unrecorded(|| self.source_policy(&o.result_id)).is_err() {
                continue;
            }
            let hay = format!("{} {} {} {}", o.handle, o.name.clone().unwrap_or_default(), o.connection_name, o.sql).to_lowercase();
            if !filter.is_empty() && !hay.contains(&filter) {
                continue;
            }
            let cols: Vec<String> =
                o.columns.iter().take(30).map(|c| format!("{} {}", c.name, c.db_type.clone().unwrap_or_else(|| c.data_type.clone()))).collect();
            lines.push(format!(
                "- {} ({}){} — {} rows{} from \"{}\"\n  columns: {}\n  sql: {}",
                o.reference(),
                o.handle,
                if self.allowed_result(&o.result_id) { " [in this conversation]" } else { "" },
                o.rows,
                if o.truncated { " (capped at the row limit or memory — incomplete)" } else { "" },
                o.connection_name,
                cols.join(", "),
                trunc(&o.sql.replace('\n', " "), 300)
            ));
            shown.push(o.handle.clone());
            if lines.len() >= 40 {
                break;
            }
        }
        self.audit("list_outputs", args, "allowed", Some(&format!("{} outputs", lines.len())));
        let text = if lines.is_empty() { "No outputs available. Run a query first.".to_string() } else { lines.join("\n") };
        Ok(out(text, json!({"outputs": shown})))
    }

    /// Every output `sql` reads as `results.<name>` must be one the assistant
    /// may read: its source connection has AI on (and MCP for an MCP
    /// client), its tables pass the table rules, it shares result rows (or
    /// the user mentioned it). Its sensitive columns are masked as it loads
    /// ([`Self::output_masks`]), so the SQL may name them.
    pub(super) fn check_output_sources(&self, sql: &str) -> Result<()> {
        for o in &self.engine.outputs().referenced(sql) {
            let pol = self.source_policy(&o.result_id)?;
            if !pol.share_result_rows && !self.allowed_result(&o.result_id) {
                return Err(AiError::Policy(format!(
                    "{} is from \"{}\", which does not share result rows with the assistant; mention it with @ to allow it",
                    o.handle, o.connection_name
                )));
            }
        }
        Ok(())
    }

    /// The sensitive columns of every output `sql` reads, for DuckDB to load
    /// as `***` ([`OutputMasks`]): renaming, casting or any expression over
    /// them gets the mask, not the values, and so do error messages.
    pub(super) fn output_masks(&self, sql: &str) -> std::sync::Arc<OutputMasks> {
        let mut masks = std::collections::HashMap::new();
        for o in self.engine.outputs().referenced(sql) {
            let names: Vec<String> = o.columns.iter().map(|c| c.name.clone()).collect();
            let masked = names.iter().zip(self.pii_mask(&o.result_id, &names, 0)).filter(|(_, m)| *m).map(|(n, _)| n.clone()).collect();
            masks.insert(o.result_id.clone(), masked);
        }
        std::sync::Arc::new(OutputMasks(masks))
    }

    pub(super) async fn query_outputs(&self, args: &Value) -> Result<ToolOutput> {
        let sql = arg(args, "sql")?.to_string();
        let refs = self.engine.outputs().referenced(&sql);
        if refs.is_empty() {
            return Err(AiError::Policy("reference outputs as results.<handle or name> (see list_outputs)".into()));
        }
        self.check_output_sources(&sql)?;
        for o in &refs {
            self.read_view_definitions(&o.result_id).await;
        }
        // Local DuckDB, but still reads only.
        let results_conn = self.engine.results_connection().map_err(|e| AiError::Internal(e.message))?;
        if !policy::review_sql(&results_conn, &sql).kind.is_read() {
            super::note_rule(Rule::ReadsOnly);
            return Err(AiError::Policy("query_outputs only runs read-only SQL".into()));
        }
        let limit = self.time_limit();
        let outcomes = self
            .engine
            .run_and_wait_within(
                &self.hub,
                RunRequest {
                    connection_id: results_conn.id.clone(),
                    tab_id: databrain_workspace::SessionRole::Ai {
                        chat: self.session_id.clone().unwrap_or_else(|| "mcp".into()),
                        part: databrain_workspace::AiPart::Outputs,
                    }
                    .key(),
                    output_masks: Some(self.output_masks(&sql)),
                    sql: policy::cap_rows(databrain_connector_core::ConnectorKind::Duckdb, &sql, 1000),
                    base_offset: 0,
                    row_limit: Some(1000),
                    confirmed: true,
                    origin: if self.caller == Caller::Mcp { Origin::Mcp } else { Origin::Ai },
                    session_key: None,
                    output_name: None,
                    params: Default::default(),
                    part_rows: None,
                    pushdown: None,
                    only_part: None,
                    reuse_parts: false,
                    ai_parts: None,
                    ai_step: super::current_step(),
                },
                Some(self.cancel.clone()),
                limit.as_ref(),
            )
            .await
            .map_err(|e| self.run_error(e, databrain_workspace::AiPart::Outputs))?;
        let over = super::running::over_limit(limit.as_ref(), &outcomes);
        let mut text = String::new();
        let mut display = Vec::new();
        for o in &outcomes {
            if let Some(e) = &o.error {
                if over.is_some_and(|l| super::running::is_limit_stop(e, l)) {
                    continue;
                }
                text.push_str(&format!("ERROR: {}{}\n", e.message, super::running::stopped_note(e)));
                continue;
            }
            for n in &o.notices {
                text.push_str(&format!("Note: {n}\n"));
            }
            if let Some(r) = &o.result {
                self.results.lock().push(r.id.clone());
                let handle = self.engine.outputs().by_result(&r.id).map(|x| x.handle).unwrap_or_default();
                text.push_str(&format!("{} rows (output {handle}).\n", r.total_rows));
                // Rows go back to the model: allowed because every source shares them (checked above).
                let rs = self.engine.results().get(&r.id).map_err(|e| AiError::Internal(e.to_string()))?;
                let page = rs.lock().page(&ViewSpec::default(), 0, 200).map_err(|e| AiError::Internal(e.to_string()))?;
                let names: Vec<String> = r.columns.iter().map(|c| c.name.clone()).collect();
                // Masked through the inputs (`select * from results.x`, aliases).
                let mask = self.pii_mask(&r.id, &names, 0);
                text.push_str(&names.join("\t"));
                text.push('\n');
                for row in page.rows {
                    text.push_str(
                        &row.iter()
                            .zip(&mask)
                            .map(|(v, m)| if *m { "***".into() } else { v.as_deref().map(|s| trunc(s, 80)).unwrap_or_else(|| "NULL".into()) })
                            .collect::<Vec<_>>()
                            .join("\t"),
                    );
                    text.push('\n');
                }
                if r.total_rows > 200 {
                    text.push_str("(first 200 rows)\n");
                }
                display.push(json!({"index": o.index, "result": r, "duration_ms": o.duration_ms}));
            }
        }
        if let Some(l) = over {
            return Err(super::running::limit_error(l, &text));
        }
        // On Results, where it ran (its rows' own connections are the outputs').
        self.audit_on(&results_conn.id, "query_outputs", &json!({"sql": sql}), "executed", Some(&format!("{} outputs", refs.len())));
        Ok(out(text, json!({"sql": sql, "statements": display})))
    }

    pub(super) async fn sample_rows(&self, args: &Value) -> Result<ToolOutput> {
        if !self.policy().share_sample_values && !self.policy().share_result_rows {
            return Err(AiError::Policy("sharing sample data is disabled for this connection".into()));
        }
        let t = arg(args, "table")?;
        let o = crate::catalog::AiTables::with_profile(self.engine.workspace(), &self.profile)
            .get(t)?
            .ok_or_else(|| AiError::Policy(crate::knowledge::not_available(t)))?;
        let n = args.get("limit").and_then(|l| l.as_u64()).unwrap_or(5).clamp(1, 20) as usize;
        let kind = self.profile.config.kind;
        let full = o.full_name();
        crate::access::read_table_refusal(&self.profile, &full).map_err(super::refused)?;
        let sql = databrain_connector_core::traits::preview_query(kind, &o.schema, &o.name, n);
        // Sampling is a read the user enabled via policy; no approval prompt.
        let limit = self.time_limit();
        let outcomes = self
            .engine
            .run_and_wait_within(
                &self.hub,
                RunRequest {
                    connection_id: self.profile.id.clone(),
                    // Over MCP, the MCP server's (`ai-sample:mcp`), as its other runs.
                    tab_id: databrain_workspace::SessionRole::Ai {
                        chat: self.session_id.clone().unwrap_or_else(|| "mcp".into()),
                        part: databrain_workspace::AiPart::Sample,
                    }
                    .key(),
                    sql,
                    base_offset: 0,
                    row_limit: Some(n),
                    confirmed: true,
                    origin: if self.caller == Caller::Mcp { Origin::Mcp } else { Origin::Ai },
                    session_key: None,
                    output_name: None,
                    params: Default::default(),
                    output_masks: None,
                    part_rows: None,
                    pushdown: None,
                    only_part: None,
                    reuse_parts: false,
                    ai_parts: None,
                    ai_step: super::current_step(),
                },
                Some(self.cancel.clone()),
                limit.as_ref(),
            )
            .await
            .map_err(|e| self.run_error(e, databrain_workspace::AiPart::Sample))?;
        let o = outcomes.into_iter().next().ok_or_else(|| AiError::Internal("no result".into()))?;
        if let Some(e) = o.error {
            if let Some(l) = limit.as_ref().filter(|l| super::running::is_limit_stop(&e, l)) {
                return Err(super::running::limit_error(l, ""));
            }
            return Err(AiError::Policy(format!("{}{}", e.message, super::running::stopped_note(&e))));
        }
        let r = o.result.ok_or_else(|| AiError::Internal("no rows".into()))?;
        let rs = self.engine.results().get(&r.id).map_err(|e| AiError::Internal(e.to_string()))?;
        let page = rs.lock().page(&ViewSpec::default(), 0, n).map_err(|e| AiError::Internal(e.to_string()))?;
        let pol = self.policy().clone();
        // A view sampled: masked through its definition too (a rule on the
        // table it reads), not only by its own name.
        self.read_view_definitions(&r.id).await;
        let names: Vec<String> = r.columns.iter().map(|c| c.name.clone()).collect();
        let traced = self.pii_mask(&r.id, &names, 0);
        let mut text = r.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>().join("\t");
        text.push('\n');
        for row in page.rows {
            text.push_str(
                &row.iter()
                    .zip(&r.columns)
                    .zip(&traced)
                    .map(|((v, c), &t)| {
                        if t || is_pii(&pol, Some(&full), &c.name) { "***".into() } else { v.as_deref().map(|x| trunc(x, 60)).unwrap_or_else(|| "NULL".into()) }
                    })
                    .collect::<Vec<_>>()
                    .join("\t"),
            );
            text.push('\n');
        }
        if self.engine.outputs().release_result(&r.id) {
            self.engine.outputs_changed();
        }
        self.audit("get_sample_rows", args, "allowed", None);
        Ok(out(text, json!({"table": t})))
    }
}
