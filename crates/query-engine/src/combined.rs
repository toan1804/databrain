//! Combined queries: one statement whose parts run on other connections and
//! are joined in DuckDB (docs/design/cross-connection-queries.md, phase 1).
//!
//! The statement is read by [`parse_combined`]; [`QueryEngine::plan_combined`]
//! decides what each server is asked (the one place: phase 2's pushdown
//! changes `PartPlan::sent` there and nothing downstream) and checks
//! everything before anything runs; [`QueryEngine::run_combined`] runs the
//! parts (at most [`PARALLEL_PARTS`] at once, each on a session of its own),
//! keeps each part's rows as an output of the tab, and runs the outer query
//! on the Results (DuckDB) connection over those outputs.

use std::ops::Range;
use std::sync::atomic::AtomicUsize;

use databrain_connector_core::ConnectorKind;
use databrain_connector_core::sql::{Combined, ConnectionRef, looks_combined, parse_combined};

use super::*;
use crate::guard::Intent;
use crate::outputs::NewOutput;

/// Setting: the rows a part may have before the statement fails (0: no
/// limit). A part is read whole; past this it is refused, never cut.
pub const PART_ROWS_SETTING: &str = "combined_part_rows";
/// Default for [`PART_ROWS_SETTING`].
pub const PART_ROWS_DEFAULT: usize = 1_000_000;
/// Parts run at once.
const PARALLEL_PARTS: usize = 4;
/// Setting: push the outer query's columns, filters and limit into the
/// parts (docs/design/cross-connection-queries.md, §7); default on.
pub const PUSHDOWN_SETTING: &str = "combined_pushdown";
/// [`EngineError::code`] of a part with more rows than the limit.
pub const PART_TOO_LARGE: &str = "part_too_large";
/// [`EngineError::code`] of the assistant's combined statement whose query
/// around the parts failed in DuckDB (its message may quote the parts' rows).
pub const OUTER_FAILED: &str = "outer_failed";

/// What one part asks its server.
#[derive(Debug, Clone)]
pub(crate) struct PartPlan {
    pub name: String,
    pub connection_id: String,
    pub connection_name: String,
    pub kind: ConnectorKind,
    /// What the server is asked, classified: in phase 1 the part as written
    /// with its parameters bound.
    pub sent: Checked,
    /// What pushdown added to the part ("columns id, total", "total > 5"),
    /// for the UI; empty when it runs as written.
    pub pushed: Vec<String>,
    /// The part's SQL in the statement (byte range): error positions.
    pub span: Range<usize>,
    /// The part with its parameters bound, before pushdown: where a
    /// server's position maps back to the part as written.
    pub bound: Checked,
    /// The column classes pushdown planned with (the part's as described,
    /// or as kept from an earlier run), checked against what its run gave.
    pub types: Option<Vec<(String, crate::pushdown::TypeClass)>>,
    /// A limit pushed with filters, checked after the run
    /// (`pushdown::Pushed::checked_limit`).
    pub checked_limit: Option<usize>,
    /// Pushdown wrapped it: where `bound`'s text starts in `sent` (bytes).
    /// `None` when it runs as bound (`sent` is `bound`), or wasn't found.
    pub wrapped_at: Option<Option<usize>>,
}

/// A combined statement, checked: its parts and how the outer query reads them.
#[derive(Debug, Clone)]
pub(crate) struct CombinedPlan {
    pub parts: Vec<PartPlan>,
    parsed: Combined,
    /// The statement as written (spans are into it).
    text: String,
}

impl CombinedPlan {
    /// The outer query, each part read from output `handles[i]`.
    fn outer(&self, handles: &[String]) -> String {
        let mut i = 0;
        self.parsed.outer_sql(&self.text, |_| {
            let h = &handles[i];
            i += 1;
            Self::read_of(h)
        })
    }

    /// What reads part output `h` in the outer query.
    fn read_of(h: &str) -> String {
        format!("(SELECT * FROM results.{h})")
    }

    /// Where byte `at` of [`Self::outer`]`(handles)` is in the text as
    /// written: outside the parts the same text, inside one the part.
    fn text_offset(&self, handles: &[String], at: usize) -> usize {
        let (mut outer, mut written) = (0, 0);
        for (p, h) in self.parsed.parts.iter().zip(handles) {
            let before = p.body_span.start - written;
            if at < outer + before {
                return written + (at - outer);
            }
            outer += before;
            let read = Self::read_of(h).len();
            if at < outer + read {
                return p.body_span.start;
            }
            outer += read;
            written = p.body_span.end;
        }
        (written + (at - outer)).min(self.text.len())
    }
}

/// Where a part reports, as the combined statement of the run it belongs to.
#[derive(Debug, Clone)]
pub(crate) struct PartRun {
    pub job_id: String,
    /// The combined statement's index in the run.
    pub index: usize,
    /// The part's index in the statement: with `index`, its results' ids
    /// (`{job}/{index}/{part}`), unique in the run whatever the parts' names.
    pub part: usize,
    /// Rows read so far by all the statement's parts.
    pub rows: Arc<AtomicUsize>,
    /// Bytes all the statement's parts hold in memory: a part moves to disk
    /// when its rows and the others' pass the statement's cap.
    pub bytes: Arc<AtomicUsize>,
    /// A job step's statement: the one share of the job budget its parts
    /// share (reserved once, [`OutputRegistry::reserve_job_share`]), so
    /// they don't each take one.
    pub job_share: Option<usize>,
}

/// The masks the outer query of the assistant's combined statement reads
/// with: `given` (the outputs it names besides its parts), and each part's
/// output's from `ai.masks`. Fails closed: a part whose masks can't be
/// worked out (an error, a panic) stops the statement, naming the part.
fn part_masks(
    ai: &crate::AiParts,
    plan: &CombinedPlan,
    outs: &[OutputInfo],
    given: Option<&databrain_connector_core::external::OutputMasks>,
) -> Result<databrain_connector_core::external::OutputMasks> {
    let mut masks = given.map(|m| m.0.clone()).unwrap_or_default();
    for (p, o) in plan.parts.iter().zip(outs) {
        let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (ai.masks)(o))).unwrap_or_else(|_| Err("it stopped unexpectedly".into()));
        match got {
            Ok(cols) => {
                masks.insert(o.result_id.clone(), cols);
            }
            Err(why) => {
                return Err(EngineError::new(
                    "invalid",
                    format!(
                        "Part `{}` (on \"{}\"): its sensitive columns couldn't be worked out ({why}), so nothing was read through it",
                        p.name, p.connection_name
                    ),
                ));
            }
        }
    }
    Ok(databrain_connector_core::external::OutputMasks(masks))
}

/// 1-based character position of byte `at` of `text` (an error's position).
fn position_at(text: &str, at: usize) -> u32 {
    text.get(..at).map_or(0, |t| t.chars().count()) as u32 + 1
}

fn refused(text: &str, at: usize, message: impl Into<String>) -> EngineError {
    EngineError { position: Some(position_at(text, at)), ..EngineError::new("invalid", message) }
}

