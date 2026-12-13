//! Policy engine: decides whether an AI tool call may run, needs the user's
//! approval, or is blocked. Enforced in code, never delegated to the model.

use databrain_connector_core::ConnectorKind;
use databrain_connector_core::sql::{Classification, ParsedStatement, StatementKind, parse_script};
use databrain_workspace::{AiPolicy, ConnectionProfile, EnvTag, RunQueryPolicy};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "decision", content = "reason", rename_all = "snake_case")]
pub enum Decision {
    Allow,
    Ask(String),
    /// Like `Ask`, but only the user in DataBrain can approve it: an MCP
    /// client's own approval is not enough (it may approve tools blindly).
    Confirm(String),
    Deny(String),
}

/// Which rule decided a tool call, as a code (the decision's text is for the
/// model): recorded with the call for its trace, never read to decide.
/// Set at the same branch that makes the decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum Rule {
    /// AI is off for the connection.
    AiOff,
    /// "AI may run queries: never".
    RunQueryNever,
    /// The text has no statement.
    NoSql,
    /// A read-only connection refused a statement (`keyword`: its first word).
    ReadOnly { keyword: String },
    /// "Allow write statements" is off (`kind`: the riskiest statement's).
    WritesOff { kind: StatementKind },
    /// The AI may not write on a production connection.
    Production,
    /// A write, asked (writes are allowed here).
    AskWrite { missing_where: bool },
    /// A session or transaction statement, asked.
    AskSession,
    /// A read, asked ("AI may run queries: ask").
    AskRead,
    /// A read, run without asking ("AI may run queries: reads").
    AutoRead,
    /// A read calling functions DataBrain doesn't know only read: asked, or
    /// for the user only (the decision says which).
    UnknownFunctions { names: Vec<String> },
    /// A table the access rules refuse, by the list that refused it.
    TableDenied { table: String, list: TableList },
    /// Access rules are set and the tables can't be told.
    TablesUnknown { cause: TablesUnknownCause, table: Option<String> },
    /// The connection doesn't allow this conversation's AI provider.
    ProviderNotAllowed { connection_id: String },
    /// The tool's `connection` argument named another connection, whose
    /// policy applied (the rules after it are that connection's).
    OtherConnection { connection_id: String },
    /// Over MCP: the connection isn't shared with MCP.
    McpNotShared { connection_id: String },
    /// Over MCP: a tool only DataBrain's assistant has (jobs).
    AppOnlyTool,
    /// Over MCP: a tool on the app's editor.
    EditorTool,
    /// The arguments aren't a complete JSON object (cut off).
    Malformed,
    /// A combined query's part, by its own connection's rule.
    Part { name: String, connection_id: String, rule: Box<Rule> },
    /// A combined query always takes one approval for all its parts.
    CombinedOneApproval,
    /// A combined query's outer query (DuckDB, on Results), by its rule.
    Outer { rule: Box<Rule> },
    /// A combined query refused by a rule of combined queries (`part`: the
    /// part's name, `None` for the outer query or the whole).
    CombinedRefused { part: Option<String>, why: CombinedWhy },
    /// An output (a result) the call reads, refused by its source's rule.
    Output { handle: String, rule: Box<Rule> },
    /// The output's source connection is gone, or an input is no longer kept.
    SourceGone,
    /// The source connection doesn't share result rows with the assistant.
    RowsNotShared { connection_id: String },
    /// A tool that only reads (`query_outputs`) was given SQL that doesn't.
    ReadsOnly,
}

/// The rules of combined queries, besides each part's own connection's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CombinedWhy {
    /// A DuckDB part could read outputs without their masks.
    DuckdbPart,
    /// A part only the user may approve (it may write through a function).
    NeedsUser,
    /// A part, or the outer query, that doesn't only read.
    MustRead,
    /// SQL edited in the card into one with parts: the assistant must propose it.
    EditedParts,
}

/// The access list that refused a table: its deny list, or an allow list it isn't on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TableList {
    ReadDeny,
    ReadAllow,
    WriteDeny,
    WriteAllow,
}

/// Why access rules can't tell the tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TablesUnknownCause {
    /// `USE`, `SET search_path`: later names resolve elsewhere.
    DefaultChanged,
    /// Tables named in text, at run time, or in another query's results.
    Hidden,
    /// A statement whose tables can't be read (`COPY`, `CALL`…).
    Opaque,
    /// A name without its catalog or schema, where the rules need them.
    NotQualified,
}

#[derive(Debug, Clone, Serialize)]
pub struct SqlReview {
    pub decision: Decision,
    /// The rule behind `decision`.
    pub rule: Rule,
    pub statements: Vec<Classification>,
    /// Highest-risk classification across statements.
    pub kind: StatementKind,
    /// A read that could write: it calls functions DataBrain doesn't know
    /// only read (asked, or confirmed by the user only).
    pub could_write: bool,
}

/// Review SQL the AI wants to execute on a connection.
pub fn review_sql(profile: &ConnectionProfile, sql: &str) -> SqlReview {
    let kind = profile.config.kind;
    let policy = &profile.ai_policy;
    // Read once: classification, the read-only rule, the function check
    // and the table rules all work from these.
    let pieces = parse_script(sql, kind);
    let stmts: Vec<Classification> = pieces.iter().map(|p| p.classification().clone()).collect();
    let worst = stmts.iter().map(|c| c.kind).max().unwrap_or(StatementKind::Unknown);
    let (mut decision, mut rule) = decide(profile, policy, &stmts, worst);
    let mut writes_through = false;
    if profile.config.read_only && !matches!(decision, Decision::Deny(_)) {
        if let Some((d, r)) = read_only_decision(profile, &pieces) {
            writes_through = matches!(d, Decision::Confirm(_));
            (decision, rule) = (d, r);
        }
    } else if !matches!(decision, Decision::Deny(_)) {
        match write_denied(profile) {
            // The AI may not write here (writes off, production…): a "read"
            // calling a user function can still write through it.
            Some(why) => {
                if let Some((d, r)) = function_writes(profile, &pieces, &why) {
                    writes_through = true;
                    (decision, rule) = (d, r);
                }
            }
            // It may: writes always ask, so a "read" that could write
            // (unknown functions, SQL that can't be parsed) asks too.
            None if decision == Decision::Allow => {
                let fns = could_write(&pieces);
                if !fns.is_empty() {
                    writes_through = true;
                    decision = Decision::Ask(format!("This query calls {}, which could write", fns.join(", ")));
                    rule = Rule::UnknownFunctions { names: fns };
                }
            }
            None => {}
        }
    }
    // Tables the AI may read / write (checked after the connection-wide rules,
    // so their reasons come first).
    if !matches!(decision, Decision::Deny(_))
        && let Err(refusal) = crate::access::check_parsed(profile, sql, &pieces)
    {
        decision = Decision::Deny(refusal.reason);
        rule = refusal.rule;
    }
    SqlReview { decision, rule, statements: stmts, kind: worst, could_write: writes_through }
}

