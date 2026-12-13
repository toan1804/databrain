//! Per-table access rules for the AI (`AiPolicy::read_allow` / `read_deny` /
//! `write_allow` / `write_deny`): which tables its SQL may read and change.
//!
//! Patterns are SQL LIKE patterns (`%` any text, `_` one character; `*` and
//! `?` work too), case-insensitive, quotes around them ignored. A table
//! matches when the pattern matches its full name (`catalog.schema.table`)
//! or a shorter form (`schema.table`, `table`). Unqualified names in SQL are
//! completed with the connection's default database and schema. Deny wins.
//!
//! Fail-closed: with rules set, SQL whose tables can't be told (unparsed,
//! procedure calls, other query languages), or that changes the default
//! schema (`USE`, `SET search_path`), is refused.

use databrain_connector_core::ConnectorKind;
use databrain_connector_core::sql::ParsedStatement;
use databrain_connector_core::tables::{TableName, TableRefs, table_refs};
use databrain_workspace::{AiPolicy, ConnectionProfile};

use crate::policy::{Rule, TableList, TablesUnknownCause};

/// Whether any table rule is set.
pub fn has_rules(p: &AiPolicy) -> bool {
    [&p.read_allow, &p.read_deny, &p.write_allow, &p.write_deny].iter().any(|l| l.iter().any(|x| !clean(x).is_empty()))
}

fn has_list(l: &[String]) -> bool {
    l.iter().any(|x| !clean(x).is_empty())
}

/// A pattern without surrounding quotes and spaces, lowercased.
fn clean(p: &str) -> String {
    p.trim().trim_matches(|c| c == '\'' || c == '"' || c == '`').trim().to_ascii_lowercase()
}

/// Split a user-typed list (`'a%', 'b%'` or one per line) into patterns.
pub fn parse_patterns(text: &str) -> Vec<String> {
    text.split([',', '\n', ';']).map(clean).filter(|p| !p.is_empty()).collect()
}