impl QueryEngine {
    /// `text` (one statement, as written) as a combined query, checked, or
    /// `None` when it isn't one. Refused, with the part it is about, unless
    /// every connection exists, every part is one read there (the
    /// connection's own rules: read-only, its dialect), the outer query is a
    /// read in DuckDB, and no part is on a connection where `session_key`
    /// (the tab's, or a notebook's shared one) has a transaction open (the
    /// part runs on a session of its own, which wouldn't see it).
    pub(crate) fn plan_combined(
        &self,
        text: &str,
        params: &HashMap<String, databrain_connector_core::sql::ParamValue>,
        origin: Origin,
        session_key: &str,
        scope: Option<&[String]>,
    ) -> Result<Option<CombinedPlan>> {
        if !looks_combined(text) {
            return Ok(None);
        }
        // Who may run one is decided before any connection is looked up: a
        // refusal names none (the assistant sees no connection's name).
        // A job's steps are its user's (who owns its connections), as `dbr`'s;
        // a notebook's cells too. A dashboard's chart pins one connection.
        // The assistant's own (docs/design/combined-phase4.md §2), and an
        // MCP client's through it (§3): with a scope, only parts naming an
        // id in it (it resolved and checked them), anything else refused as
        // without one.
        let elsewhere = match origin {
            Origin::User | Origin::Cli | Origin::Job => session_key.starts_with("dash:").then_some("a dashboard"),
            Origin::Ai | Origin::Mcp if scope.is_some() => None,
            o => Some(o.as_str()),
        };
        // A stand-in for every name, so the answer never depends on which
        // connections exist: an error comes only once a part was found, so
        // it is a part too. Not one: nothing is looked up.
        if let Some(from) = elsewhere {
            return match parse_combined(text, &mut |_| Ok(ConnectorKind::Postgres)) {
                Ok(None) => Ok(None),
                _ => Err(EngineError::new(
                    "unsupported",
                    format!("A query with parts on other connections (@connection) runs from a query tab, a notebook, a job or `dbr` for now, not from {from}"),
                )),
            };
        }
        // The assistant's: every part an id in its scope, checked before any
        // lookup (a name or another id is refused as without a scope).
        if let Some(scope) = scope {
            let mut outside = false;
            let shape = parse_combined(text, &mut |r| {
                if !matches!(r, ConnectionRef::Id(id) if scope.contains(id)) {
                    outside = true;
                }
                Ok(ConnectorKind::Postgres)
            });
            if outside || shape.is_err() {
                return Err(EngineError::new(
                    "unsupported",
                    "The assistant's query over several connections names each part's connection by an id it may use (@id:…)",
                ));
            }
        }
        let all = self.workspace.list_connections()?;
        let mut found: HashMap<ConnectionRef, ConnectionProfile> = HashMap::new();
        let parsed = parse_combined(text, &mut |r| {
            let p = match r {
                ConnectionRef::Id(id) => all.iter().find(|c| c.id == *id).ok_or_else(|| format!("no connection has the id {id:?}"))?,
                ConnectionRef::Name(n) => databrain_workspace::find_connection(&all, n, "")?,
            };
            found.insert(r.clone(), p.clone());
            Ok(p.config.kind)
        })
        .map_err(|e| refused(text, e.position, e.message))?;
        let Some(parsed) = parsed else { return Ok(None) };
        // Two parts of one name would share a session (and DuckDB refuses the duplicate).
        for (k, p) in parsed.parts.iter().enumerate() {
            if parsed.parts[..k].iter().any(|q| q.name.to_lowercase() == p.name.to_lowercase()) {
                return Err(refused(text, p.body_span.start, format!("Two parts are named `{}`: give each its own name", p.name)));
            }
        }
        let mut missing: Vec<String> = Vec::new();
        let mut parts = Vec::with_capacity(parsed.parts.len());
        for p in &parsed.parts {
            let profile = &found[&p.connection];
            let at = p.sql_span.start;
            let on = format!("Part `{}` (on \"{}\")", p.name, profile.name);
            // A MongoDB part: no `:name` is bound in it (refused, not sent as
            // written), and only commands that give rows to join (§8).
            let mongo = p.kind.traits().language == databrain_connector_core::traits::QueryLanguage::MongoJson;
            if mongo && let Some((off, name)) = databrain_connector_core::mongo_text::colon_parameter(&p.sql) {
                return Err(refused(text, at + off, format!("{on}: parameters aren't bound in MongoDB parts yet (:{name})")));
            }
            let sent = match Checked::new(p.sql.clone(), p.kind).bind(p.kind, params) {
                Ok(c) => c,
                Err(names) => {
                    missing.extend(names.into_iter().filter(|n| !missing.contains(n)).collect::<Vec<_>>());
                    continue;
                }
            };
            if sent.kind() != StatementKind::Read {
                return Err(refused(
                    text,
                    at,
                    format!("{on} must be a query that only reads: this one is {} ({})", sent.classification().keyword, kind_words(sent.kind())),
                ));
            }
            if mongo && let Some(why) = databrain_connector_core::language::mongo_part_refusal(&p.sql) {
                return Err(refused(text, at, format!("{on}: {why}")));
            }
            let one = [PlannedStatement { index: 0, start: 0, end: 0, checked: sent.clone(), combined: false }];
            Self::check_intent(profile, &Intent::Run { plan: &one, confirmed: true }).map_err(|e| EngineError {
                message: format!("{on}: {}", e.message),
                position: Some(position_at(text, at)),
                ..e
            })?;
            // Any part's connection, not only the tab's: a notebook's cells
            // share one session per connection (another cell may have begun
            // one there), and a tab keeps its session on a connection it
            // switched away from.
            if self.in_transaction(&profile.id, session_key) {
                let whose = if matches!(SessionRole::parse(session_key), SessionRole::Notebook { .. }) { "this notebook's" } else { "this tab's" };
                return Err(refused(
                    text,
                    at,
                    format!("{on} runs on a session of its own, which wouldn't see {whose} open transaction there: commit or roll it back first"),
                ));
            }
            parts.push(PartPlan {
                name: p.name.clone(),
                connection_id: profile.id.clone(),
                connection_name: profile.name.clone(),
                kind: p.kind,
                bound: sent.clone(),
                sent,
                pushed: Vec::new(),
                span: p.sql_span.clone(),
                types: None,
                checked_limit: None,
                wrapped_at: None,
            });
        }
        let plan = CombinedPlan { parts, parsed, text: text.to_string() };
        // The outer query, checked as it will run (outputs' handles are
        // names DuckDB reads, so any stands in for them here).
        let stand_in = vec!["r0".to_string(); plan.parsed.parts.len()];
        let outer_sql = plan.outer(&stand_in);
        let outer = Checked::new(outer_sql.clone(), ConnectorKind::Duckdb).bind(ConnectorKind::Duckdb, params);
        match outer {
            Err(names) => missing.extend(names.into_iter().filter(|n| !missing.contains(n)).collect::<Vec<_>>()),
            Ok(o) if o.kind() != StatementKind::Read => {
                // It doesn't parse: its syntax error, where it is in the
                // text as written (refused as before: nothing runs).
                if let Some((why, at)) = databrain_connector_core::sql::syntax_error(o.sql(), ConnectorKind::Duckdb) {
                    // DataBrain's parser, not DuckDB's: DuckDB syntax it doesn't know
                    // (`PIVOT`) lands here too, refused as it was.
                    let message = format!(
                        "Syntax error in the query that reads the parts: {why}. DataBrain reads it before DuckDB runs it, and refuses what it can't read."
                    );
                    // An offset into the outer query as bound (`:name`s put in) can't be placed in the text.
                    let e = match at.filter(|_| o.sql() == outer_sql) {
                        Some(at) => refused(text, plan.text_offset(&stand_in, at), message),
                        None => EngineError::new("invalid", message),
                    };
                    return Err(EngineError { code: Some("syntax".into()), ..e });
                }
                return Err(EngineError::new(
                    "invalid",
                    format!(
                        "The query that reads the parts must only read (it runs in DuckDB): this one is {} ({})",
                        o.classification().keyword,
                        kind_words(o.kind())
                    ),
                ));
            }
            Ok(_) => {}
        }
        if !missing.is_empty() {
            let list = missing.iter().map(|n| format!(":{n}")).collect::<Vec<_>>().join(", ");
            return Err(EngineError { code: Some("missing_parameters".into()), ..EngineError::new("invalid", format!("Enter a value for {list}")) });
        }
        Ok(Some(plan))
    }