fn decide(profile: &ConnectionProfile, policy: &AiPolicy, stmts: &[Classification], worst: StatementKind) -> (Decision, Rule) {
    if !policy.ai_enabled {
        return (Decision::Deny("AI is disabled for this connection".into()), Rule::AiOff);
    }
    if stmts.is_empty() {
        return (Decision::Deny("no SQL statement".into()), Rule::NoSql);
    }
    if policy.run_query == RunQueryPolicy::Never {
        return (Decision::Deny("running queries is disabled for the AI on this connection; propose the SQL instead".into()), Rule::RunQueryNever);
    }
    let all_read = stmts.iter().all(|c| c.kind.is_read());
    if !all_read {
        let is_write = |c: &&Classification| c.kind.is_write() || c.kind == StatementKind::Unknown || c.kind == StatementKind::Other;
        if let Some(first) = stmts.iter().find(is_write) {
            if profile.config.read_only {
                return (Decision::Deny("the connection is read-only".into()), Rule::ReadOnly { keyword: first.keyword.clone() });
            }
            if !policy.allow_write {
                return (
                    Decision::Deny(format!(
                        "{worst:?} statements are not allowed for the AI on this connection; write the SQL into the editor for the user to run"
                    )),
                    Rule::WritesOff { kind: worst },
                );
            }
            if profile.env == EnvTag::Prod {
                return (Decision::Deny("the AI may not modify a production connection".into()), Rule::Production);
            }
            let mw = stmts.iter().any(|c| c.missing_where);
            let reason = if mw { "Writes data without a WHERE clause" } else { "Modifies data or schema" };
            return (Decision::Ask(reason.into()), Rule::AskWrite { missing_where: mw });
        }
        // Session / transaction statements.
        return (Decision::Ask("Changes session or transaction state".into()), Rule::AskSession);
    }
    match policy.run_query {
        RunQueryPolicy::AutoRead => (Decision::Allow, Rule::AutoRead),
        _ => (Decision::Ask("Run read-only query".into()), Rule::AskRead),
    }
}

/// Why the AI may not write to this connection at all, if it may not: the
/// rules [`review_sql`] applies to writes, for writes that are not SQL the
/// AI wrote (a job's load step inserting into a table).
pub fn write_denied(profile: &ConnectionProfile) -> Option<String> {
    let policy = &profile.ai_policy;
    if !policy.ai_enabled {
        return Some("AI is disabled for this connection".into());
    }
    if policy.run_query == RunQueryPolicy::Never {
        return Some("running queries is disabled for the AI on this connection".into());
    }
    if profile.config.read_only {
        return Some("the connection is read-only".into());
    }
    if !policy.allow_write {
        return Some("writes are not allowed for the AI on this connection".into());
    }
    if profile.env == EnvTag::Prod {
        return Some("the AI may not modify a production connection".into());
    }
    None
}

/// Read-only connections: what `decide` allowed may still be refused.
/// - Session and transaction statements are denied like writes (`SET
///   default_transaction_read_only = off`, `BEGIN READ WRITE`), except a
///   harmless `USE` or `SET` (see `read_only_allows`).
/// - Functions that could write need the user (see [`function_writes`]).
fn read_only_decision(profile: &ConnectionProfile, pieces: &[ParsedStatement]) -> Option<(Decision, Rule)> {
    if let Some(p) = pieces.iter().find(|p| !p.read_only_allows()) {
        let keyword = p.classification().keyword.clone();
        return Some((Decision::Deny(format!("the connection is read-only: {keyword} statements are not run on it")), Rule::ReadOnly { keyword }));
    }
    function_writes(profile, pieces, "the connection is read-only")
}

/// Functions that act outside the session's read-only mode: `dblink*` opens
/// its own (writable) connection, `set_config` changes settings such as
/// `search_path` (which table rules rely on), and server-admin and file
/// functions reach beyond the database (Postgres `pg_read_file`,
/// `pg_ls_*`, MySQL `load_file`). Lower case, without schema.
const OUTSIDE_READ_ONLY: &[&str] = &[
    "load_file",
    "pg_stat_file",
    "pg_ls_logdir",
    "pg_ls_waldir",
    "pg_ls_tmpdir",
    "pg_ls_archive_statusdir",
    "pg_ls_logicalsnapdir",
    "pg_ls_logicalmapdir",
    "pg_ls_replslotdir",
    "pg_ls_summariesdir",
    "pg_current_logfile",
    "set_config",
    "pg_terminate_backend",
    "pg_cancel_backend",
    "pg_reload_conf",
    "pg_rotate_logfile",
    "pg_read_file",
    "pg_read_binary_file",
    "pg_ls_dir",
    "pg_file_write",
    "lo_import",
    "lo_export",
    "lo_unlink",
];

/// Functions `pieces` call that are not known built-ins (each once), or a
/// note that the SQL can't be parsed.
fn could_write(pieces: &[ParsedStatement]) -> Vec<String> {
    let mut fns: Vec<String> = Vec::new();
    for f in pieces.iter().flat_map(ParsedStatement::unknown_functions) {
        if !fns.contains(&f) {
            fns.push(f);
        }
    }
    fns
}

fn outside_read_only(f: &str) -> bool {
    let last = f.rsplit('.').next().unwrap_or(f).trim_matches(['"', '`', '[', ']']).to_ascii_lowercase();
    last.starts_with("dblink") || OUTSIDE_READ_ONLY.contains(&last.as_str())
}