/// SQL LIKE (`%`, `_`, also `*`, `?`), case-insensitive.
pub fn like(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '_' || p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && (p[pi] == '%' || p[pi] == '*') {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && (p[pi] == '%' || p[pi] == '*') {
        pi += 1;
    }
    pi == p.len()
}

/// Whether `schema` (`sales`, `db.sales`) is (the tail of) the connection's
/// `defaults`: where an unqualified name is looked up.
pub fn is_default_schema(defaults: &[Option<String>], schema: &str) -> bool {
    let parts: Vec<&str> = schema.split('.').collect();
    if parts.len() > defaults.len() {
        return false;
    }
    let tail = &defaults[defaults.len() - parts.len()..];
    parts.iter().zip(tail).all(|(p, d)| d.as_deref().is_some_and(|d| d.eq_ignore_ascii_case(p)))
}

/// What the server said an unqualified name resolves to, per connection id
/// ([`learn_defaults`]).
static LEARNED: std::sync::LazyLock<parking_lot::RwLock<std::collections::HashMap<String, Learned>>> = std::sync::LazyLock::new(Default::default);

#[derive(Debug, Clone)]
struct Learned {
    /// Outermost first; `None` keeps the usual default of that level.
    levels: Vec<Option<String>>,
    /// The schema an unqualified name ends up in can't be told (several
    /// searched, or the server couldn't be asked).
    ambiguous: bool,
}

/// Ask the server where an unqualified name resolves on this connection
/// (its current database and schema) and use that for the table rules from
/// now on, instead of the engine's usual default (`public`, `dbo`, the
/// user): a role with another `search_path` or default schema would
/// otherwise have `orders` checked as `public.orders` while it reads
/// `hr.orders`. Only asked when the connection has table rules.
///
/// Fail-closed: when the name may resolve in more than one schema (a
/// `search_path` of several, a SQL Server schema other than `dbo`), or the
/// server can't be asked, the schema of an unqualified name counts as
/// unknown, so rules that depend on it refuse the name.
pub async fn learn_defaults(engine: &databrain_query_engine::QueryEngine, profile: &ConnectionProfile) {
    if !has_rules(&profile.ai_policy) {
        return;
    }
    match engine.default_namespace(&profile.id).await {
        Ok(Some(ns)) => remember(&profile.id, Learned { levels: ns.levels, ambiguous: ns.ambiguous }),
        Ok(None) => {}
        Err(_) => remember(&profile.id, Learned { levels: vec![], ambiguous: true }),
    }
}

#[cfg(test)]
pub(crate) fn remember_defaults(connection_id: &str, namespace: Vec<Option<String>>) {
    remember(connection_id, Learned { levels: namespace, ambiguous: false });
}

fn remember(connection_id: &str, learned: Learned) {
    LEARNED.write().insert(connection_id.to_string(), learned);
}

/// Levels of names on this engine (table included) and the defaults that
/// complete an unqualified name, outermost first (`None` = not known):
/// what the server said ([`learn_defaults`]), else the engine's usual ones.
pub fn defaults(profile: &ConnectionProfile) -> Vec<Option<String>> {
    let usual = usual_defaults(profile);
    let Some(learned) = LEARNED.read().get(&profile.id).cloned() else { return usual };
    let mut d = if learned.levels.len() == usual.len() { learned.levels.into_iter().zip(usual).map(|(l, u)| l.or(u)).collect() } else { usual };
    if learned.ambiguous
        && let Some(schema) = d.last_mut()
    {
        *schema = None;
    }
    d
}

fn usual_defaults(profile: &ConnectionProfile) -> Vec<Option<String>> {
    let c = &profile.config;
    let opt = |k: &str| c.opt(k).map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    let db = c.database.clone().filter(|d| !d.trim().is_empty());
    match c.kind {
        ConnectorKind::Postgres => vec![db.or(Some("postgres".into())), Some("public".into())],
        ConnectorKind::Mssql => vec![db.or(Some("master".into())), Some("dbo".into())],
        ConnectorKind::Snowflake => vec![db, opt("schema").or(Some("PUBLIC".into()))],
        ConnectorKind::Databricks => vec![opt("catalog"), opt("schema").or(Some("default".into()))],
        ConnectorKind::Bigquery => vec![opt("project"), opt("dataset")],
        ConnectorKind::Duckdb => {
            let file = c.file_path.as_deref().map(str::trim).filter(|f| !f.is_empty() && *f != ":memory:");
            let cat = file.and_then(|f| std::path::Path::new(f).file_stem().map(|s| s.to_string_lossy().to_string())).unwrap_or_else(|| "memory".into());
            vec![Some(cat), Some("main".into())]
        }
        ConnectorKind::Mysql => vec![db],
        ConnectorKind::Clickhouse => vec![db.or(Some("default".into()))],
        ConnectorKind::Oracle => vec![profile.config.auth.user().map(|u| u.to_ascii_uppercase())],
        ConnectorKind::Sqlite => vec![Some("main".into())],
        ConnectorKind::Mongodb => vec![db],
        _ => vec![],
    }
}

/// The table's full name as far as it is known, and whether leading parts
/// (catalog or schema) stayed unknown.
fn qualify(profile: &ConnectionProfile, name: &TableName) -> (Vec<String>, bool) {
    let d = defaults(profile);
    let levels = d.len() + 1;
    if name.len() >= levels {
        return (name.clone(), false);
    }
    let need = levels - name.len();
    let mut full = Vec::new();
    let mut unknown = false;
    for v in d.iter().take(need) {
        match v {
            Some(v) if !unknown => full.push(v.clone()),
            Some(_) => {}
            None => {
                // Parts after an unknown one can't be placed either.
                unknown = true;
                full.clear();
            }
        }
    }
    full.extend(name.iter().cloned());
    (full, unknown)
}

#[derive(Debug, PartialEq, Eq)]
enum Match {
    Yes,
    No,
    /// A pattern names more levels than the known name has.
    Unknown,
}

fn matches_any(patterns: &[String], full: &[String], unknown: bool) -> Match {
    let forms: Vec<String> = (0..full.len()).map(|i| full[i..].join(".")).collect();
    let mut undecided = false;
    for p in patterns.iter().map(|p| clean(p)).filter(|p| !p.is_empty()) {
        if forms.iter().any(|f| like(&p, f)) {
            return Match::Yes;
        }
        // `cat.sch.%` (or a `%` that could cover the catalog) against a name
        // whose catalog is unknown: can't say.
        if unknown && (p.matches('.').count() + 1 > full.len() || p.contains(['%', '*'])) {
            undecided = true;
        }
    }
    if undecided { Match::Unknown } else { Match::No }
}

/// A table access refusal: why (for the model) and the rule (for the trace).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub rule: Rule,
    pub reason: String,
}