    /// Whether this run pushes into its parts: the run's own choice, else
    /// the setting (on by default).
    fn pushdown_on(&self, req: &RunRequest) -> bool {
        req.pushdown.unwrap_or_else(|| self.workspace.get_setting(PUSHDOWN_SETTING).ok().flatten().and_then(|v| v.as_bool()).unwrap_or(true))
    }

    /// Pushdown (§7): each part's column types from a query that returns
    /// none of its rows, then what the outer query lets each server be
    /// asked ([`crate::pushdown::plan`]). What is sent is checked again
    /// as a read on its connection; a part whose types aren't known, or
    /// whose sent SQL isn't a read there, runs as written.
    #[allow(clippy::too_many_arguments)]
    async fn push_down(
        self: &Arc<Self>,
        job_id: &str,
        index: usize,
        req: &RunRequest,
        plan: &mut CombinedPlan,
        cancel: &CancellationToken,
        fresh: bool,
        limit_with_where: bool,
    ) -> Vec<bool> {
        let mut from_cache = vec![false; plan.parts.len()];
        let outer = match Checked::new(plan.outer(&vec!["r0".to_string(); plan.parts.len()]), ConnectorKind::Duckdb).bind(ConnectorKind::Duckdb, &req.params) {
            Ok(o) => o.sql().to_string(),
            Err(_) => return from_cache,
        };
        // Nothing the outer query could push: no part is asked for its types.
        if !crate::pushdown::may_push(&outer) {
            return from_cache;
        }
        // The parts' types: kept from an earlier run (unless `fresh`), else
        // asked for at once.
        let mut types: Vec<Option<Vec<(String, crate::pushdown::TypeClass)>>> = vec![None; plan.parts.len()];
        let mut asks = tokio::task::JoinSet::new();
        for (i, p) in plan.parts.iter().enumerate() {
            // A part not in SQL is asked as written: nothing is pushed into it.
            if !p.kind.traits().language.is_sql() {
                continue;
            }
            if !fresh && let Some(t) = self.kept_part_types(&p.connection_id, p.bound.sql()) {
                types[i] = Some(t);
                from_cache[i] = true;
                continue;
            }
            let (engine, job, req, p, cancel) = (self.clone(), job_id.to_string(), req.clone(), p.clone(), cancel.clone());
            asks.spawn(async move { (i, engine.part_types(&job, index, i, &req, &p, &cancel).await) });
        }
        while let Some(done) = asks.join_next().await {
            if let Ok((i, t)) = done {
                if let Some(t) = &t {
                    self.keep_part_types(&plan.parts[i].connection_id, plan.parts[i].bound.sql(), t.clone());
                }
                types[i] = t;
            }
        }
        let inputs: Vec<crate::pushdown::PartInput> = plan
            .parts
            .iter()
            .zip(&types)
            .map(|(p, t)| crate::pushdown::PartInput { name: &p.name, kind: p.kind, sql: p.sent.sql(), columns: t.as_deref() })
            .collect();
        let pushed = crate::pushdown::plan_with(&outer, &inputs, limit_with_where);
        for ((p, x), t) in plan.parts.iter_mut().zip(pushed).zip(types) {
            p.types = t;
            let Some(x) = x.filter(|_| p.kind.traits().language.is_sql()) else { continue };
            let sent = Checked::new(x.sent, p.kind);
            let one = [PlannedStatement { index: 0, start: 0, end: 0, checked: sent.clone(), combined: false }];
            let allowed = self
                .workspace
                .get_connection(&p.connection_id)
                .is_ok_and(|prof| Self::check_intent(&prof, &Intent::Run { plan: &one, confirmed: true }).is_ok());
            if sent.kind() == StatementKind::Read && allowed {
                // Positions now count in the wrapper, around the part's text.
                // `wrap` puts the part in trimmed (and without a last `;`).
                let inner = p.bound.sql().trim().trim_end_matches(';').trim_end();
                let lead = p.bound.sql().len() - p.bound.sql().trim_start().len();
                p.wrapped_at = Some(sent.sql().find(inner).and_then(|at| at.checked_sub(lead)));
                p.sent = sent;
                p.pushed = x.what;
                p.checked_limit = x.checked_limit;
            }
        }
        // Kept types matter only where they pushed something.
        for (c, p) in from_cache.iter_mut().zip(&plan.parts) {
            *c &= !p.pushed.is_empty();
        }
        from_cache
    }

    /// Whether any part whose types came from the cache (`from_cache`) has
    /// other types now (described again): those are kept instead. A run
    /// that used kept types and failed, or whose parts arrived with other
    /// classes, runs again only then; otherwise its answer (or error) is
    /// the one an uncached run gives.
    async fn types_changed(
        self: &Arc<Self>,
        job_id: &str,
        index: usize,
        req: &RunRequest,
        plan: &CombinedPlan,
        from_cache: &[bool],
        cancel: &CancellationToken,
    ) -> bool {
        let mut changed = false;
        for (i, p) in plan.parts.iter().enumerate().filter(|(i, _)| from_cache[*i]) {
            if cancel.is_cancelled() {
                return false;
            }
            let now = self.part_types(job_id, index, i, req, p, cancel).await;
            if now.as_ref() != p.types.as_ref() {
                match now {
                    Some(t) => self.keep_part_types(&p.connection_id, p.bound.sql(), t),
                    None => self.describes.drop_part_types(&p.connection_id, p.bound.sql()),
                }
                changed = true;
            }
        }
        changed && !cancel.is_cancelled()
    }

    /// The classes a part's output arrived with, as `part_types` reads them.
    fn output_classes(&self, o: &OutputInfo, kind: ConnectorKind) -> Option<Vec<(String, crate::pushdown::TypeClass)>> {
        let schema = self.results.get(&o.result_id).ok().map(|rs| rs.lock().schema())?;
        let db: HashMap<&str, Option<&str>> = o.columns.iter().map(|c| (c.name.as_str(), c.db_type.as_deref())).collect();
        Some(
            schema
                .fields()
                .iter()
                .map(|f| (f.name().clone(), crate::pushdown::TypeClass::of_field(f, db.get(f.name().as_str()).copied().flatten(), kind)))
                .collect(),
        )
    }

    /// Drop what an attempt kept (its parts' outputs and the join's), when
    /// the statement runs again; never an output it reused (`keep`).
    fn drop_attempt(&self, outputs: &[OutputInfo], join_result: Option<&str>, keep: &[Option<OutputInfo>]) {
        for o in outputs.iter().filter(|o| !keep.iter().flatten().any(|k| k.handle == o.handle)) {
            let _ = self.outputs.remove(&o.handle);
            self.results.remove(&o.result_id);
        }
        if let Some(rid) = join_result {
            if let Some(o) = self.outputs.list().into_iter().find(|o| o.result_id == rid) {
                let _ = self.outputs.remove(&o.handle);
            }
            self.results.remove(rid);
        }
    }