/// `Confirm` when the SQL calls functions that are not known built-ins
/// (`SELECT dbo.write_fn()` is a read to the parser, but the function may
/// write): the AI may not write here (`why`), so only the user in DataBrain
/// may approve it, never automatically or by an MCP client.
///
/// A read-only session on the server (Postgres, MySQL, SQLite, DuckDB,
/// ClickHouse) stops writes in functions, but only on a connection set to
/// read-only: elsewhere the session can write, so every unknown function
/// counts. Functions acting outside that mode count even then.
fn function_writes(profile: &ConnectionProfile, pieces: &[ParsedStatement], why: &str) -> Option<(Decision, Rule)> {
    let kind = profile.config.kind;
    // Not Redshift: its read-only session isn't known to be enforced.
    let server_read_only = profile.config.server_read_only();
    let session_read_only = profile.config.read_only && server_read_only;
    let mut fns: Vec<String> = Vec::new();
    for f in could_write(pieces) {
        if session_read_only && !outside_read_only(&f) {
            continue;
        }
        fns.push(f);
    }
    (!fns.is_empty()).then(|| {
        let reason = if session_read_only {
            format!("this query calls {}, which acts outside {}'s read-only session ({why})", fns.join(", "), kind.traits().name)
        } else if server_read_only {
            format!("this query calls {}, which could write: the connection isn't read-only ({why})", fns.join(", "))
        } else {
            let name = if profile.config.is_redshift() { "Amazon Redshift" } else { kind.traits().name };
            format!("{name} has no read-only mode on the server, and this query calls {}, which could write ({why})", fns.join(", "))
        };
        (Decision::Confirm(reason), Rule::UnknownFunctions { names: fns })
    })
}

/// Whether `provider` (this conversation's, `None` when it has none: MCP)
/// may receive a connection's schema and data: no list means any provider.
pub fn provider_allowed(policy: &AiPolicy, provider: Option<&str>) -> bool {
    policy.allowed_providers.is_empty() || provider.is_none_or(|p| policy.allowed_providers.iter().any(|a| a == p))
}

/// A read query with a row cap added on the server, where that is safe:
/// one `SELECT` / `WITH` statement without a limit of its own, on an engine
/// whose limit is a trailing `LIMIT n`. Everything else is returned as it
/// is: the engine's row limit stops the fetch at the cap either way.
///
/// The cap is appended, never a wrapping subquery: a subquery needs every
/// column named and unique (SQL Server, MySQL, Oracle refuse `count(*)` or
/// two `id` columns in one), can't hold a `WITH` on SQL Server, and drops
/// the order.
pub fn cap_rows(kind: ConnectorKind, sql: &str, limit: usize) -> String {
    use databrain_connector_core::traits::RowLimit;
    let s = sql.trim().trim_end_matches(';').trim();
    let t = kind.traits();
    if !t.language.is_sql() || t.row_limit != RowLimit::Limit || parse_script(s, kind).len() != 1 {
        return s.to_string();
    }
    let lower = s.to_ascii_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).filter(|w| !w.is_empty()).collect();
    let first = words.first().copied().unwrap_or("");
    // Clauses a trailing LIMIT can't follow (or that already limit), among
    // the statement's last words.
    let closing = words.iter().rev().take(6).any(|w| matches!(*w, "limit" | "fetch" | "offset" | "for" | "into" | "format" | "settings"));
    if closing || !(first == "select" || first == "with") {
        return s.to_string();
    }
    // On its own line: the statement may end in a `--` comment.
    format!("{s}\nLIMIT {limit}")
}

/// Whether a column name must be masked for this connection. A rule is
/// `column` (any table) or `[catalog.][schema.]table.column`. Table names
/// are compared part by part from the right, as far as both go: the rule
/// `public.users.email` matches SQL that writes `users` (it may be that
/// table: fail closed) or `public.users`, but not `sales.users`; the rule
/// `users.email` matches `crm.public.users`, not `superusers`.
pub fn is_pii(policy: &AiPolicy, table: Option<&str>, column: &str) -> bool {
    let c = unquote(column);
    policy.pii_columns.iter().any(|p| {
        let parts = name_parts(p);
        let Some((col, rule_table)) = parts.split_last() else { return false };
        if *col != c {
            return false;
        }
        rule_table.is_empty() || table.is_some_and(|t| same_table(rule_table, &name_parts(t)))
    })
}

/// Columns to mask when nothing says which table they come from (a result
/// with no SQL to trace): one named like any rule's column, with or
/// without a table in the rule (`users.email` masks `email`: it may be
/// that table's; fail closed).
pub fn masked_by_name(policy: &AiPolicy, columns: &[String]) -> Vec<bool> {
    let rules: Vec<String> = policy.pii_columns.iter().filter_map(|p| name_parts(p).pop()).collect();
    columns.iter().map(|c| rules.contains(&unquote(c))).collect()
}

/// The parts of a dotted name, unquoted and lower-cased (`"Public".users` → `public`, `users`).
pub fn name_parts(name: &str) -> Vec<String> {
    name.split('.').map(unquote).filter(|p| !p.is_empty()).collect()
}

fn unquote(s: &str) -> String {
    s.trim().trim_matches(|c| matches!(c, '"' | '`' | '[' | ']')).to_ascii_lowercase()
}

/// The same table when the parts both names have (counted from the right) agree.
pub fn same_table(a: &[String], b: &[String]) -> bool {
    let n = a.len().min(b.len());
    n > 0 && a[a.len() - n..] == b[b.len() - n..]
}

#[cfg(test)]
mod tests {

    /// `could_write`: a read calling a function DataBrain doesn't know only
    /// reads, asked (writes allowed) or confirmed (not); a plain read isn't.
    #[test]
    fn a_read_that_could_write_says_so() {
        let mut p = databrain_workspace::ConnectionProfile {
            id: "c".into(),
            name: "c".into(),
            config: databrain_connector_core::ConnectionConfig::new(ConnectorKind::Postgres, databrain_auth::AuthMethod::None),
            color: None,
            env: EnvTag::Dev,
            folder_id: None,
            has_secret: false,
            ai_policy: AiPolicy { run_query: RunQueryPolicy::AutoRead, ..Default::default() },
            created_at: 0,
            updated_at: 0,
        };
        let plain = review_sql(&p, "select id from orders");
        assert!(!plain.could_write && plain.decision == Decision::Allow);
        let confirmed = review_sql(&p, "select mystery(id) from orders");
        assert!(confirmed.could_write && matches!(confirmed.decision, Decision::Confirm(_)), "{:?}", confirmed.decision);
        p.ai_policy.allow_write = true;
        let asked = review_sql(&p, "select mystery(id) from orders");
        assert!(asked.could_write && matches!(asked.decision, Decision::Ask(_)), "{:?}", asked.decision);
        // A write is no read that could write: denied or asked as a write.
        assert!(!review_sql(&p, "delete from orders where id = 1").could_write);
    }