impl From<Refusal> for String {
    fn from(r: Refusal) -> String {
        r.reason
    }
}

/// May the AI read (or write) this table? `Err` says why not.
fn allowed(profile: &ConnectionProfile, name: &TableName, write: bool) -> Result<(), Refusal> {
    let p = &profile.ai_policy;
    let (allow, deny, what) = if write { (&p.write_allow, &p.write_deny, "write") } else { (&p.read_allow, &p.read_deny, "read") };
    let (deny_list, allow_list) = if write { (TableList::WriteDeny, TableList::WriteAllow) } else { (TableList::ReadDeny, TableList::ReadAllow) };
    let (full, unknown) = qualify(profile, name);
    let shown = full.join(".");
    let hint = "write the table's full name (catalog.schema.table): the access rules can't tell which catalog or schema it is in";
    let unqualified = |shown: &str| Refusal {
        rule: Rule::TablesUnknown { cause: TablesUnknownCause::NotQualified, table: Some(shown.to_string()) },
        reason: format!("{shown}: {hint}"),
    };
    let denied = |list: TableList, reason: String| Refusal { rule: Rule::TableDenied { table: shown.clone(), list }, reason };
    match matches_any(deny, &full, unknown) {
        Match::Yes => return Err(denied(deny_list, format!("the AI may not {what} {shown} on this connection (it matches the {what} deny list)"))),
        Match::Unknown => return Err(unqualified(&shown)),
        Match::No => {}
    }
    if has_list(allow) {
        match matches_any(allow, &full, unknown) {
            Match::Yes => {}
            Match::Unknown => return Err(unqualified(&shown)),
            Match::No => {
                return Err(denied(allow_list, format!("the AI may only {what} tables matching {} on this connection; {shown} doesn't match", list(allow))));
            }
        }
    }
    Ok(())
}

fn list(l: &[String]) -> String {
    l.iter().map(|p| clean(p)).filter(|p| !p.is_empty()).map(|p| format!("'{p}'")).collect::<Vec<_>>().join(", ")
}

/// Check the tables `sql` reads and writes against the connection's rules.
/// `Ok` when no rules are set.
pub fn check_sql(profile: &ConnectionProfile, sql: &str) -> Result<(), String> {
    check_sql_rule(profile, sql).map_err(String::from)
}

/// [`check_sql`], with the rule that refused.
pub fn check_sql_rule(profile: &ConnectionProfile, sql: &str) -> Result<(), Refusal> {
    if !has_rules(&profile.ai_policy) {
        return Ok(());
    }
    check_refs(profile, table_refs(sql, profile.config.kind))
}

/// [`check_sql`] for a script already read ([`parse_script`](databrain_connector_core::sql::parse_script)),
/// with the rule that refused.
pub fn check_parsed(profile: &ConnectionProfile, sql: &str, pieces: &[ParsedStatement]) -> Result<(), Refusal> {
    if !has_rules(&profile.ai_policy) {
        return Ok(());
    }
    // Other query languages read the script whole (MongoDB `$lookup`).
    if !profile.config.kind.traits().language.is_sql() {
        return check_sql_rule(profile, sql);
    }
    let mut r = TableRefs::default();
    for p in pieces {
        databrain_connector_core::tables::merge(&mut r, p.table_refs());
    }
    check_refs(profile, r)
}