    /// A part's output columns and their classes, from its query wrapped to
    /// return no row; `None` when it can't be asked so.
    #[allow(clippy::too_many_arguments)]
    async fn part_types(
        self: &Arc<Self>,
        job_id: &str,
        index: usize,
        part: usize,
        req: &RunRequest,
        p: &PartPlan,
        cancel: &CancellationToken,
    ) -> Option<Vec<(String, crate::pushdown::TypeClass)>> {
        // The part before pushdown (what its types are of).
        let sql = crate::pushdown::describe_sql(p.bound.sql(), p.kind)?;
        let checked = Checked::new(sql, p.kind);
        if checked.kind() != StatementKind::Read {
            return None;
        }
        let mut on = req.clone();
        on.connection_id = p.connection_id.clone();
        on.session_key = Some(part_session(req, &p.name));
        on.output_masks = None;
        // One row: a small fixed share, never a reservation of the job's
        // budget of its own (which frees idle job outputs to make room).
        let job_share = Some(TYPES_QUERY_BYTES);
        let run = PartRun { job_id: job_id.to_string(), index, part, rows: Arc::new(AtomicUsize::new(0)), bytes: Arc::new(AtomicUsize::new(0)), job_share };
        let stmt = PlannedStatement { index: 0, start: 0, end: 0, checked, combined: false };
        let job = format!("{job_id}/{index}/{part}/types");
        let out = self.run_statement(&job, &on, &stmt, Some(1), cancel.child_token(), None, Some(&run), &mut crate::trace::Clock::off()).await.ok()?;
        let r = out.result?;
        let schema = self.results.get(&r.id).ok().map(|rs| rs.lock().schema());
        self.results.remove(&r.id);
        let schema = schema?;
        // The server's type name (as the grid shows it) tells text from what arrives as text.
        let db: HashMap<&str, Option<&str>> = r.columns.iter().map(|c| (c.name.as_str(), c.db_type.as_deref())).collect();
        Some(
            schema
                .fields()
                .iter()
                .map(|f| (f.name().clone(), crate::pushdown::TypeClass::of_field(f, db.get(f.name().as_str()).copied().flatten(), p.kind)))
                .collect(),
        )
    }

    /// This tab's earlier output of part `p` that may stand for it now
    /// ([`OutputRegistry::claim_part_output`](crate::OutputRegistry::claim_part_output)):
    /// read as bound (its rows are a superset: the outer query applies every
    /// term again) or with exactly what this run sends (unless a limit is
    /// pushed with filters, which is checked after the run), when the
    /// connection's write count was what it is now. Never a DuckDB part
    /// (it may read files, or results here that ran again, which no write
    /// marks; and it is local, so cheap to read again), nor one whose rows
    /// change with the time (`now()`, `random()`).
    /// Nor a MongoDB part (which writes and which values read the clock,
    /// `$$NOW` or `new Date()`, aren't told apart yet: read again).
    fn claim_part(&self, req: &RunRequest, p: &PartPlan) -> Option<OutputInfo> {
        if p.kind == ConnectorKind::Duckdb || !p.kind.traits().language.is_sql() || volatile(p.bound.sql()) {
            return None;
        }
        let seq = self.write_seq(&p.connection_id)?;
        let mut sqls = vec![p.bound.sql()];
        if p.checked_limit.is_none() && p.sent.sql() != p.bound.sql() {
            sqls.push(p.sent.sql());
        }
        self.outputs.claim_part_output(&req.tab_id, &p.name, &p.connection_id, &sqls, seq)
    }

    /// The rows a part may have: the run's own (`part_rows`, 0 = no
    /// limit), else the setting, else [`PART_ROWS_DEFAULT`].
    fn part_rows(&self, req: &RunRequest) -> Option<usize> {
        let n = req
            .part_rows
            .unwrap_or_else(|| self.workspace.get_setting(PART_ROWS_SETTING).ok().flatten().and_then(|v| v.as_u64()).map_or(PART_ROWS_DEFAULT, |v| v as usize));
        (n > 0).then_some(n)
    }