    use super::*;
    use databrain_auth::AuthMethod;
    use databrain_connector_core::ConnectionConfig;

    fn profile(env: EnvTag, policy: AiPolicy) -> ConnectionProfile {
        ConnectionProfile {
            id: "c".into(),
            name: "c".into(),
            config: ConnectionConfig::new(ConnectorKind::Postgres, AuthMethod::Password { user: "u".into() }),
            color: None,
            env,
            folder_id: None,
            has_secret: false,
            ai_policy: policy,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn decisions() {
        let p = profile(EnvTag::Dev, AiPolicy::default());
        assert!(matches!(review_sql(&p, "select 1").decision, Decision::Ask(_)));
        assert!(matches!(review_sql(&p, "delete from t").decision, Decision::Deny(_)));
        let auto = profile(EnvTag::Dev, AiPolicy { run_query: RunQueryPolicy::AutoRead, ..Default::default() });
        assert_eq!(review_sql(&auto, "with x as (select 1) select * from x").decision, Decision::Allow);
        assert!(matches!(review_sql(&auto, "with d as (delete from t returning *) select * from d").decision, Decision::Deny(_)));
        let writer = profile(EnvTag::Dev, AiPolicy { allow_write: true, ..Default::default() });
        assert_eq!(review_sql(&writer, "update t set a=1").decision, Decision::Ask("Writes data without a WHERE clause".into()));
        let prod = profile(EnvTag::Prod, AiPolicy { allow_write: true, ..Default::default() });
        assert!(matches!(review_sql(&prod, "update t set a=1 where id=1").decision, Decision::Deny(_)));
        let never = profile(EnvTag::Dev, AiPolicy { run_query: RunQueryPolicy::Never, ..Default::default() });
        assert!(matches!(review_sql(&never, "select 1").decision, Decision::Deny(_)));
        // Table rules: an allowed read still runs (even automatically), a denied one never.
        let rules = profile(EnvTag::Dev, AiPolicy { run_query: RunQueryPolicy::AutoRead, read_deny: vec!["%.hr.%".into()], ..Default::default() });
        assert_eq!(review_sql(&rules, "select * from sales.orders").decision, Decision::Allow);
        assert!(matches!(review_sql(&rules, "select * from hr.pay").decision, Decision::Deny(r) if r.contains("hr.pay")));
    }

    /// EXPLAIN of a write is that write, in every form: on a production
    /// connection with auto-read it is refused, never run as a read.
    #[test]
    fn explain_of_a_write_is_a_write() {
        let prod = |policy: AiPolicy| {
            let mut p = on(ConnectorKind::Postgres, false, policy);
            p.env = EnvTag::Prod;
            p
        };
        for sql in [
            "EXPLAIN (ANALYZE) DELETE FROM t",
            "explain (analyze true, buffers) update t set a = 1",
            "explain analyze insert into t values (1)",
            "explain delete from t where id = 1",
        ] {
            assert!(matches!(review_sql(&prod(auto_read()), sql).decision, Decision::Deny(_)), "prod, auto-read: {sql}");
            assert!(matches!(review_sql(&prod(AiPolicy { allow_write: true, ..auto_read() }), sql).decision, Decision::Deny(_)), "prod: {sql}");
            assert!(matches!(review_sql(&on(ConnectorKind::Postgres, true, auto_read()), sql).decision, Decision::Deny(_)), "read-only: {sql}");
            assert!(matches!(review_sql(&on(ConnectorKind::Postgres, false, auto_read()), sql).decision, Decision::Deny(_)), "writes not allowed: {sql}");
            assert!(
                matches!(review_sql(&on(ConnectorKind::Postgres, false, AiPolicy { allow_write: true, ..auto_read() }), sql).decision, Decision::Ask(_)),
                "dev, writes allowed: asks: {sql}"
            );
        }
        assert_eq!(review_sql(&prod(auto_read()), "explain (analyze, buffers) select * from t").decision, Decision::Allow);
    }

    /// "Allow write statements" doesn't lift production's refusal or the
    /// function check: on Prod a call that could write needs the user, T-SQL
    /// written without separators is not a read, and where the AI may write
    /// such SQL asks instead of running.
    #[test]
    fn writes_allowed_keeps_prod_and_function_checks() {
        use ConnectorKind::*;
        let writer = AiPolicy { allow_write: true, ..auto_read() };
        let mut prod = on(Mssql, false, writer.clone());
        prod.env = EnvTag::Prod;
        for sql in ["SELECT 1 EXEC xp_cmdshell 'whoami'", "select 1; exec xp_cmdshell 'whoami'", "SELECT 1 WAITFOR DELAY '00:00:05'"] {
            assert!(matches!(review_sql(&prod, sql).decision, Decision::Deny(_) | Decision::Confirm(_)), "prod: {sql}: {:?}", review_sql(&prod, sql).decision);
            assert_ne!(review_sql(&on(Mssql, false, writer.clone()), sql).decision, Decision::Allow, "dev, writes allowed: {sql}");
        }
        assert!(matches!(review_sql(&prod, "select dbo.write_fn()").decision, Decision::Confirm(r) if r.contains("production")));
        let mut pg_prod = on(Postgres, false, writer);
        pg_prod.env = EnvTag::Prod;
        // A call that acts is a write: the AI may not modify production.
        assert!(matches!(review_sql(&pg_prod, "select dblink_exec('x', 'delete from t')").decision, Decision::Deny(r) if r.contains("production")));
        assert_eq!(review_sql(&pg_prod, "select count(*) from t").decision, Decision::Allow);
        // Classification: each statement by its own keyword; unparsed T-SQL with EXEC isn't a read.
        assert_eq!(databrain_connector_core::sql::classify("select 1; exec p", Mssql).kind, StatementKind::Dml);
        assert_eq!(databrain_connector_core::sql::classify("SELECT 1 EXEC xp_cmdshell 'whoami'", Mssql).kind, StatementKind::Unknown);
    }

    fn on(kind: ConnectorKind, read_only: bool, policy: AiPolicy) -> ConnectionProfile {
        let mut p = profile(EnvTag::Dev, policy);
        p.config.kind = kind;
        p.config.read_only = read_only;
        p
    }

    fn auto_read() -> AiPolicy {
        AiPolicy { run_query: RunQueryPolicy::AutoRead, ..Default::default() }
    }

    /// Every decision says which rule made it: a table of SQL × policy, one
    /// row per rule, allowed and refused. The decisions are the ones the
    /// other tests check; only the code is new.
    #[test]
    fn each_decision_reports_its_rule() {
        use ConnectorKind::*;
        let dev = |policy: AiPolicy| on(Postgres, false, policy);
        let writer = AiPolicy { allow_write: true, ..auto_read() };
        let mut prod = dev(writer.clone());
        prod.env = EnvTag::Prod;
        let rules = |read_allow: &[&str], read_deny: &[&str], write_allow: &[&str], write_deny: &[&str]| AiPolicy {
            read_allow: read_allow.iter().map(|s| s.to_string()).collect(),
            read_deny: read_deny.iter().map(|s| s.to_string()).collect(),
            write_allow: write_allow.iter().map(|s| s.to_string()).collect(),
            write_deny: write_deny.iter().map(|s| s.to_string()).collect(),
            ..writer.clone()
        };
        // Snowflake without a database: the catalog of `hr.pay` is unknown.
        let mut known = dev(rules(&[], &["public.hr_pay"], &[], &["public.audit"]));
        known.config.database = Some("app".into());
        let mut allow = dev(rules(&["public.orders"], &[], &["public.orders"], &[]));
        allow.config.database = Some("app".into());
        let funcs = |names: &[&str]| Rule::UnknownFunctions { names: names.iter().map(|s| s.to_string()).collect() };
        let denied = |table: &str, list| Rule::TableDenied { table: table.into(), list };
        let unknown = |cause, table: Option<&str>| Rule::TablesUnknown { cause, table: table.map(String::from) };
        let cases: Vec<(&str, ConnectionProfile, &str, &str, Rule)> = vec![
            ("read, auto-read", dev(auto_read()), "select 1", "allow", Rule::AutoRead),
            ("read, ask", dev(AiPolicy::default()), "select 1", "ask", Rule::AskRead),
            ("AI off", dev(AiPolicy { ai_enabled: false, ..auto_read() }), "select 1", "deny", Rule::AiOff),
            ("no SQL", dev(auto_read()), "-- nothing", "deny", Rule::NoSql),
            ("queries never", dev(AiPolicy { run_query: RunQueryPolicy::Never, ..auto_read() }), "select 1", "deny", Rule::RunQueryNever),
            ("write, writes off", dev(auto_read()), "delete from t where id = 1", "deny", Rule::WritesOff { kind: StatementKind::Dml }),
            ("write, read-only", on(Postgres, true, writer.clone()), "delete from t where id = 1", "deny", Rule::ReadOnly { keyword: "DELETE".into() }),
            ("session, read-only", on(Postgres, true, auto_read()), "begin read write", "deny", Rule::ReadOnly { keyword: "BEGIN".into() }),
            ("write, production", prod.clone(), "update t set a = 1 where id = 1", "deny", Rule::Production),
            ("write, asked", dev(writer.clone()), "update t set a = 1 where id = 1", "ask", Rule::AskWrite { missing_where: false }),
            ("write without WHERE, asked", dev(writer.clone()), "update t set a = 1", "ask", Rule::AskWrite { missing_where: true }),
            ("session, asked", dev(writer.clone()), "set search_path = sales", "ask", Rule::AskSession),
            ("unknown function, writes off", dev(auto_read()), "select mystery(id) from t", "confirm", funcs(&["mystery"])),
            ("unknown function, production", prod.clone(), "select mystery(id) from t", "confirm", funcs(&["mystery"])),
            ("unknown function, writes allowed", dev(writer.clone()), "select mystery(id) from t", "ask", funcs(&["mystery"])),
            ("read-only session stops it", on(Postgres, true, auto_read()), "select mystery(id) from t", "allow", Rule::AutoRead),
            ("read-only session can't stop it", on(Postgres, true, auto_read()), "select pg_read_file('postgresql.conf')", "confirm", funcs(&["pg_read_file"])),
            ("table rules, allowed read", known.clone(), "select * from public.orders", "allow", Rule::AutoRead),
            ("read deny list", known.clone(), "select * from hr_pay", "deny", denied("app.public.hr_pay", TableList::ReadDeny)),
            ("write deny list", known.clone(), "insert into public.audit values (1)", "deny", denied("app.public.audit", TableList::WriteDeny)),
            ("read allow list, on it", allow.clone(), "select * from orders", "allow", Rule::AutoRead),
            ("read allow list, not on it", allow.clone(), "select * from customers", "deny", denied("app.public.customers", TableList::ReadAllow)),
            ("write allow list, not on it", allow.clone(), "delete from customers where id = 1", "deny", denied("app.public.customers", TableList::WriteAllow)),
            ("write allow list, on it", allow.clone(), "delete from orders where id = 1", "ask", Rule::AskWrite { missing_where: false }),
            (
                "catalog unknown",
                on(Snowflake, false, rules(&[], &["db.hr.%"], &[], &[])),
                "select * from hr.pay",
                "deny",
                unknown(TablesUnknownCause::NotQualified, Some("hr.pay")),
            ),
            ("default changed", known.clone(), "set search_path = hr", "deny", unknown(TablesUnknownCause::DefaultChanged, None)),
            ("opaque statement", known.clone(), "copy public.orders to stdout", "deny", unknown(TablesUnknownCause::Opaque, None)),
            (
                "tables in text",
                known.clone(),
                "select query_to_xml('select * from hr.pay', true, false, '')",
                "deny",
                unknown(TablesUnknownCause::Hidden, None),
            ),
        ];
        for (what, p, sql, want, rule) in cases {
            let r = review_sql(&p, sql);
            let got = match r.decision {
                Decision::Allow => "allow",
                Decision::Ask(_) => "ask",
                Decision::Confirm(_) => "confirm",
                Decision::Deny(_) => "deny",
            };
            assert_eq!(got, want, "{what}: {sql}: {:?}", r.decision);
            assert_eq!(r.rule, rule, "{what}: {sql}: {:?}", r.decision);
        }
    }

    /// The rule is a code for the trace: snake case, tagged, nested for a part.
    #[test]
    fn rules_serialize_as_codes() {
        let part = Rule::Part { name: "o".into(), connection_id: "c1".into(), rule: Box::new(Rule::AskRead) };
        assert_eq!(serde_json::to_value(&part).unwrap(), serde_json::json!({"code": "part", "name": "o", "connection_id": "c1", "rule": {"code": "ask_read"}}));
        let denied = Rule::TableDenied { table: "app.hr.pay".into(), list: TableList::ReadDeny };
        assert_eq!(serde_json::to_value(&denied).unwrap(), serde_json::json!({"code": "table_denied", "table": "app.hr.pay", "list": "read_deny"}));
        assert_eq!(serde_json::to_value(Rule::WritesOff { kind: StatementKind::Dml }).unwrap(), serde_json::json!({"code": "writes_off", "kind": "dml"}));
        let refused = Rule::CombinedRefused { part: Some("c".into()), why: CombinedWhy::MustRead };
        assert_eq!(serde_json::to_value(&refused).unwrap(), serde_json::json!({"code": "combined_refused", "part": "c", "why": "must_read"}));
        let output = Rule::Output { handle: "r2".into(), rule: Box::new(Rule::RowsNotShared { connection_id: "c2".into() }) };
        assert_eq!(
            serde_json::to_value(&output).unwrap(),
            serde_json::json!({"code": "output", "handle": "r2", "rule": {"code": "rows_not_shared", "connection_id": "c2"}})
        );
    }

    /// `SELECT dbo.write_fn()` parses as a read; where the server has no
    /// read-only session mode the function can still write.
    #[test]
    fn confirms_functions_that_could_write() {
        use ConnectorKind::*;
        let calls = [
            (Mssql, "select dbo.write_fn()", "dbo.write_fn"),
            (Snowflake, "select db.sch.write_fn(1)", "db.sch.write_fn"),
            (Databricks, "select main.default.write_fn(id) from t", "main.default.write_fn"),
            (Bigquery, "select ds.write_fn()", "ds.write_fn"),
            (Oracle, "select pkg.write_fn() from dual", "pkg.write_fn"),
        ];
        for (kind, sql, f) in calls {
            // The default posture (not read-only, allow_write off), even with automatic reads.
            for p in [on(kind, false, AiPolicy::default()), on(kind, false, auto_read()), on(kind, true, auto_read())] {
                match review_sql(&p, sql).decision {
                    Decision::Confirm(r) => assert!(r.contains(f) && r.contains("could write"), "{kind:?}: {r}"),
                    d => panic!("{kind:?} read_only={} {sql}: {d:?}", p.config.read_only),
                }
            }
            // Built-ins only: an ordinary read.
            assert_eq!(review_sql(&on(kind, false, auto_read()), "select count(*), lower(name) from t").decision, Decision::Allow, "{kind:?}");
            // The AI may write here: writes always ask, so a call that could write asks too.
            let writer = on(kind, false, AiPolicy { allow_write: true, ..auto_read() });
            assert!(matches!(review_sql(&writer, sql).decision, Decision::Ask(r) if r.contains(f)), "{kind:?}");
        }
        // A table function counts too; each function is named once.
        match review_sql(&on(Mssql, false, auto_read()), "select * from dbo.tvf(1) a join dbo.tvf(2) b on 1=1").decision {
            Decision::Confirm(r) => assert_eq!(r.matches("dbo.tvf").count(), 1, "{r}"),
            d => panic!("{d:?}"),
        }
        // SQL that can't be parsed: assume the worst.
        assert!(matches!(review_sql(&on(Mssql, false, auto_read()), "select dbo.f( from").decision, Decision::Confirm(_) | Decision::Deny(_)));
        // A read-only session on the server stops writes in functions.
        assert_eq!(review_sql(&on(Postgres, true, auto_read()), "select public.write_fn()").decision, Decision::Allow);
    }

    /// Engines with a read-only session mode: it only protects connections
    /// set to read-only. Elsewhere a function call needs the user while the
    /// AI may not write; some functions act outside the mode and always do.
    #[test]
    fn functions_on_engines_with_a_read_only_mode() {
        use ConnectorKind::*;
        for kind in [Postgres, Mysql, Sqlite, Duckdb, Clickhouse] {
            for p in [on(kind, false, AiPolicy::default()), on(kind, false, auto_read())] {
                let sql = "select public.write_fn()";
                match review_sql(&p, sql).decision {
                    Decision::Confirm(r) => assert!(r.contains("could write") && r.contains("isn't read-only"), "{kind:?} {sql}: {r}"),
                    d => panic!("{kind:?} not read-only, writes off: {sql}: {d:?}"),
                }
                // Built-ins known to act are writes, refused while the AI may not write.
                for sql in ["select dblink_exec('dbname=x', 'delete from t')", "select set_config('search_path', 'hr', false)"] {
                    match review_sql(&p, sql).decision {
                        Decision::Deny(r) => assert!(r.contains("not allowed for the AI"), "{kind:?} {sql}: {r}"),
                        d => panic!("{kind:?} not read-only, writes off: {sql}: {d:?}"),
                    }
                }
            }
        }
        // A read-only Postgres session: ordinary functions are stopped by it…
        assert_eq!(review_sql(&on(Postgres, true, auto_read()), "select public.write_fn()").decision, Decision::Allow);
        // …but these act outside it: refused, like any write on a read-only connection.
        for sql in [
            "select dblink_exec('dbname=x', 'delete from t')",
            "select public.dblink('x', 'select 1')",
            "select set_config('search_path', 'hr', false)",
            "select pg_terminate_backend(42)",
        ] {
            match review_sql(&on(Postgres, true, auto_read()), sql).decision {
                Decision::Deny(r) => assert!(r.contains("read-only"), "{sql}: {r}"),
                d => panic!("read-only {sql}: {d:?}"),
            }
        }
        // Reading server files is still a read, but outside the read-only session: the user decides.
        match review_sql(&on(Postgres, true, auto_read()), "select pg_read_file('postgresql.conf')").decision {
            Decision::Confirm(r) => assert!(r.contains("outside") && r.contains("read-only session"), "{r}"),
            d => panic!("read-only pg_read_file: {d:?}"),
        }
        // The AI may write here: writes always ask, so a call that could write asks.
        assert!(matches!(
            review_sql(&on(Postgres, false, AiPolicy { allow_write: true, ..auto_read() }), "select public.write_fn()").decision,
            Decision::Ask(_)
        ));
        assert_eq!(review_sql(&on(Postgres, false, auto_read()), "select count(*), lower(name) from t").decision, Decision::Allow);
        // An operator made with CREATE OPERATOR calls a function: like one, where the AI may not write.
        match review_sql(&on(Postgres, false, auto_read()), "select 1 ### 2").decision {
            Decision::Confirm(r) => assert!(r.contains("operator ###"), "{r}"),
            d => panic!("custom operator: {d:?}"),
        }
        for sql in [
            "select a + b, a || b, j ->> 'k', a @> b from t",
            "select 1 +++ 2",
            "select a from t where a ~<~ 'm' and a ~>=~ 'b'",
            "select r *= s, r *<> s from t",
            "select a operator(pg_catalog.~~) 'x%' from t",
            "select 7 // 2 from t",
        ] {
            assert_eq!(review_sql(&on(Postgres, false, auto_read()), sql).decision, Decision::Allow, "{sql}");
        }
        // Extensions' operators (pgvector, pg_trgm) call their functions: asked where the AI may not write.
        for sql in ["select id from items order by embedding <=> '[1,2]' limit 5", "select a <#> b from t", "select name from t where name <% 'jon'"] {
            assert!(matches!(review_sql(&on(Postgres, false, auto_read()), sql).decision, Decision::Confirm(_)), "{sql}");
            assert_eq!(review_sql(&on(Postgres, true, auto_read()), sql).decision, Decision::Allow, "read-only session: {sql}");
        }
        assert_eq!(review_sql(&on(Postgres, true, auto_read()), "select 1 ### 2").decision, Decision::Allow, "stopped by the read-only session");
        // Functions that read a table named in text: refused while table
        // rules are set, even in a read-only session that lets other calls run.
        let mut ruled = on(Postgres, true, auto_read());
        ruled.ai_policy.read_deny = vec!["%.hr.%".into()];
        for sql in [
            "select table_to_xml('hr.pay', true, false, '')",
            "select query_to_xml('select * from hr.pay', true, false, '')",
            "select query_to_xml_and_xmlschema('select 1', true, false, '')",
            "select cursor_to_xml('c', 10, true, false, '')",
            "select table_to_xmlschema('hr.pay', true, false, '')",
            "select * from ts_stat('select tsv from hr.notes')",
        ] {
            assert!(
                matches!(review_sql(&ruled, sql).decision, Decision::Deny(ref r) if r.contains("can't be checked")),
                "{sql}: {:?}",
                review_sql(&ruled, sql).decision
            );
            assert_eq!(review_sql(&on(Postgres, true, auto_read()), sql).decision, Decision::Allow, "no rules: a read in a read-only session: {sql}");
        }
        assert_eq!(review_sql(&ruled, "select * from sales.orders").decision, Decision::Allow);
        // Reading the server's files is outside the read-only session on every engine that has one.
        for (kind, sql) in [
            (Mysql, "select load_file('/etc/passwd')"),
            (Mysql, "select length(LOAD_FILE('/var/lib/mysql-files/x'))"),
            (Postgres, "select pg_stat_file('postgresql.conf')"),
            (Postgres, "select * from pg_ls_logdir()"),
            (Postgres, "select * from pg_ls_waldir()"),
            (Postgres, "select pg_current_logfile()"),
            (Postgres, "select pg_read_file(pg_current_logfile('csvlog'))"),
        ] {
            match review_sql(&on(kind, true, auto_read()), sql).decision {
                Decision::Confirm(r) => assert!(r.contains("outside"), "{kind:?} {sql}: {r}"),
                d => panic!("{kind:?} read-only {sql}: {d:?}"),
            }
        }
        assert_eq!(review_sql(&on(Mysql, true, auto_read()), "select lower(name), length(name) from t").decision, Decision::Allow);
        assert_eq!(review_sql(&on(Postgres, true, auto_read()), "select current_setting('log_directory'), now()").decision, Decision::Allow);
        // Engines without a read-only session: any such call needs the user or is refused.
        for (kind, sql) in [
            (Mssql, "select * from openrowset(bulk 'C:\\x.txt', single_clob) as f"),
            (Mssql, "select * from opendatasource('SQLNCLI', 'Data Source=x').db.dbo.t"),
            (Oracle, "select utl_file.fopen('DIR', 'x', 'r') from dual"),
            (Oracle, "select dbms_lob.getlength(bfilename('DIR', 'x')) from dual"),
        ] {
            assert!(matches!(review_sql(&on(kind, true, auto_read()), sql).decision, Decision::Deny(_) | Decision::Confirm(_)), "{kind:?} {sql}");
        }
        // Advisory locks hold a lock past the statement: not reads, refused on a read-only connection.
        for (kind, sql) in [
            (Postgres, "select pg_advisory_lock(1)"),
            (Postgres, "select pg_try_advisory_xact_lock(1)"),
            (Mysql, "select get_lock('x', 10)"),
            (Mysql, "select release_lock('x')"),
        ] {
            assert!(matches!(review_sql(&on(kind, true, auto_read()), sql).decision, Decision::Deny(_)), "{kind:?} {sql}");
        }
    }

    /// Redshift's read-only session isn't known to be enforced (it rests on
    /// a deprecated SET): a function call on a read-only Redshift connection
    /// asks, as on engines without the mode; plain Postgres still trusts it.
    #[test]
    fn redshift_read_only_does_not_vouch_for_functions() {
        let mut rs = on(ConnectorKind::Postgres, true, auto_read());
        rs.config.options.insert("flavor".into(), "redshift".into());
        assert!(!rs.config.server_read_only() && on(ConnectorKind::Postgres, true, auto_read()).config.server_read_only());
        match review_sql(&rs, "select public.write_fn()").decision {
            Decision::Confirm(r) => assert!(r.contains("Amazon Redshift has no read-only mode") && r.contains("public.write_fn"), "{r}"),
            d => panic!("{d:?}"),
        }
        // By host too.
        let mut by_host = on(ConnectorKind::Postgres, true, auto_read());
        by_host.config.host = Some("wh.abc123.eu-west-1.redshift.amazonaws.com".into());
        assert!(matches!(review_sql(&by_host, "select public.write_fn()").decision, Decision::Confirm(_)));
        // Ordinary reads still pass, and plain Postgres is unchanged.
        assert_eq!(review_sql(&rs, "select count(*), lower(name) from t").decision, Decision::Allow);
        assert_eq!(review_sql(&on(ConnectorKind::Postgres, true, auto_read()), "select public.write_fn()").decision, Decision::Allow);
    }

    #[test]
    fn read_only_connections() {
        use ConnectorKind::*;
        let ro = on(Postgres, true, AiPolicy { allow_write: true, ..auto_read() });
        for sql in [
            "delete from t where id = 1",
            "create table x (a int)",
            "set default_transaction_read_only = off",
            "begin read write",
            "commit",
            "select 1; update t set a = 1",
        ] {
            assert!(matches!(review_sql(&ro, sql).decision, Decision::Deny(_)), "{sql}");
        }
        assert_eq!(review_sql(&ro, "select * from t").decision, Decision::Allow);
        // Harmless settings are not refused (the user approves session changes).
        for sql in ["set search_path = sales", "set statement_timeout = 1000"] {
            assert!(matches!(review_sql(&ro, sql).decision, Decision::Ask(_)), "{sql}");
        }
        let sf = on(Snowflake, true, auto_read());
        assert!(matches!(review_sql(&sf, "use role accountadmin").decision, Decision::Deny(_)), "another role may write");
        assert!(!matches!(review_sql(&sf, "use warehouse wh").decision, Decision::Deny(_)));
        assert!(matches!(review_sql(&on(Mysql, true, auto_read()), "set session transaction read write").decision, Decision::Deny(_)));
        assert!(matches!(review_sql(&on(Duckdb, true, auto_read()), "attach 'x.db' as x").decision, Decision::Deny(_)));
        // Loads into a connection.
        assert!(write_denied(&ro).is_some_and(|r| r.contains("read-only")));
        assert!(write_denied(&on(Postgres, false, AiPolicy::default())).is_some_and(|r| r.contains("not allowed")));
        let mut prod = on(Postgres, false, AiPolicy { allow_write: true, ..Default::default() });
        assert_eq!(write_denied(&prod), None);
        prod.env = EnvTag::Prod;
        assert!(write_denied(&prod).is_some_and(|r| r.contains("production")));
        assert!(write_denied(&on(Postgres, false, AiPolicy { allow_write: true, ai_enabled: false, ..Default::default() })).is_some());
    }

    #[test]
    fn caps_rows() {
        use ConnectorKind::*;
        assert_eq!(cap_rows(Postgres, "select * from t;", 50), "select * from t\nLIMIT 50");
        assert_eq!(cap_rows(Postgres, "select * from t limit 5", 50), "select * from t limit 5");
        assert_eq!(cap_rows(Postgres, "show tables", 10), "show tables");
        // The order is kept, a WITH and a trailing comment too.
        assert_eq!(cap_rows(Duckdb, "select * from t order by 2 desc", 10), "select * from t order by 2 desc\nLIMIT 10");
        assert_eq!(cap_rows(Postgres, "with x as (select 1 a) select a from x -- all", 10), "with x as (select 1 a) select a from x -- all\nLIMIT 10");
        assert_eq!(cap_rows(Mysql, "select a.id, b.id, count(*) from a join b on a.id = b.id group by 1, 2", 10).matches("select").count(), 1, "no subquery");
        // Left as written (the engine's row limit caps the fetch): several
        // statements, clauses a LIMIT can't follow, engines without LIMIT.
        for (kind, sql) in [
            (Postgres, "select 1; select 2"),
            (Postgres, "select * from t for update"),
            (Postgres, "select * from t offset 5"),
            (Postgres, "select * from t fetch first 5 rows only"),
            (Clickhouse, "select * from t format JSON"),
            (Mssql, "select count(*) from t"),
            (Mssql, "with x as (select 1 a) select a from x"),
            (Oracle, "select a.id, b.id from a join b on a.id = b.id"),
            (Mongodb, "db.t.find({})"),
        ] {
            assert_eq!(cap_rows(kind, sql, 10), sql, "{kind:?}");
        }
    }

    #[test]
    fn providers_a_connection_allows() {
        let any = AiPolicy::default();
        assert!(provider_allowed(&any, Some("p1")) && provider_allowed(&any, None));
        let only = AiPolicy { allowed_providers: vec!["local".into()], ..Default::default() };
        assert!(provider_allowed(&only, Some("local")));
        assert!(!provider_allowed(&only, Some("cloud")), "another provider is refused");
        assert!(provider_allowed(&only, None), "MCP has no DataBrain provider: mcp_enabled decides there");
    }

    #[test]
    fn pii() {
        let p = AiPolicy { pii_columns: vec!["users.email".into(), "ssn".into()], ..Default::default() };
        assert!(is_pii(&p, Some("public.users"), "EMAIL"));
        assert!(!is_pii(&p, Some("orders"), "email"));
        assert!(is_pii(&p, None, "ssn"));
    }

    #[test]
    fn columns_of_an_unknown_table_are_masked_by_name() {
        let p = AiPolicy { pii_columns: vec!["users.email".into(), "crm.public.leads.phone".into(), "ssn".into()], ..Default::default() };
        let cols: Vec<String> = ["id", "Email", "\"phone\"", "ssn", "name", "emails"].iter().map(|c| c.to_string()).collect();
        assert_eq!(masked_by_name(&p, &cols), [false, true, true, true, false, false]);
        // With the table unknown, `is_pii` alone leaves a rule with a table unmatched.
        assert!(!is_pii(&p, None, "email"));
        assert_eq!(masked_by_name(&AiPolicy::default(), &cols), [false; 6], "no rules: nothing masked");
    }

    #[test]
    fn pii_rules_with_a_schema_match_unqualified_sql() {
        let p = AiPolicy { pii_columns: vec!["public.users.email".into(), "crm.public.leads.phone".into()], ..Default::default() };
        // Unqualified or partly qualified: may be the rule's table, so masked.
        assert!(is_pii(&p, Some("users"), "email"));
        assert!(is_pii(&p, Some("public.users"), "email"));
        assert!(is_pii(&p, Some("\"Public\".\"Users\""), "EMAIL"));
        assert!(is_pii(&p, Some("leads"), "phone"));
        assert!(is_pii(&p, Some("public.leads"), "phone"));
        assert!(is_pii(&p, Some("crm.public.leads"), "phone"));
        // Another schema or table: not that rule's table.
        assert!(!is_pii(&p, Some("sales.users"), "email"));
        assert!(!is_pii(&p, Some("other.public.leads"), "phone"));
        assert!(!is_pii(&p, Some("superusers"), "email"));
        assert!(!is_pii(&p, None, "email"));
        // A table-less rule still matches anywhere.
        let any = AiPolicy { pii_columns: vec!["ssn".into(), "users.email".into()], ..Default::default() };
        assert!(is_pii(&any, Some("x.y.z"), "SSN") && is_pii(&any, Some("crm.public.users"), "email"));
    }
}