fn check_refs(profile: &ConnectionProfile, r: TableRefs) -> Result<(), Refusal> {
    let unknown = |cause, reason: String| Refusal { rule: Rule::TablesUnknown { cause, table: None }, reason };
    if r.changes_default {
        return Err(unknown(
            TablesUnknownCause::DefaultChanged,
            "changing the default database or schema (USE, SET search_path…) isn't allowed while table access rules are set; qualify the table names instead"
                .into(),
        ));
    }
    if r.hidden {
        let what = r.opaque.iter().filter(|k| k.ends_with("()") || matches!(k.as_str(), "IDENTIFIER" | "TABLE ONLY")).cloned().collect::<Vec<_>>().join(", ");
        return Err(unknown(
            TablesUnknownCause::Hidden,
            format!(
                "table access rules are set on this connection, and the tables this query reads through {what} can't be checked (they are named in text, at run time, or in another query's results); name the tables in the query instead"
            ),
        ));
    }
    if let Some(k) = r.opaque.first() {
        return Err(unknown(
            TablesUnknownCause::Opaque,
            format!(
                "table access rules are set on this connection, and the tables a {k} statement uses can't be checked; use plain SELECT/INSERT/UPDATE/DELETE statements that name their tables"
            ),
        ));
    }
    for t in &r.reads {
        allowed(profile, t, false)?;
    }
    for t in &r.writes {
        allowed(profile, t, true)?;
    }
    Ok(())
}

/// Check one table the AI would write (a job's load target, `schema.table`).
pub fn check_write_table(profile: &ConnectionProfile, table: &str) -> Result<(), String> {
    if !has_rules(&profile.ai_policy) {
        return Ok(());
    }
    let name: TableName =
        table.split('.').map(|p| p.trim().trim_matches(|c| c == '"' || c == '`' || c == '[' || c == ']').to_string()).filter(|p| !p.is_empty()).collect();
    allowed(profile, &name, true).map_err(String::from)
}

/// Check one table the AI would read by name (`catalog.schema.table`).
pub fn check_read_table(profile: &ConnectionProfile, table: &str) -> Result<(), String> {
    read_table_refusal(profile, table).map_err(String::from)
}