    /// Run statement `stmt` of `req`, a combined query: its parts (each
    /// output of the tab, announced by [`JobEvent::PartFinished`]), then
    /// the outer query on the Results connection, whose outcome is the
    /// statement's. A part that fails stops the others.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn run_combined(
        self: &Arc<Self>,
        job_id: &str,
        req: &RunRequest,
        stmt: &PlannedStatement,
        limit: Option<usize>,
        cancel: CancellationToken,
        waiter: Option<&Waiter>,
        clock: &mut crate::trace::Clock,
    ) -> Result<StatementOutcome> {
        use crate::trace::Phase;
        let text = &req.sql[stmt.start..stmt.end];
        let results = self.results_connection()?;
        // Each attempt's trace starts again from what the run knew.
        let base = clock.trace.clone();
        let cap = self.part_rows(req);
        // Asked again when kept types turned out old (`fresh`), or a limit
        // pushed with filters was filled by rows DuckDB dropped.
        // A tapped tab (`dbr --csv`) prints rows as they come: never a run
        // that may be done again (no kept types, no checked limit).
        let tapped = self.taps.lock().contains_key(&req.tab_id);
        let (mut fresh, mut limit_with_where) = (tapped, !tapped);
        let mut notices: Vec<String> = Vec::new();
        let mut earlier_claims: Vec<String> = Vec::new();
        for attempt in 0..3 {
            // Said before pushdown, which may open the parts' sessions (the
            // trace's phase starts after it).
            clock.began(Phase::Parts, Instant::now());
            // The last attempt can't be checked again: nothing it would check.
            if attempt == 2 {
                limit_with_where = false;
            }
            let mut plan = self
                .plan_combined(text, &req.params, req.origin, req.session_key(), req.ai_scope())?
                .ok_or_else(|| EngineError::new("internal", "the statement is no longer a combined query"))?;
            let mut from_cache = vec![false; plan.parts.len()];
            if self.pushdown_on(req) {
                from_cache = self.push_down(job_id, stmt.index, req, &mut plan, &cancel, fresh, limit_with_where).await;
            }
            let cached = from_cache.iter().any(|c| *c);
            // "Run the join only": the parts this tab read already, and that
            // nothing DataBrain ran has written since, aren't read again.
            let claimed: Vec<Option<OutputInfo>> = plan.parts.iter().map(|p| if req.reuse_parts { self.claim_part(req, p) } else { None }).collect();
            // What an earlier attempt reused and this one doesn't (written
            // meanwhile) is no longer one of the tab's results.
            for h in earlier_claims.iter().filter(|h| !claimed.iter().flatten().any(|c| &c.handle == *h)) {
                self.outputs.unclaim(&req.tab_id, h);
            }
            earlier_claims = claimed.iter().flatten().map(|c| c.handle.clone()).collect();
            // A run that may be done again shows its parts only once it is final.
            let hold = attempt < 2 && (cached || plan.parts.iter().any(|p| p.checked_limit.is_some()));
            clock.trace = base.clone();
            let attempt_at = Instant::now();
            if clock.on() {
                clock.trace.combined = Some(crate::trace::CombinedTrace { parts: plan.parts.len() as u32, reused: claimed.iter().flatten().count() as u32 });
            }
            let (parts, held) = self.run_parts(job_id, req, stmt, &plan, &claimed, cap, &cancel, waiter, text, hold).await;
            clock.until_now(Phase::Parts, attempt_at);
            // The attempt is final: its parts' events and history rows go out.
            let emit = |held: Held| {
                self.write_part_history(held.history);
                for ev in held.events {
                    if let Some(w) = waiter {
                        let _ = w.send(ev.clone());
                    }
                    self.events.emit(ev);
                }
            };
            let outs = match parts {
                Ok(outs) => outs,
                Err(e) => {
                    if hold && cached && e.kind != "cancelled" && self.types_changed(job_id, stmt.index, req, &plan, &from_cache, &cancel).await {
                        self.drop_attempt(&outputs_of(&held.events), None, &claimed);
                        fresh = true;
                        notices.push(TYPES_CHANGED.into());
                        continue;
                    }
                    emit(held);
                    return Err(e);
                }
            };
            // Kept types that no longer match what the parts gave: a class
            // by name, or, for every column (nothing pruned: a CTE that names
            // its columns reads them by place), their names in order.
            let stale = plan.parts.iter().zip(&outs).zip(&from_cache).any(|((p, o), c)| {
                *c && self.output_classes(o, p.kind).is_some_and(|got| {
                    let kept = p.types.as_deref().unwrap_or(&[]);
                    let reordered = got.len() == kept.len() && got.iter().zip(kept).any(|((a, _), (b, _))| a != b);
                    reordered || got.iter().any(|(n, t)| kept.iter().find(|(k, _)| k == n).is_some_and(|(_, kt)| kt != t))
                })
            });
            if hold && stale && self.types_changed(job_id, stmt.index, req, &plan, &from_cache, &cancel).await {
                self.drop_attempt(&outs, None, &claimed);
                fresh = true;
                notices.push(TYPES_CHANGED.into());
                continue;
            }
            let handles: Vec<String> = outs.iter().map(|o| o.handle.clone()).collect();
            let outer = match Checked::new(plan.outer(&handles), ConnectorKind::Duckdb).bind(ConnectorKind::Duckdb, &req.params) {
                Ok(o) if o.kind() == StatementKind::Read => o,
                Ok(_) => {
                    emit(held);
                    return Err(EngineError::new("invalid", "The query that reads the parts must only read (it runs in DuckDB)"));
                }
                Err(names) => {
                    emit(held);
                    return Err(EngineError::new("invalid", format!("Enter a value for :{}", names.join(", :"))));
                }
            };
            let mut on_results = req.clone();
            on_results.connection_id = results.id.clone();
            // The assistant's: each part's output masked as its own
            // connection's rules say, with what the outer query reads besides.
            if let Some(ai) = &req.ai_parts {
                match part_masks(ai, &plan, &outs, req.output_masks.as_deref()) {
                    Ok(m) => on_results.output_masks = Some(Arc::new(m)),
                    Err(e) => {
                        emit(held);
                        return Err(e);
                    }
                }
            }
            let ran = outer.sql().to_string();
            let outer_stmt = PlannedStatement { index: stmt.index, start: stmt.start, end: stmt.end, checked: outer, combined: false };
            let joined_at = Instant::now();
            clock.began(Phase::Join, joined_at);
            let o = self.run_statement(job_id, &on_results, &outer_stmt, limit, cancel.clone(), waiter, None, clock).await;
            clock.until_now(Phase::Join, joined_at);
            let o = match o {
                Ok(o) => o,
                Err(e) => {
                    if e.kind == "connection" || e.code.as_deref() == Some(databrain_connector_core::SESSION_ENDED) {
                        self.drop_session(&results.id, req.session_key());
                    }
                    if hold && cached && e.kind != "cancelled" && self.types_changed(job_id, stmt.index, req, &plan, &from_cache, &cancel).await {
                        self.drop_attempt(&outs, None, &claimed);
                        fresh = true;
                        notices.push(TYPES_CHANGED.into());
                        continue;
                    }
                    emit(held);
                    // The assistant's: said apart from a part's own failure,
                    // whatever DuckDB's message says.
                    // DataBrain's own refusal (a code no SQL can set) stays as it is.
                    if req.ai_parts.is_some() && e.kind != "cancelled" && e.code.as_deref() != Some(databrain_connector_core::REFUSED_FOR_AI) {
                        return Err(EngineError { code: Some(OUTER_FAILED.into()), ..e });
                    }
                    return Err(e);
                }
            };
            // A limit pushed with filters, filled by rows DuckDB then dropped:
            // the server had more; that part is read again without it. A join
            // that was cut (the tab's row limit, memory) can't tell, and an
            // export of every row reads it again from the parts: read again too.
            let joined = o.result.as_ref().map(|r| (r.total_rows, r.truncated));
            let short = plan
                .parts
                .iter()
                .zip(&outs)
                .any(|(p, out)| p.checked_limit.is_some_and(|n| out.rows >= n && joined.is_some_and(|(rows, cut)| rows < n || cut)));
            if hold && short {
                self.drop_attempt(&outs, o.result.as_ref().map(|r| r.id.as_str()), &claimed);
                limit_with_where = false;
                notices.push("A part's pushed filter kept rows the query then dropped, so its limit wasn't enough: it was read again without the limit".into());
                continue;
            }
            emit(held);
            let mut o = o;
            let reused: Vec<String> =
                plan.parts.iter().zip(&claimed).filter_map(|(p, c)| c.as_ref().map(|c| format!("`{}` ({})", p.name, ago(now_ms() - c.started_at)))).collect();
            if !reused.is_empty() {
                notices.push(format!(
                    "Reused this tab's rows of {} (nothing DataBrain ran has written there since). Changes made outside DataBrain aren't seen: run the statement to read every part again",
                    reused.join(", ")
                ));
            }
            o.notices.extend(notices);
            // What ran, reading each part as `results.<handle>`: the output's
            // SQL, so whatever reads the join later (the assistant's policy
            // and masks, an export of every row) traces it to the parts.
            return Ok(StatementOutcome { ran_sql: Some(ran), ..o });
        }
        Err(EngineError::new("internal", "the combined query ran again too often"))
    }

    /// Run the parts of `plan` (four at once), each an output of the tab;
    /// a part `claimed` (reused) isn't run, its output stands for it.
    /// With `hold`, their `PartFinished` events are returned instead of sent
    /// (the statement may run again); else sent as each finishes. A part
    /// that fails stops the others.
    #[allow(clippy::too_many_arguments)]
    async fn run_parts(
        self: &Arc<Self>,
        job_id: &str,
        req: &RunRequest,
        stmt: &PlannedStatement,
        plan: &CombinedPlan,
        claimed: &[Option<OutputInfo>],
        cap: Option<usize>,
        cancel: &CancellationToken,
        waiter: Option<&Waiter>,
        text: &str,
        hold: bool,
    ) -> (Result<Vec<OutputInfo>>, Held) {
        let stop = cancel.child_token();
        let rows = Arc::new(AtomicUsize::new(0));
        let bytes = Arc::new(AtomicUsize::new(0));
        // A job step: one share of the job budget for the statement, which
        // its parts' memory counter (`bytes`) is held to; kept reserved
        // until the parts are outputs.
        let (job_share, _reserved) = if crate::outputs::is_job_tab(&req.tab_id) && self.results.spill_root().is_some() {
            let earlier = self.results.bytes_before(job_id, stmt.index);
            let (b, r) =
                self.outputs.reserve_job_share(&format!("{job_id}/{}/parts", stmt.index), &req.tab_id, |free| crate::run::result_memory_cap(free, earlier));
            (Some(b), Some(r))
        } else {
            (None, None)
        };
        let mut outs: Vec<Option<OutputInfo>> = claimed.to_vec();
        let mut held = Held::default();
        let mut failure: Option<EngineError> = None;
        let mut tasks = tokio::task::JoinSet::new();
        let finished = |i: usize, output: OutputInfo, reused: bool, held: &mut Held| {
            let p = &plan.parts[i];
            let ev = JobEvent::PartFinished {
                job_id: job_id.to_string(),
                tab_id: req.tab_id.clone(),
                index: stmt.index,
                part: p.name.clone(),
                connection_name: p.connection_name.clone(),
                pushed: if reused { Vec::new() } else { p.pushed.clone() },
                output: Box::new(output),
                reused,
            };
            if hold {
                held.events.push(ev);
            } else {
                if let Some(w) = waiter {
                    let _ = w.send(ev.clone());
                }
                self.events.emit(ev);
            }
        };
        for (i, c) in claimed.iter().enumerate() {
            if let Some(o) = c {
                finished(i, o.clone(), true, &mut held);
            }
        }
        let mut next = 0;
        loop {
            while next < plan.parts.len() && claimed[next].is_some() {
                next += 1;
            }
            while next < plan.parts.len() && tasks.len() < PARALLEL_PARTS && failure.is_none() && !stop.is_cancelled() {
                let (engine, part, i) = (self.clone(), plan.parts[next].clone(), next);
                let (req, stop) = (req.clone(), stop.clone());
                let run = PartRun { job_id: job_id.to_string(), index: stmt.index, part: i, rows: rows.clone(), bytes: bytes.clone(), job_share };
                tasks.spawn(async move {
                    let (outcome, history) = engine.run_part(&req, &part, run, cap, stop).await;
                    (i, outcome, history)
                });
                next += 1;
                while next < plan.parts.len() && claimed[next].is_some() {
                    next += 1;
                }
            }
            let Some(done) = tasks.join_next().await else { break };
            // Its history row: kept with the attempt's events while it may run again.
            if let Ok((_, _, history)) = &done {
                if hold {
                    held.history.push(history.clone());
                } else {
                    self.write_part_history(vec![history.clone()]);
                }
            }
            match done {
                Ok((i, Ok(output), _)) => {
                    outs[i] = Some(output.clone());
                    finished(i, output, false, &mut held);
                }
                Ok((i, Err(e), _)) => {
                    // The first real failure says why; a part stopped because
                    // of it only says "cancelled".
                    let p = &plan.parts[i];
                    let e = part_error(text, p, e);
                    if failure.as_ref().is_none_or(|f| f.kind == "cancelled" && e.kind != "cancelled") {
                        failure = Some(e);
                    }
                    stop.cancel();
                }
                Err(e) => {
                    failure.get_or_insert_with(|| EngineError::new("internal", format!("a part stopped unexpectedly: {e}")));
                    stop.cancel();
                }
            }
        }
        if let Some(e) = failure {
            return (Err(e), held);
        }
        if cancel.is_cancelled() {
            return (Err(ConnectorError::cancelled().into()), held);
        }
        (Ok(outs.into_iter().map(|o| o.expect("every part finished")).collect()), held)
    }

    /// One part: read whole on its connection's session for this tab
    /// ([`SessionRole::Part`]), kept as an output of the tab, with its
    /// history row on that connection (written by the caller once the
    /// attempt is final). More rows than `cap` fail it, as does anything
    /// else that would keep fewer rows than the server has.
    async fn run_part(
        self: &Arc<Self>,
        req: &RunRequest,
        p: &PartPlan,
        run: PartRun,
        cap: Option<usize>,
        cancel: CancellationToken,
    ) -> (Result<OutputInfo>, NewHistory) {
        let key = part_session(req, &p.name);
        let mut on = req.clone();
        on.connection_id = p.connection_id.clone();
        on.session_key = Some(key.clone());
        on.output_masks = None;
        // Results of its own (`{job}/{statement}/{part}:0`): never one of the
        // run's statements, nor another statement's part of the same name.
        let part_job = format!("{}/{}/{}", run.job_id, run.index, run.part);
        let stmt = PlannedStatement { index: 0, start: 0, end: 0, checked: p.sent.clone(), combined: false };
        // Before the read: a write that starts after this moves the count.
        let write_seq = self.write_seq(&p.connection_id);
        let started_at = now_ms();
        let t0 = Instant::now();
        let mut clock = crate::trace::Clock::new(self.trace_on.load(std::sync::atomic::Ordering::Relaxed), t0);
        let outcome = self.run_statement(&part_job, &on, &stmt, cap, cancel, None, Some(&run), &mut clock).await;
        if matches!(&outcome, Err(e) if e.kind == "cancelled") {
            // The run wasn't asked to stop: another part failed, and the others stop.
            let (by, at) = self.stop_by(&run.job_id).map_or((crate::trace::StopBy::PartFailed, None), |(b, at)| (b, Some(at)));
            clock.stopped(by, at);
        }
        let trace = clock.finish();
        let outcome = outcome.and_then(|o| self.read_whole(o, cap));
        if matches!(&outcome, Err(e) if e.kind == "connection" || e.code.as_deref() == Some(databrain_connector_core::SESSION_ENDED)) {
            self.drop_session(&p.connection_id, &key);
        }
        let output = outcome.as_ref().ok().map(|r| {
            self.outputs.add(NewOutput {
                result: r.clone(),
                connection_id: p.connection_id.clone(),
                connection_name: p.connection_name.clone(),
                kind: p.kind,
                sql: p.sent.sql().to_string(),
                tab_id: req.tab_id.clone(),
                statement_index: run.index,
                row_limit: None,
                origin: req.origin,
                // Loading every row later takes the tab's key, which the
                // tab's runs hold too (never the part's session, which a
                // run of the tab may be using).
                session_key: req.session_key().to_string(),
                part: Some(p.name.clone()),
                part_of: None,
                started_at: Some(started_at),
                write_seq,
            })
        });
        let (status, rows, error) = match &outcome {
            Ok(r) => (RunStatus::Success, Some(r.total_rows as i64), None),
            // Stopped for a reason (History, the assistant's time limit): kept, as the join's.
            Err(e) if e.kind == "cancelled" => (RunStatus::Cancelled, None, self.stop_reason(&run.job_id)),
            Err(e) => (RunStatus::Error, None, Some(e.message.clone())),
        };
        let history = NewHistory {
            origin: req.origin,
            connection_id: Some(p.connection_id.clone()),
            sql: p.sent.sql().to_string(),
            started_at,
            duration_ms: t0.elapsed().as_millis() as i64,
            rows,
            status: Some(status),
            error,
            output_handle: output.as_ref().map(|o| o.handle.clone()),
            result_id: output.as_ref().map(|o| o.result_id.clone()),
            group_id: Some(history_group(&run.job_id, run.index)),
            group_join: false,
            run_id: Some(run.job_id.clone()),
            stmt_index: Some(run.index as i64),
            trace_json: trace.as_ref().map(crate::QueryTrace::to_json),
            ai_step: req.ai_step,
        };
        (outcome.map(|_| output.expect("an output for a result")), history)
    }

    /// Parts' history rows of a final attempt.
    fn write_part_history(&self, rows: Vec<NewHistory>) {
        if rows.is_empty() {
            return;
        }
        crate::blocking(|| {
            for h in rows {
                let _ = self.workspace.add_history(h);
            }
        });
    }

    /// A part's rows, read whole: more than `cap` rows fail it, as does
    /// anything else that kept fewer rows than the server has.
    fn read_whole(&self, o: StatementOutcome, cap: Option<usize>) -> Result<ResultInfo> {
        let r = o.result.ok_or_else(|| EngineError::new("invalid", "it returned no rows (a part must be a query)"))?;
        if r.truncated {
            self.results.remove(&r.id);
            let at_cap = cap.is_some_and(|c| r.total_rows >= c);
            return Err(if at_cap {
                EngineError {
                    code: Some(PART_TOO_LARGE.into()),
                    ..EngineError::new(
                        "invalid",
                        format!(
                            "it has more than {} rows, and a part is read whole: filter it in the part, or run again without the limit",
                            group_digits(cap.unwrap_or_default())
                        ),
                    )
                }
            } else {
                let why = o.notices.last().cloned().unwrap_or_default();
                EngineError::new("invalid", format!("it couldn't be read whole, so the join would be wrong. {why}"))
            });
        }
        // Documents whose later fields were left out of the columns (MongoDB
        // infers them from the first rows): the join would miss them.
        if let Some(why) = left_out(&o.notices) {
            self.results.remove(&r.id);
            return Err(EngineError::new("invalid", format!("it couldn't be read whole, so the join would be wrong. {why}")));
        }
        Ok(r)
    }

    /// "Run this part": part `name` of combined statement `stmt` alone, on
    /// its connection and its own session (as the join reads it, never the
    /// tab's), as written with its parameters (no pushdown), read whole up to
    /// the part cap. Its rows are the statement's result; nothing else of
    /// the statement runs. The whole statement was checked
    /// ([`Self::plan_combined`]): every part a read, the outer query too.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn run_one_part(
        self: &Arc<Self>,
        job_id: &str,
        req: &RunRequest,
        stmt: &PlannedStatement,
        name: &str,
        cancel: CancellationToken,
        waiter: Option<&Waiter>,
        resolved: &mut Option<(crate::PartOf, String)>,
        clock: &mut crate::trace::Clock,
    ) -> Result<StatementOutcome> {
        let text = &req.sql[stmt.start..stmt.end];
        let plan = self
            .plan_combined(text, &req.params, req.origin, req.session_key(), req.ai_scope())?
            .ok_or_else(|| EngineError::new("internal", "the statement is no longer a combined query"))?;
        let p = plan
            .parts
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| EngineError::new("invalid", format!("This statement has no part named `{name}`")))?;
        let part_of = crate::PartOf {
            name: p.name.clone(),
            connection_id: p.connection_id.clone(),
            connection_name: p.connection_name.clone(),
            kind: p.kind,
            // Before the read, as a join's part ([`Self::run_part`]).
            write_seq: self.write_seq(&p.connection_id),
        };
        // Known before it runs: a failed run is the part's connection's too (its history).
        *resolved = Some((part_of.clone(), p.bound.sql().to_string()));
        let cap = self.part_rows(req);
        let key = part_session(req, &p.name);
        let mut on = req.clone();
        on.connection_id = p.connection_id.clone();
        on.session_key = Some(key.clone());
        on.output_masks = None;
        let one = PlannedStatement { index: stmt.index, start: 0, end: 0, checked: p.bound.clone(), combined: false };
        let outcome = self.run_statement(job_id, &on, &one, cap, cancel, waiter, None, clock).await;
        if matches!(&outcome, Err(e) if e.kind == "connection" || e.code.as_deref() == Some(databrain_connector_core::SESSION_ENDED)) {
            self.drop_session(&p.connection_id, &key);
        }
        let (r, notices, server_ms) = match outcome {
            Ok(o) => {
                let (notices, server_ms) = (o.notices.clone(), o.server_ms);
                (self.read_whole(o, cap).map_err(|e| part_error(text, p, e))?, notices, server_ms)
            }
            Err(e) => return Err(part_error(text, p, e)),
        };
        Ok(StatementOutcome { result: Some(r), rows_affected: None, notices, server_ms, ran_sql: Some(p.bound.sql().to_string()), part_of: Some(part_of) })
    }
}