/// [`check_read_table`], with the rule that refused.
pub fn read_table_refusal(profile: &ConnectionProfile, table: &str) -> Result<(), Refusal> {
    if !has_rules(&profile.ai_policy) {
        return Ok(());
    }
    let name: TableName = table.split('.').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect();
    allowed(profile, &name, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use databrain_auth::AuthMethod;
    use databrain_connector_core::ConnectionConfig;
    use databrain_workspace::EnvTag;

    fn profile(kind: ConnectorKind, db: Option<&str>, policy: AiPolicy) -> ConnectionProfile {
        let mut config = ConnectionConfig::new(kind, AuthMethod::Password { user: "app".into() });
        config.database = db.map(String::from);
        ConnectionProfile {
            id: "c".into(),
            name: "c".into(),
            config,
            color: None,
            env: EnvTag::Dev,
            folder_id: None,
            has_secret: false,
            ai_policy: policy,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn like_patterns() {
        assert!(like("catalog_read%", "catalog_read_x.s.t"));
        assert!(like("%schema_can_read%", "c.my_schema_can_read.t"));
        assert!(like("sales._rders", "SALES.orders"));
        assert!(like("*.public.*", "db.public.t"));
        assert!(!like("cannot_read%", "can_read.t"));
        assert!(!like("a_c", "abbc"));
        assert_eq!(parse_patterns("'catalog_read%', '%schema_can_read%'\n  other "), ["catalog_read%", "%schema_can_read%", "other"]);
    }

    #[test]
    fn read_rules() {
        let pol =
            AiPolicy { read_allow: parse_patterns("'catalog_read%', '%schema_can_read%'"), read_deny: parse_patterns("'%secret%'"), ..Default::default() };
        let p = profile(ConnectorKind::Databricks, None, pol.clone());
        assert!(check_sql(&p, "select * from catalog_read_1.sales.orders").is_ok());
        assert!(check_sql(&p, "select * from other.my_schema_can_read.t").is_ok());
        let e = check_sql(&p, "select * from other.sales.orders").unwrap_err();
        assert!(e.contains("only read tables matching") && e.contains("other.sales.orders"), "{e}");
        // Deny wins over allow, also in a subquery or a join.
        assert!(
            check_sql(&p, "select * from catalog_read_1.sales.orders where id in (select id from catalog_read_1.hr.secret_pay)").unwrap_err().contains("deny")
        );
        // Writes are checked against the write rules (none here), reads still apply.
        assert!(check_sql(&p, "insert into anywhere.s.t select * from catalog_read_1.s.x").is_ok());
        assert!(check_sql(&p, "insert into anywhere.s.t select * from nope.s.x").is_err());
        // Unqualified name with an unknown catalog (no default catalog set): a
        // catalog-level pattern can't decide it.
        assert!(check_sql(&p, "select * from sales.orders").unwrap_err().contains("full name"));
        // With a default catalog, unqualified names are completed.
        let mut with_cat = p.clone();
        with_cat.config.options.insert("catalog".into(), "catalog_read_main".into());
        assert!(check_sql(&with_cat, "select * from orders").is_ok());
        assert!(check_sql(&p, "use catalog other").unwrap_err().contains("default database"));
        assert!(check_sql(&p, "call x()").unwrap_err().contains("can't be checked"));
        // No rules: anything goes (other checks still apply elsewhere).
        assert!(check_sql(&profile(ConnectorKind::Postgres, None, AiPolicy::default()), "call x()").is_ok());
    }

    /// The schema the server says is current replaces the engine's usual
    /// one: a role whose search_path starts with `hr` reads `hr.pay` when
    /// it writes `pay`.
    #[test]
    fn unqualified_names_follow_the_servers_current_schema() {
        let pol = AiPolicy { read_deny: parse_patterns("%.hr.%"), ..Default::default() };
        let mut p = profile(ConnectorKind::Postgres, Some("app"), pol);
        p.id = "learned-defaults-test".into();
        assert!(check_sql(&p, "select * from pay").is_ok(), "app.public.pay by the usual default");
        remember_defaults(&p.id, vec![Some("app".into()), Some("hr".into())]);
        assert!(check_sql(&p, "select * from pay").unwrap_err().contains("app.hr.pay"));
        assert!(check_sql(&p, "select * from public.pay").is_ok(), "a qualified name is what it says");
        // What the server didn't say keeps the usual default; another connection is not affected.
        remember_defaults(&p.id, vec![None, None]);
        assert!(check_sql(&p, "select * from pay").is_ok());
        let mut other = p.clone();
        other.id = "learned-defaults-other".into();
        remember_defaults(&p.id, vec![Some("app".into()), Some("hr".into())]);
        assert!(check_sql(&other, "select * from pay").is_ok());
    }

    /// A name that may resolve in more than one schema (a search_path of
    /// several, a SQL Server schema other than `dbo`), or whose schema the
    /// server couldn't say, is refused by rules that depend on its schema;
    /// a name with its schema, and rules that don't name one, still work.
    #[test]
    fn ambiguous_or_unlearned_schemas_refuse_unqualified_names() {
        // search_path = hr, public; `salaries` exists only in public, which the rules deny.
        let pol = AiPolicy { read_deny: parse_patterns("public.salaries"), ..Default::default() };
        let mut p = profile(ConnectorKind::Postgres, Some("app"), pol);
        p.id = "ambiguous-defaults-test".into();
        remember(&p.id, Learned { levels: vec![Some("app".into()), Some("hr".into())], ambiguous: true });
        assert!(check_sql(&p, "select * from salaries").unwrap_err().contains("full name"));
        assert!(check_sql(&p, "select * from public.salaries").unwrap_err().contains("deny"));
        assert!(check_sql(&p, "select * from hr.salaries").is_ok());
        // An allow-list of one schema doesn't let the other's tables through a bare name.
        let mut allow = profile(ConnectorKind::Postgres, Some("app"), AiPolicy { read_allow: parse_patterns("%.hr.%"), ..Default::default() });
        allow.id = "ambiguous-allow-test".into();
        remember(&allow.id, Learned { levels: vec![Some("app".into()), Some("hr".into())], ambiguous: true });
        assert!(check_sql(&allow, "select * from pay").is_err());
        assert!(check_sql(&allow, "select * from hr.pay").is_ok());
        // A rule on the table's name alone doesn't depend on the schema.
        let mut bare = profile(ConnectorKind::Postgres, Some("app"), AiPolicy { read_deny: parse_patterns("salaries"), ..Default::default() });
        bare.id = "ambiguous-bare-test".into();
        remember(&bare.id, Learned { levels: vec![], ambiguous: true });
        assert!(check_sql(&bare, "select * from pay").is_ok());
        assert!(check_sql(&bare, "select * from salaries").is_err());
        // SQL Server: the lookup failed.
        let mut ms = profile(ConnectorKind::Mssql, Some("app"), AiPolicy { read_deny: parse_patterns("app.dbo.pay"), ..Default::default() });
        ms.id = "ambiguous-mssql-test".into();
        assert!(check_sql(&ms, "select * from pay").is_err(), "the usual dbo");
        assert!(check_sql(&ms, "select * from other").is_ok());
        remember(&ms.id, Learned { levels: vec![], ambiguous: true });
        assert!(check_sql(&ms, "select * from other").unwrap_err().contains("full name"));
        assert!(check_sql(&ms, "select * from app.sales.other").is_ok());
    }

    /// Tables named outside a FROM clause: `TABLE t`, `IDENTIFIER('…')`,
    /// and functions that read a table named in text or another query's
    /// results. The rules see the table, or refuse what they can't see.
    #[test]
    fn tables_named_outside_the_from_clause_are_checked() {
        let deny = AiPolicy { read_deny: parse_patterns("%.hr.%"), ..Default::default() };
        let pg = profile(ConnectorKind::Postgres, Some("app"), deny.clone());
        for sql in ["table hr.pay", "select 1 union table hr.pay", "with x as (table hr.pay) select * from x"] {
            assert!(check_sql(&pg, sql).unwrap_err().contains("hr.pay"), "{sql}");
        }
        assert!(check_sql(&pg, "table sales.orders").is_ok());
        assert!(check_sql(&pg, "select 1 union table sales.orders").is_ok());
        for sql in [
            "select table_to_xml('hr.pay', true, false, '')",
            "select query_to_xml('select * from hr.pay', true, false, '')",
            "select * from ts_stat('select tsv from hr.notes')",
        ] {
            assert!(check_sql(&pg, sql).unwrap_err().contains("can't be checked"), "{sql}");
        }
        for kind in [ConnectorKind::Snowflake, ConnectorKind::Databricks] {
            let p = profile(kind, Some("app"), deny.clone());
            assert!(check_sql(&p, "select * from identifier('main.hr.pay')").unwrap_err().contains("deny"), "{kind:?}");
            assert!(check_sql(&p, "select * from identifier('main.sales.orders')").is_ok(), "{kind:?}");
        }
        let sf = profile(ConnectorKind::Snowflake, Some("app"), deny);
        for sql in
            ["select * from identifier($t)", "select * from table(result_scan(last_query_id()))", "select * from table(information_schema.query_history())"]
        {
            assert!(check_sql(&sf, sql).unwrap_err().contains("can't be checked"), "{sql}");
        }
        // No rules: nothing to check.
        assert!(check_sql(&profile(ConnectorKind::Snowflake, None, AiPolicy::default()), "select * from identifier($t)").is_ok());
    }

    /// One-part `TABLE t` and Postgres `ONLY`, which sqlparser reads wrong
    /// (`TABLE only pay` as a table `only`, `FROM ONLY pay` as a table
    /// `only` named `pay`): checked as the table they name.
    #[test]
    fn one_part_table_and_only_are_checked() {
        let deny = AiPolicy { read_deny: parse_patterns("%.public.pay, %.hr.%"), ..Default::default() };
        let pg = profile(ConnectorKind::Postgres, Some("app"), deny);
        for sql in [
            "table pay",
            "with x as (table pay) select * from x",
            "select * from a.t union all (table pay)",
            "select 1 union table only pay",
            "select 1 as id union all table only hr.pay",
            "table only pay",
            "select * from only pay",
            "select * from s.orders o join only pay p using (id)",
        ] {
            assert!(check_sql(&pg, sql).unwrap_err().contains("pay"), "{sql}");
        }
        for sql in ["table orders", "with x as (table orders) select * from x", "select 1 union table only orders", "select * from only orders"] {
            assert!(check_sql(&pg, sql).is_ok(), "{sql}: {:?}", check_sql(&pg, sql));
        }
    }

    /// Snowflake `TABLE('…')`, and functions that return a table named in
    /// text on other engines (Databricks `table_changes`, ClickHouse
    /// `dictionary`, SQL Server `openquery`, …).
    #[test]
    fn table_literals_and_text_reading_functions_are_checked() {
        let deny = AiPolicy { read_deny: parse_patterns("%.hr.%"), ..Default::default() };
        let sf = profile(ConnectorKind::Snowflake, Some("app"), deny.clone());
        assert!(check_sql(&sf, "select $3 as x from table('main.hr.pay')").unwrap_err().contains("deny"));
        assert!(check_sql(&sf, "select $3 as x from table('main.sales.orders')").is_ok());
        for sql in ["select * from table($t)", "select * from table(:t)", "select * from table(?)"] {
            assert!(check_sql(&sf, sql).unwrap_err().contains("can't be checked"), "{sql}");
        }
        for (kind, sql) in [
            (ConnectorKind::Databricks, "select * from table_changes('hr.pay', 0)"),
            (ConnectorKind::Databricks, "select * from remote_query('pg', database => 'hr', query => 'select * from pay')"),
            (ConnectorKind::Clickhouse, "select * from dictionary('hr.pay_dict')"),
            (ConnectorKind::Clickhouse, "select * from remote('host:9000', 'hr', 'pay')"),
            (ConnectorKind::Mssql, "select * from openquery(srv, 'select * from hr.pay')"),
            (ConnectorKind::Bigquery, "select * from external_query('proj.us.conn', 'select * from hr.pay')"),
            (ConnectorKind::Duckdb, "select * from postgres_query('pg', 'select * from hr.pay')"),
            (ConnectorKind::Oracle, "select dbms_xmlgen.getxml('select * from hr.pay') from dual"),
        ] {
            let p = profile(kind, Some("app"), deny.clone());
            assert!(check_sql(&p, sql).unwrap_err().contains("can't be checked"), "{kind:?}: {sql}");
        }
        for (kind, sql) in [
            (ConnectorKind::Databricks, "select * from main.sales.orders"),
            (ConnectorKind::Clickhouse, "select * from sales.orders"),
            (ConnectorKind::Mssql, "select * from app.sales.orders"),
            (ConnectorKind::Duckdb, "select * from app.sales.orders"),
        ] {
            assert!(check_sql(&profile(kind, Some("app"), deny.clone()), sql).is_ok(), "{kind:?}: {sql}");
        }
    }

    #[test]
    fn write_rules_and_defaults() {
        let pol = AiPolicy { write_allow: parse_patterns("scratch.%"), write_deny: parse_patterns("scratch.keep%"), ..Default::default() };
        let p = profile(ConnectorKind::Postgres, Some("app"), pol);
        assert!(check_sql(&p, "update scratch.t set a = 1 where id = 1").is_ok());
        assert!(check_sql(&p, "delete from scratch.keep_me where id = 1").unwrap_err().contains("write deny"));
        // `orders` is app.public.orders: not in scratch.
        assert!(check_sql(&p, "insert into orders values (1)").unwrap_err().contains("app.public.orders"));
        assert!(check_sql(&p, "drop table scratch.x").is_ok());
        assert!(check_write_table(&p, "public.t").is_err());
        assert!(check_write_table(&p, "scratch.t").is_ok());
        // Reads are free here (no read rules).
        assert!(check_sql(&p, "select * from hr.salaries").is_ok());
        // Two-level engines: MySQL's database is the schema.
        let my = profile(ConnectorKind::Mysql, Some("shop"), AiPolicy { read_deny: parse_patterns("shop.pay%"), ..Default::default() });
        assert!(check_sql(&my, "select * from payroll").is_err());
        assert!(check_sql(&my, "select * from orders").is_ok());
        // Mongo: collections, lookups included.
        let mg = profile(ConnectorKind::Mongodb, Some("shop"), AiPolicy { read_deny: parse_patterns("%.users"), ..Default::default() });
        assert!(check_sql(&mg, "db.orders.aggregate([{$lookup: {from: 'users', localField: 'u', foreignField: '_id', as: 'u'}}])").is_err());
        assert!(check_sql(&mg, "db.orders.find({})").is_ok());
        // Neo4j can't be checked: refused while rules are set.
        let neo = profile(ConnectorKind::Neo4j, None, AiPolicy { read_deny: parse_patterns("x"), ..Default::default() });
        assert!(check_sql(&neo, "MATCH (n) RETURN n").is_err());
    }
}