/// The session part `name` of a combined statement in `req` runs on
/// ([`SessionRole::Part`]): the tab's, or a notebook cell's (its run key,
/// not the notebook's shared session, so two cells' parts of one name
/// never share one, and closing the cell releases them).
pub(crate) fn part_session(req: &RunRequest, name: &str) -> String {
    let tab = match SessionRole::parse(req.session_key()) {
        SessionRole::Notebook { .. } => &req.tab_id,
        _ => req.session_key(),
    };
    SessionRole::Part { tab: tab.to_string(), name: name.to_string() }.key()
}

/// The memory a part's types query (one row) may keep in a job step.
const TYPES_QUERY_BYTES: usize = 1 << 20;

/// The notice of a run done again because kept part types were old.
const TYPES_CHANGED: &str = "A part's column types had changed since they were last read: its rows were read again";

/// Words whose value changes from one read to the next (the time, a
/// sample), in the dialects DataBrain runs, written with or without
/// parentheses (`CURRENT_DATE`, `SAMPLE (10)`).
const VOLATILE_WORDS: &[&str] = &[
    "current_date",
    "current_time",
    "current_timestamp",
    "current_datetime",
    "localtime",
    "localtimestamp",
    "sysdate",
    "systimestamp",
    "dbms_random",
    "tablesample",
    "sample",
];

/// Functions whose value changes from one call to the next (the time,
/// random numbers, new ids, sequences): counted only when called (`uuid(`,
/// not a column named `uuid`).
const VOLATILE_CALLS: &[&str] = &[
    "now",
    "now64",
    "today",
    "yesterday",
    "clock_timestamp",
    "statement_timestamp",
    "transaction_timestamp",
    "timeofday",
    "sysdatetime",
    "sysdatetimeoffset",
    "sysutcdatetime",
    "getdate",
    "getutcdate",
    "curdate",
    "curtime",
    "utc_timestamp",
    "utc_date",
    "utc_time",
    "unix_timestamp",
    "random",
    "rand",
    "rand64",
    "randomblob",
    "uniform",
    "uuid",
    "uuid_string",
    "uuid_short",
    "gen_random_uuid",
    "generate_uuid",
    "generateuuidv4",
    "newid",
    "newsequentialid",
    "sys_guid",
    "seq1",
    "seq2",
    "seq4",
    "seq8",
    "rand32",
    "randcanonical",
    "generateuuidv7",
    "normal",
];

/// PostgreSQL's special date and time input: `'now'::timestamptz`,
/// `'today'::date` read the clock.
const VOLATILE_LITERALS: &[&str] = &["'now'", "'today'", "'tomorrow'", "'yesterday'"];

/// `sql` may name a word of [`VOLATILE_WORDS`] or call a function of
/// [`VOLATILE_CALLS`]: read again, its rows may differ though nothing was
/// written. In a string or a comment too: refusing a reuse too often is
/// safe.
fn volatile(sql: &str) -> bool {
    let lower = sql.to_ascii_lowercase();
    if VOLATILE_LITERALS.iter().any(|l| lower.contains(l)) {
        return true;
    }
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut rest = sql;
    while let Some(start) = rest.find(is_word) {
        let tail = &rest[start..];
        let end = tail.find(|c: char| !is_word(c)).unwrap_or(tail.len());
        let (word, after) = tail.split_at(end);
        let called = after.trim_start().starts_with('(');
        if VOLATILE_WORDS.iter().any(|v| word.eq_ignore_ascii_case(v)) || (called && VOLATILE_CALLS.iter().any(|v| word.eq_ignore_ascii_case(v))) {
            return true;
        }
        rest = after;
    }
    false
}

/// The notice saying a part's rows left fields out, if one does.
fn left_out(notices: &[String]) -> Option<&String> {
    notices.iter().find(|n| databrain_connector_core::documents::left_fields_out(n))
}

/// What an attempt that may run again keeps back until it is final: its
/// parts' `PartFinished` events and history rows. A discarded attempt's
/// go nowhere.
#[derive(Default)]
pub(crate) struct Held {
    events: Vec<JobEvent>,
    history: Vec<NewHistory>,
}

/// History's group of a combined statement: its join and its parts
/// (`{job}:{statement index}`).
pub(crate) fn history_group(job_id: &str, index: usize) -> String {
    format!("{job_id}:{index}")
}

/// The outputs a held attempt's part events carry.
fn outputs_of(held: &[JobEvent]) -> Vec<OutputInfo> {
    held.iter()
        .filter_map(|e| match e {
            JobEvent::PartFinished { output, .. } => Some((**output).clone()),
            _ => None,
        })
        .collect()
}

/// A part's error as the statement's: it names the part and its
/// connection, and its position is in the statement.
fn part_error(text: &str, p: &PartPlan, e: EngineError) -> EngineError {
    if e.kind == "cancelled" {
        return e;
    }
    let before = text.get(..p.span.start).map_or(0, |t| t.chars().count()) as u32;
    EngineError {
        message: format!("Part `{}` (on \"{}\"): {}", p.name, p.connection_name, e.message),
        position: Some(e.position.and_then(|pos| written_in_part(p, pos)).map_or(before + 1, |pos| before + pos)),
        ..e
    }
}

/// A server's 1-based character position in what a part sent, as one in
/// the part as written: out of pushdown's wrapper, then through its
/// parameters. `None` when it is in the wrapper (the part's start is shown).
fn written_in_part(p: &PartPlan, pos: u32) -> Option<u32> {
    let in_bound = match p.wrapped_at {
        None => pos,
        Some(at) => {
            let at = at?;
            let sent = p.sent.sql();
            let byte = sent.char_indices().nth(pos.saturating_sub(1) as usize).map_or(sent.len(), |(b, _)| b);
            let len = p.bound.sql().len();
            if byte < at || byte >= at + len {
                return None;
            }
            p.bound.sql()[..byte - at].chars().count() as u32 + 1
        }
    };
    Some(p.bound.written_position(in_bound))
}

fn kind_words(k: StatementKind) -> &'static str {
    match k {
        StatementKind::Read => "a read",
        StatementKind::Dml => "it changes data",
        StatementKind::Ddl => "it changes the schema",
        StatementKind::Session => "a session setting",
        StatementKind::Transaction => "transaction control",
        StatementKind::Other => "an admin statement",
        StatementKind::Unknown => "DataBrain can't tell that it only reads",
    }
}

/// How long ago `ms` milliseconds is, in words: "read 40 s ago", "read 3 min ago".
fn ago(ms: i64) -> String {
    let s = (ms.max(0) / 1000) as u64;
    match s {
        0..60 => format!("read {s} s ago"),
        60..3600 => format!("read {} min ago", s / 60),
        3600..86_400 => format!("read {} h {} min ago", s / 3600, s % 3600 / 60),
        _ => format!("read {} days ago", s / 86_400),
    }
}

/// `1000000` as `1,000,000`.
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A part whose documents had fields left out (MongoDB infers its
    /// columns from the first rows) fails: the join would miss them.
    #[test]
    fn a_part_with_fields_left_out_isnt_whole() {
        let mut b = databrain_connector_core::documents::RowBatcher::with_inference(10, 1);
        let cell = |v: i64| databrain_connector_core::documents::Cell::new(databrain_connector_core::value::Value::Int(v), "int");
        b.push(vec![("a".into(), cell(1))]).unwrap();
        b.push(vec![("a".into(), cell(2)), ("later".into(), cell(3))]).unwrap();
        let notices: Vec<String> = b
            .finish()
            .unwrap()
            .into_iter()
            .filter_map(|e| match e {
                databrain_connector_core::stream::StreamEvent::Notice(n) => Some(n),
                _ => None,
            })
            .collect();
        assert!(left_out(&notices).is_some_and(|n| n.contains("later")), "{notices:?}");
        assert!(left_out(&["a type notice".to_string()]).is_none());
    }

    /// A part's session is its tab's, or its notebook cell's (never the
    /// notebook's shared one, which every cell runs on).
    #[test]
    fn a_part_runs_on_its_tabs_or_cells_session() {
        let req = |tab: &str, session: Option<&str>| RunRequest {
            connection_id: "c".into(),
            tab_id: tab.into(),
            sql: String::new(),
            base_offset: 0,
            row_limit: None,
            confirmed: true,
            origin: Origin::User,
            session_key: session.map(str::to_string),
            output_name: None,
            params: Default::default(),
            output_masks: None,
            part_rows: None,
            pushdown: None,
            only_part: None,
            reuse_parts: false,
            ai_parts: None,
            ai_step: None,
        };
        let owner = |r: &RunRequest| match SessionRole::parse(&part_session(r, "o")) {
            SessionRole::Part { tab, name } => {
                assert_eq!(name, "o");
                tab
            }
            other => panic!("{other:?}"),
        };
        assert_eq!(owner(&req("t1", None)), "t1");
        assert_eq!(owner(&req("nb:n1:c1", Some("nb:n1"))), "nb:n1:c1");
        assert_eq!(owner(&req("nb:n1:c2", Some("nb:n1"))), "nb:n1:c2");
        // A run key sharing another session that is no notebook's: that session's.
        assert_eq!(owner(&req("t1#x", Some("t1"))), "t1");
        let cell = SessionRole::parse(&part_session(&req("nb:n1:c1", Some("nb:n1")), "o"));
        assert!(cell.belongs_to("nb:n1:c1") && !cell.belongs_to("nb:n1") && !cell.belongs_to("nb:n1:c2"));
    }

    /// Parts whose rows change with the time (or are random) aren't
    /// reused; a word that only contains one is no such function.
    #[test]
    fn parts_that_change_with_the_time_are_volatile() {
        for sql in [
            "select now()",
            "select * from t where d > CURRENT_DATE - 1",
            "select getdate()",
            "select x, random() from t",
            "select sysdate from dual",
            "select newid()",
            "select x, random () from t",
            "select now64(3), yesterday()",
            "select uuid_string()",
            "select dbms_random.value from dual",
            "select * from t tablesample system (10)",
            "select * from t sample 0.1",
            "select * from t where d >= 'today'::date",
            "select 'NOW'::timestamptz",
            "select generateUUIDv7()",
        ] {
            assert!(volatile(sql), "{sql}");
        }
        for sql in
            ["select nowhere, randomized from t", "select * from orders where created_at > '2026-01-01'", "select uuid_col from t", "select uuid, now from t"]
        {
            assert!(!volatile(sql), "{sql}");
        }
    }

    /// A server's position in what a part sent maps to the part as
    /// written: through pushdown's wrapper and the part's parameters; in
    /// the wrapper itself there is none (the part's start is shown).
    #[test]
    fn part_positions_through_the_wrapper_and_parameters() {
        let params = HashMap::from([("v".to_string(), databrain_connector_core::sql::ParamValue { value: "a long value".into(), raw: false, typed: None })]);
        let written = "select :v, nope from t";
        let bound = Checked::new(written, ConnectorKind::Postgres).bind(ConnectorKind::Postgres, &params).unwrap();
        let wrapper = format!("SELECT \"x\" FROM (\n{}\n) databrain_part WHERE \"x\" > 1", bound.sql());
        let mut p = PartPlan {
            name: "a".into(),
            connection_id: "c".into(),
            connection_name: "c".into(),
            kind: ConnectorKind::Postgres,
            sent: bound.clone(),
            bound: bound.clone(),
            pushed: vec![],
            span: 0..written.len(),
            types: None,
            checked_limit: None,
            wrapped_at: None,
        };
        let chars = |s: &str, w: &str| s[..s.find(w).unwrap()].chars().count() as u32 + 1;
        // As bound.
        assert_eq!(written_in_part(&p, chars(bound.sql(), "nope")), Some(chars(written, "nope")));
        // Wrapped.
        p.wrapped_at = Some(wrapper.find(bound.sql()));
        p.sent = Checked::new(wrapper.clone(), ConnectorKind::Postgres);
        assert_eq!(written_in_part(&p, chars(&wrapper, "nope")), Some(chars(written, "nope")));
        assert_eq!(written_in_part(&p, chars(&wrapper, "databrain_part")), None, "in the wrapper");
        assert_eq!(written_in_part(&p, chars(&wrapper, "long value")), Some(chars(written, ":v")), "in a value");
        // Wrapped, but the part's text wasn't found in it.
        p.wrapped_at = Some(None);
        assert_eq!(written_in_part(&p, 3), None);
    }

    #[test]
    fn digits_are_grouped() {
        assert_eq!(group_digits(1_000_000), "1,000,000");
        assert_eq!(group_digits(999), "999");
        assert_eq!(group_digits(1234), "1,234");
    }

    #[test]
    fn positions_count_characters() {
        assert_eq!(position_at("ab", 0), 1);
        assert_eq!(position_at("äb", 2), 2);
    }
}
