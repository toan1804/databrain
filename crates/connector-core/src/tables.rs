//! Which tables a script reads and which it changes, for per-table access
//! rules (the AI may only read or write some tables). Fail-closed: a
//! statement whose tables can't be told is reported as `opaque`, and the
//! caller refuses it when rules are set.
//!
//! SQL is parsed with sqlparser. A table named inside a query (`SELECT`,
//! subqueries, CTE bodies, `INSERT … SELECT` sources) is read; a table named
//! by the write statement itself (`INSERT INTO t`, `UPDATE t`, `DELETE FROM t`,
//! `MERGE INTO t … USING s`, `CREATE/ALTER/DROP/TRUNCATE`, `COPY`) is written.
//! Tables in the non-query parts of a write (`UPDATE … FROM s`, `MERGE … USING s`)
//! count as written too: stricter than needed, never looser.

use std::ops::ControlFlow;

use sqlparser::ast::{
    Expr, FunctionArg, FunctionArgExpr, ObjectName, ObjectNamePart, ObjectNamePartFunction, ObjectType, Query, SetExpr, Statement, TableFactor, Value, Visit,
    Visitor,
};

use crate::sql::{ParsedStatement, leading_keyword, parse_script};
use crate::traits::QueryLanguage;
use crate::types::ConnectorKind;

/// A table name as written: its parts (`["sales", "orders"]`), unquoted.
pub type TableName = Vec<String>;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableRefs {
    pub reads: Vec<TableName>,
    pub writes: Vec<TableName>,
    /// Statements whose tables can't be told (unparsed SQL, procedure calls,
    /// dynamic SQL, other query languages): their leading keyword.
    pub opaque: Vec<String>,
    /// A statement changes the default database/schema (`USE`, `SET search_path`…),
    /// so later unqualified names can't be placed.
    pub changes_default: bool,
    /// A table is named where it can't be read before the statement runs:
    /// in text a function reads or runs (`table_to_xml('hr.pay')`,
    /// `query_to_xml('select …')`, DuckDB `query(…)`), by a name built at
    /// run time (`IDENTIFIER($t)`), or in another query's results
    /// (Snowflake `result_scan`, `query_history`). Such a statement is
    /// also `opaque`; PII masking masks all it returns.
    pub hidden: bool,
}

impl TableRefs {
    fn push(list: &mut Vec<TableName>, t: TableName) {
        if !t.is_empty() && !list.iter().any(|x| eq_name(x, &t)) {
            list.push(t);
        }
    }
}

fn eq_name(a: &TableName, b: &TableName) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.eq_ignore_ascii_case(y))
}

/// The parts of a table's name as written, unquoted. `IDENTIFIER('a.b')`
/// (Snowflake, Databricks) is the name in the string; `None` when a part
/// is built when the statement runs (`IDENTIFIER($t)`, `IDENTIFIER('a' || b)`).
pub fn name_of(name: &ObjectName) -> Option<TableName> {
    let mut out = Vec::new();
    for p in &name.0 {
        match p {
            ObjectNamePart::Identifier(i) => out.push(i.value.clone()),
            ObjectNamePart::Function(f) => out.extend(identifier_literal(f)?),
        }
    }
    Some(out)
}

/// The name in `IDENTIFIER('…')`, when it is one string literal.
fn identifier_literal(f: &ObjectNamePartFunction) -> Option<TableName> {
    if !f.name.value.eq_ignore_ascii_case("identifier") {
        return None;
    }
    literal_name(&f.args)
}

/// The name in the one string argument of `IDENTIFIER(…)`.
fn literal_name(args: &[FunctionArg]) -> Option<TableName> {
    let [FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Value(v)))] = args else { return None };
    let (Value::SingleQuotedString(s) | Value::DoubleQuotedString(s)) = &v.value else { return None };
    split_name(s)
}

/// Snowflake's `FROM TABLE('a.b')`, the table function sqlparser reads
/// (`expr`): the table it names, when it is a string literal.
pub fn table_literal(expr: &Expr, kind: ConnectorKind) -> Option<TableName> {
    let Expr::Value(v) = expr else { return None };
    let (Value::SingleQuotedString(s) | Value::DoubleQuotedString(s)) = &v.value else { return None };
    (kind == ConnectorKind::Snowflake).then(|| split_name(s)).flatten()
}

/// Databricks' `FROM IDENTIFIER('a.b')`, a table function to sqlparser
/// (`name` and `args`): the table it names, when it is a literal.
pub fn identifier_call(name: &ObjectName, args: &[FunctionArg], kind: ConnectorKind) -> Option<TableName> {
    if identifier_word(name, kind) { literal_name(args) } else { None }
}

/// Databricks reads `FROM IDENTIFIER('t')` as a table function named
/// `identifier`, and `INSERT INTO IDENTIFIER('t')` as a table `identifier`
/// with a column list: that name, unquoted, is the clause there.
fn identifier_word(name: &ObjectName, kind: ConnectorKind) -> bool {
    matches!(kind, ConnectorKind::Snowflake | ConnectorKind::Databricks)
        && matches!(name.0.as_slice(), [ObjectNamePart::Identifier(i)] if i.quote_style.is_none() && i.value.eq_ignore_ascii_case("identifier"))
}

/// `a.b`, `"A"."b.c"`, `` `a`.`b` ``: the parts, unquoted (a doubled quote
/// inside quotes is one). `None` for an empty part or an unclosed quote.
fn split_name(s: &str) -> Option<TableName> {
    let mut parts = Vec::new();
    let mut chars = s.trim().chars().peekable();
    loop {
        let mut part = String::new();
        match chars.peek().copied() {
            Some(q @ ('"' | '`')) => {
                chars.next();
                loop {
                    match chars.next()? {
                        c if c == q && chars.peek() == Some(&q) => {
                            chars.next();
                            part.push(q);
                        }
                        c if c == q => break,
                        c => part.push(c),
                    }
                }
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }
            }
            _ => {
                while let Some(&c) = chars.peek() {
                    if c == '.' {
                        break;
                    }
                    part.push(c);
                    chars.next();
                }
                part = part.trim().to_string();
            }
        }
        if part.is_empty() {
            return None;
        }
        parts.push(part);
        match chars.next() {
            None => return Some(parts),
            Some('.') => {
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }
            }
            Some(_) => return None,
        }
    }
}

/// Functions that read tables named in a string, or run SQL from text
/// (or run it elsewhere), or return another query's rows: what they read
/// can't be told from the statement. By the function's own name, on the
/// engines that have it.
fn reads_through_text(name: &ObjectName, kind: ConnectorKind) -> bool {
    let part = |p: &ObjectNamePart| p.to_string().trim_matches(['"', '`', '[', ']']).to_ascii_lowercase();
    let Some(last) = name.0.last().map(part) else { return false };
    let f = last.as_str();
    match kind {
        ConnectorKind::Postgres => {
            let xml = ["query", "table", "cursor", "schema", "database"]
                .iter()
                .any(|w| f.strip_prefix(w).is_some_and(|rest| matches!(rest, "_to_xml" | "_to_xmlschema" | "_to_xml_and_xmlschema")));
            xml || f.starts_with("dblink") || f.starts_with("crosstab") || matches!(f, "ts_stat" | "ts_rewrite" | "connectby" | "get_raw_page")
        }
        ConnectorKind::Duckdb => matches!(f, "query" | "query_table" | "postgres_query" | "mysql_query"),
        ConnectorKind::Snowflake => {
            matches!(f, "result_scan" | "query_history" | "query_history_by_session" | "query_history_by_user" | "query_history_by_warehouse")
        }
        ConnectorKind::Clickhouse => {
            f.starts_with("dictget")
                || matches!(f, "merge" | "loop" | "joinget" | "joingetornull" | "cluster" | "clusterallreplicas" | "remote" | "remotesecure" | "dictionary")
        }
        ConnectorKind::Oracle => name.0.iter().map(part).any(|p| matches!(p.as_str(), "dbms_xmlgen" | "dbms_sql")),
        ConnectorKind::Mssql => matches!(f, "openquery" | "openrowset" | "opendatasource"),
        ConnectorKind::Bigquery => f == "external_query",
        // `table_changes('hr.pay', 0)`: the change feed of the table it names.
        ConnectorKind::Databricks => matches!(f, "remote_query" | "table_changes"),
        _ => false,
    }
}

/// Statements that run code the parser can't see into.
const OPAQUE_KEYWORDS: &[&str] =
    &["CALL", "EXEC", "EXECUTE", "DO", "BEGIN", "DECLARE", "PREPARE", "IMPORT", "EXPORT", "LOAD", "ATTACH", "DETACH", "PRAGMA", "INSTALL"];

/// Read and written tables of `sql` (a script) in this connection's language.
pub fn table_refs(sql: &str, kind: ConnectorKind) -> TableRefs {
    let language = kind.traits().language;
    if !language.is_sql() {
        return match language {
            QueryLanguage::MongoJson => crate::language::mongo_table_refs(sql),
            _ => TableRefs { opaque: vec![leading_keyword(sql)], ..Default::default() },
        };
    }
    let mut out = TableRefs::default();
    for p in parse_script(sql, kind) {
        collect_statement(&p, &mut out);
    }
    out
}

/// Adds what one statement reads and writes to `out`.
pub(crate) fn collect_statement(p: &ParsedStatement, out: &mut TableRefs) {
    if !p.kind().traits().language.is_sql() {
        merge(out, table_refs(p.sql(), p.kind()));
        return;
    }
    let text = p.sql().trim();
    if text.is_empty() {
        return;
    }
    let keyword = leading_keyword(text);
    if changes_default(text) {
        out.changes_default = true;
        return;
    }
    if OPAQUE_KEYWORDS.contains(&keyword.as_str()) {
        out.opaque.push(keyword);
        return;
    }
    // `TABLE t`, `FROM ONLY t`: as the engine reads them.
    let rewritten = parser_text(text, p.kind())
        .map(|t| sqlparser::parser::Parser::parse_sql(crate::sql::dialect_for(p.kind()).as_ref(), &t).ok().filter(|s| !s.is_empty()));
    let stmts = match &rewritten {
        Some(parsed) => parsed.as_deref(),
        None => p.statements(),
    };
    match stmts {
        Some(stmts) if !stmts.is_empty() => {
            for s in stmts {
                collect(s, p.kind(), out);
            }
        }
        _ => out.opaque.push(keyword),
    }
}

/// `sql` written so that sqlparser reads it as the engine does; `None`
/// when nothing needs it. The table rules and PII masking read this text.
///
/// - A `TABLE t` query (Postgres, MySQL, DuckDB) becomes the `SELECT * FROM
///   t` those engines define it to be. sqlparser reads `TABLE` only as a
///   query's body and always takes three tokens for its name: `TABLE only
///   users` would be a table `only`, and `(TABLE t)` loses its `)`. A
///   `TABLE` starts a query at the start of a statement, after `(` or `;`,
///   after `UNION`/`INTERSECT`/`EXCEPT` (`ALL`, `DISTINCT`), and (Postgres,
///   MySQL) after `AS` (`CREATE VIEW v AS TABLE t`).
/// - Postgres `ONLY` (`FROM ONLY t`, `UPDATE ONLY t`, `TABLE ONLY t`) is
///   dropped: sqlparser reads `FROM ONLY t` as a table `only` named `t`.
///   `ONLY` is reserved in Postgres, so an unquoted one is never a name;
///   only `ROWS ONLY` / `ROW ONLY` (`FETCH FIRST`) and `READ ONLY` keep it.
///   Dropping it elsewhere at worst makes the text fail to parse (opaque).
/// - Built-in Postgres operators sqlparser can't read (`*=`, `//`) become
///   ones it can, as classification reads them.
pub fn parser_text(sql: &str, kind: ConnectorKind) -> Option<String> {
    let words = keywords_as_read(sql, kind);
    // And the built-in operators sqlparser can't read (`*=`), as classification reads them.
    let ops = if kind == ConnectorKind::Postgres { crate::sql::pg_parsable_operators(words.as_deref().unwrap_or(sql)) } else { None };
    ops.or(words)
}

/// [`parser_text`]'s `TABLE` and `ONLY`.
fn keywords_as_read(sql: &str, kind: ConnectorKind) -> Option<String> {
    // `w` (lower case) anywhere in the text, any case: one compare a byte.
    let has = |w: &[u8]| {
        let b = sql.as_bytes();
        (0..b.len().saturating_sub(w.len() - 1)).any(|i| b[i] | 0x20 == w[0] && b[i..i + w.len()].eq_ignore_ascii_case(w))
    };
    let tables = matches!(kind, ConnectorKind::Postgres | ConnectorKind::Mysql | ConnectorKind::Duckdb) && has(b"table");
    let only = kind == ConnectorKind::Postgres && has(b"only");
    if !tables && !only {
        return None;
    }
    let tokens = crate::sql::code_tokens(sql, kind);
    let word = |i: usize| tokens.get(i).map_or("", |&(s, e)| &sql[s..e]);
    let is = |w: &str, k: &[&str]| k.iter().any(|k| w.eq_ignore_ascii_case(k));
    const SET_OPS: &[&str] = &["union", "intersect", "except"];
    let mut out = String::new();
    let mut last = 0;
    for (i, &(s, e)) in tokens.iter().enumerate() {
        let w = &sql[s..e];
        let prev = i.checked_sub(1).map(word);
        let with = if tables && w.eq_ignore_ascii_case("table") {
            let starts_query = match prev {
                None | Some("(" | ";") => true,
                Some(p) if is(p, SET_OPS) => true,
                Some(p) if is(p, &["all", "distinct"]) => i >= 2 && is(word(i - 2), SET_OPS),
                Some(p) => p.eq_ignore_ascii_case("as") && kind != ConnectorKind::Duckdb,
            };
            starts_query.then_some("SELECT * FROM")
        } else if only && w.eq_ignore_ascii_case("only") {
            (!prev.is_some_and(|p| is(p, &["rows", "row", "read"]))).then_some(" ")
        } else {
            None
        };
        if let Some(with) = with {
            out.push_str(&sql[last..s]);
            out.push_str(with);
            last = e;
        }
    }
    if last == 0 {
        return None;
    }
    out.push_str(&sql[last..]);
    Some(out)
}

/// `other` added to `into`: tables once each, opaque statements all.
pub fn merge(into: &mut TableRefs, other: TableRefs) {
    for t in other.reads {
        TableRefs::push(&mut into.reads, t);
    }
    for t in other.writes {
        TableRefs::push(&mut into.writes, t);
    }
    into.opaque.extend(other.opaque);
    into.changes_default |= other.changes_default;
    into.hidden |= other.hidden;
}

/// `USE db`, `SET search_path …`, `SET SCHEMA …`, `ALTER SESSION SET CURRENT_SCHEMA …`, `USE CATALOG/SCHEMA …`.
fn changes_default(text: &str) -> bool {
    let words: Vec<String> = text.split_whitespace().take(5).map(|w| w.trim_matches(|c: char| !c.is_alphanumeric() && c != '_').to_ascii_lowercase()).collect();
    let w = |i: usize| words.get(i).map(String::as_str).unwrap_or("");
    match w(0) {
        "use" => true,
        "set" => {
            matches!(w(1), "search_path" | "schema" | "catalog" | "database" | "current_schema" | "dataset")
                || (w(1) == "session" && matches!(w(2), "search_path" | "schema" | "catalog" | "database"))
        }
        "alter" => w(1) == "session" && w(2) == "set" && matches!(w(3), "current_schema" | "container"),
        _ => false,
    }
}

/// Visits one statement: query depth and the depth of the write statement
/// being visited tell reads from writes.
struct Collector<'a> {
    out: &'a mut TableRefs,
    kind: ConnectorKind,
    depth: usize,
    /// Query depth of each enclosing non-query statement.
    writes_at: Vec<usize>,
    /// CTE names seen (single-part references to them are not tables).
    ctes: Vec<String>,
    reads: Vec<TableName>,
    writes: Vec<TableName>,
    /// What hides a table ([`TableRefs::hidden`]): a function's name, or
    /// `IDENTIFIER`.
    hidden: Vec<String>,
    /// The name an `IDENTIFIER('…')` table function gives the relation
    /// visited next (`None`: built at run time).
    pending: Option<Option<TableName>>,
}

impl Collector<'_> {
    fn function(&mut self, name: &ObjectName) {
        if reads_through_text(name, self.kind) {
            self.hidden.push(format!("{name}()"));
        }
    }

    /// `TABLE t` in a query's body, through its set operations (a
    /// parenthesized body is a query of its own, visited on its own).
    fn table_bodies(&mut self, e: &SetExpr) {
        match e {
            SetExpr::Table(t) => {
                // sqlparser takes three tokens for the name: one part read
                // as `only` was `TABLE ONLY x` (Postgres), whose table it lost.
                if t.schema_name.is_none() && t.table_name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case("only")) {
                    self.hidden.push("TABLE ONLY".into());
                    return;
                }
                let name: TableName = t.schema_name.iter().chain(&t.table_name).cloned().collect();
                self.reads.push(name);
            }
            SetExpr::SetOperation { left, right, .. } => {
                self.table_bodies(left);
                self.table_bodies(right);
            }
            _ => {}
        }
    }
}

impl Visitor for Collector<'_> {
    type Break = ();

    fn pre_visit_query(&mut self, q: &Query) -> ControlFlow<()> {
        self.depth += 1;
        if let Some(with) = &q.with {
            self.ctes.extend(with.cte_tables.iter().map(|c| c.alias.name.value.to_ascii_lowercase()));
        }
        self.table_bodies(&q.body);
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _q: &Query) -> ControlFlow<()> {
        self.depth -= 1;
        ControlFlow::Continue(())
    }

    fn pre_visit_statement(&mut self, s: &Statement) -> ControlFlow<()> {
        if !matches!(s, Statement::Query(_) | Statement::Explain { .. } | Statement::ExplainTable { .. }) {
            self.writes_at.push(self.depth);
        }
        // DROP's names are not visited as relations.
        if let Statement::Drop { object_type, names, .. } = s
            && matches!(object_type, ObjectType::Table | ObjectType::View | ObjectType::MaterializedView)
        {
            for n in names {
                match name_of(n) {
                    Some(t) => self.writes.push(t),
                    None => self.hidden.push("IDENTIFIER".into()),
                }
            }
        }
        ControlFlow::Continue(())
    }

    fn post_visit_statement(&mut self, s: &Statement) -> ControlFlow<()> {
        if !matches!(s, Statement::Query(_) | Statement::Explain { .. } | Statement::ExplainTable { .. }) {
            self.writes_at.pop();
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_relation(&mut self, r: &ObjectName) -> ControlFlow<()> {
        let name = match self.pending.take() {
            Some(name) => name,
            None if identifier_word(r, self.kind) => None,
            None => name_of(r),
        };
        let Some(name) = name else {
            self.hidden.push("IDENTIFIER".into());
            return ControlFlow::Continue(());
        };
        let is_write = self.writes_at.last() == Some(&self.depth);
        if is_write {
            self.writes.push(name);
        } else {
            self.reads.push(name);
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, e: &Expr) -> ControlFlow<()> {
        if let Expr::Function(f) = e {
            self.function(&f.name);
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_table_factor(&mut self, t: &TableFactor) -> ControlFlow<()> {
        match t {
            TableFactor::Table { name, args: Some(a), .. } if identifier_word(name, self.kind) => self.pending = Some(literal_name(&a.args)),
            TableFactor::Table { name, args: Some(_), .. } | TableFactor::Function { name, .. } => self.function(name),
            // Snowflake `TABLE('hr.pay')` names a table as `IDENTIFIER` does;
            // `TABLE($t)`, `TABLE(:t)`, `TABLE(?)` at run time. A function's
            // table (`TABLE(flatten(…))`) is the function's.
            TableFactor::TableFunction { expr, .. } if self.kind == ConnectorKind::Snowflake && !matches!(expr, Expr::Function(_)) => {
                match table_literal(expr, self.kind) {
                    Some(name) if self.writes_at.last() == Some(&self.depth) => self.writes.push(name),
                    Some(name) => self.reads.push(name),
                    None => self.hidden.push("TABLE()".into()),
                }
            }
            _ => {}
        }
        ControlFlow::Continue(())
    }
}

fn collect(s: &Statement, kind: ConnectorKind, out: &mut TableRefs) {
    let mut c = Collector { out, kind, depth: 0, writes_at: vec![], ctes: vec![], reads: vec![], writes: vec![], hidden: vec![], pending: None };
    let _ = s.visit(&mut c);
    let ctes = std::mem::take(&mut c.ctes);
    let not_cte = |t: &TableName| !(t.len() == 1 && ctes.contains(&t[0].to_ascii_lowercase()));
    let (reads, writes, hidden) = (std::mem::take(&mut c.reads), std::mem::take(&mut c.writes), std::mem::take(&mut c.hidden));
    let out = c.out;
    for t in reads.into_iter().filter(not_cte) {
        TableRefs::push(&mut out.reads, t);
    }
    for t in writes.into_iter().filter(not_cte) {
        TableRefs::push(&mut out.writes, t);
    }
    if !hidden.is_empty() {
        out.hidden = true;
        for h in hidden {
            if !out.opaque.contains(&h) {
                out.opaque.push(h);
            }
        }
    }
    // Procedures, GRANT, dynamic SQL…: statements that change something
    // without naming a table we could check.
    let keyword = leading_keyword(&s.to_string());
    let no_tables = !matches!(s, Statement::Query(_));
    if no_tables
        && out.reads.is_empty()
        && out.writes.is_empty()
        && matches!(crate::sql::keyword_kind(&keyword), crate::sql::StatementKind::Unknown | crate::sql::StatementKind::Dml)
    {
        out.opaque.push(keyword);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[TableName]) -> Vec<String> {
        v.iter().map(|t| t.join(".")).collect()
    }

    fn refs(sql: &str) -> (Vec<String>, Vec<String>) {
        let r = table_refs(sql, ConnectorKind::Postgres);
        assert!(r.opaque.is_empty(), "{sql}: {:?}", r.opaque);
        (names(&r.reads), names(&r.writes))
    }

    #[test]
    fn reads_and_writes() {
        assert_eq!(refs("select * from sales.orders o join crm.customers c on c.id = o.cid"), (vec!["sales.orders".into(), "crm.customers".into()], vec![]));
        // CTEs are not tables; their bodies are read.
        assert_eq!(refs("with x as (select * from a.t) select * from x join b.u using (id)"), (vec!["a.t".into(), "b.u".into()], vec![]));
        assert_eq!(refs("select (select max(v) from s.v) from s.t where id in (select id from s.w)").0, ["s.v", "s.t", "s.w"]);
        assert_eq!(refs("insert into dst.t select * from src.t"), (vec!["src.t".into()], vec!["dst.t".into()]));
        assert_eq!(refs("update s.t set a = 1 where id in (select id from s.u)"), (vec!["s.u".into()], vec!["s.t".into()]));
        assert_eq!(refs("delete from s.t where a = 1").1, ["s.t"]);
        assert_eq!(refs("create table s.n as select * from s.o"), (vec!["s.o".into()], vec!["s.n".into()]));
        assert_eq!(refs("drop table s.a, s.b").1, ["s.a", "s.b"]);
        assert_eq!(refs("truncate table s.a").1, ["s.a"]);
        assert_eq!(refs("alter table s.a add column x int").1, ["s.a"]);
        assert_eq!(refs("create view s.v as select * from s.t"), (vec!["s.t".into()], vec!["s.v".into()]));
        // WITH … INSERT: the target is written although it sits in a query.
        let (r, w) = refs("with x as (select * from s.src) insert into s.dst select * from x");
        assert_eq!((r, w), (vec!["s.src".to_string()], vec!["s.dst".to_string()]));
        // MERGE's source counts as written (stricter, never looser).
        assert!(refs("merge into s.t using s.u on t.id = u.id when matched then update set a = u.a").1.contains(&"s.t".to_string()));
        // Quoted names lose their quotes.
        assert_eq!(refs(r#"select * from "Sales"."Big Orders""#).0, ["Sales.Big Orders"]);
        // Several statements.
        assert_eq!(refs("select 1 from a; select 2 from b").0, ["a", "b"]);
        assert_eq!(refs("select 1"), (vec![], vec![]));
    }

    #[test]
    fn opaque_and_default_changes() {
        let r = table_refs("call do_things()", ConnectorKind::Postgres);
        assert_eq!(r.opaque, ["CALL"]);
        assert!(!table_refs("selec * fro t", ConnectorKind::Postgres).opaque.is_empty());
        for s in ["use other_db", "SET search_path TO secret", "set schema 'x'", "alter session set current_schema = hr", "USE CATALOG prod"] {
            assert!(table_refs(s, ConnectorKind::Snowflake).changes_default, "{s}");
        }
        assert!(!table_refs("set timezone = 'UTC'", ConnectorKind::Postgres).changes_default);
        assert!(!table_refs("cypher", ConnectorKind::Neo4j).opaque.is_empty());
    }

    /// `TABLE t` (a query of its own, `SetExpr::Table`) reads `t`: alone,
    /// in a set operation, in a CTE, as an INSERT's source.
    #[test]
    fn table_statements_read_their_table() {
        assert_eq!(names(&table_refs("table hr.pay", ConnectorKind::Postgres).reads), ["hr.pay"]);
        assert_eq!(refs("table hr.pay"), (vec!["hr.pay".into()], vec![]));
        assert_eq!(refs("select 1 union table hr.pay").0, ["hr.pay"]);
        assert_eq!(refs("select * from a.t union all (table hr.pay)").0, ["a.t", "hr.pay"]);
        assert_eq!(refs("with x as (table hr.pay) select * from x").0, ["hr.pay"]);
        assert_eq!(refs("table hr.pay -- a comment"), (vec!["hr.pay".into()], vec![]));
        // What sqlparser can't read stays opaque.
        assert!(!table_refs("insert into s.dst table hr.pay", ConnectorKind::Postgres).opaque.is_empty());
        // A CTE read with TABLE is no table.
        assert_eq!(refs("with x as (select * from a.t) table x").0, ["a.t"]);
        // One-part names, which sqlparser's TABLE reads three tokens for.
        assert_eq!(refs("table orders"), (vec!["orders".into()], vec![]));
        assert_eq!(refs("TABLE orders;"), (vec!["orders".into()], vec![]));
        assert_eq!(refs("with x as (table pay) select * from x").0, ["pay"]);
        assert_eq!(refs("select * from a.t union all (table pay) order by 1").0, ["a.t", "pay"]);
        assert_eq!(refs("select 1 union all table pay").0, ["pay"]);
        assert_eq!(refs("create view s.v as table pay"), (vec!["pay".into()], vec!["s.v".into()]));
        for kind in [ConnectorKind::Mysql, ConnectorKind::Duckdb] {
            assert_eq!(names(&table_refs("table orders", kind).reads), ["orders"], "{kind:?}");
            assert_eq!(names(&table_refs("select 1 union table pay", kind).reads), ["pay"], "{kind:?}");
        }
        // Words that aren't a TABLE query stay as they are.
        assert_eq!(refs("select 'table x' as t, \"table\" from my_table").0, ["my_table"]);
        assert_eq!(refs("create table s.n (a int)").1, ["s.n"]);
        assert_eq!(refs("lock table s.a").1, ["s.a"]);
    }

    /// Postgres `ONLY` (no inherited tables): sqlparser reads `FROM ONLY t`
    /// as a table `only` named `t`, and `TABLE ONLY t` as a table `only`.
    /// The table is `t`; what can't be read right is hidden.
    #[test]
    fn only_names_its_table() {
        assert_eq!(refs("table only users").0, ["users"]);
        assert_eq!(refs("select 1 union table only users").0, ["users"]);
        assert_eq!(refs("select 1 as id union all table only hr.pay").0, ["hr.pay"]);
        assert_eq!(refs("select * from only users u join only hr.pay p using (id)").0, ["users", "hr.pay"]);
        assert_eq!(refs("select * from a.t, only pay").0, ["a.t", "pay"]);
        assert_eq!(refs("update only hr.pay set a = 1").1, ["hr.pay"]);
        assert_eq!(refs("delete from only pay where id = 1").1, ["pay"]);
        // `ONLY` that isn't about tables stays.
        assert_eq!(refs("select * from s.t fetch first 5 rows only").0, ["s.t"]);
        assert!(table_refs("start transaction read only", ConnectorKind::Postgres).reads.is_empty());
        // MySQL has no ONLY: a table may be named `only`.
        assert_eq!(names(&table_refs("select * from only", ConnectorKind::Mysql).reads), ["only"]);
        // Where TABLE isn't rewritten, a one-part `only` is a table sqlparser lost: hidden.
        let r = table_refs("select 1 union table only users", ConnectorKind::Snowflake);
        assert!(r.hidden && r.opaque.contains(&"TABLE ONLY".to_string()), "{r:?}");
        let r = table_refs("select 1 union table hr.pay", ConnectorKind::Snowflake);
        assert!(!r.hidden && names(&r.reads) == ["hr.pay"], "{r:?}");
    }

    /// Snowflake's table literal `TABLE('hr.pay')`, `IDENTIFIER`'s sibling:
    /// a string names that table; a variable or bind can't be told.
    #[test]
    fn snowflake_table_literals_are_read_or_hidden() {
        let sf = ConnectorKind::Snowflake;
        let r = table_refs("select $3 as x from table('hr.pay')", sf);
        assert_eq!(names(&r.reads), ["hr.pay"]);
        assert!(!r.hidden && r.opaque.is_empty(), "{r:?}");
        assert_eq!(names(&table_refs(r#"select * from table('"Hr"."Pay"') p join s.t using (id)"#, sf).reads), ["Hr.Pay", "s.t"]);
        for sql in ["select * from table($t)", "select * from table(:t)", "select * from table(?)", "select * from table('hr.' || 'pay')"] {
            let r = table_refs(sql, sf);
            assert!(r.hidden && r.opaque.contains(&"TABLE()".to_string()), "{sql}: {r:?}");
        }
        // A table function's table is the function's.
        let r = table_refs("select * from table(flatten(input => parse_json('[1]')))", sf);
        assert!(!r.hidden && r.opaque.is_empty(), "{r:?}");
    }

    /// Snowflake and Databricks `IDENTIFIER('…')`: a literal name is that
    /// table; a name built at run time can't be told (opaque, hidden).
    #[test]
    fn identifier_names_are_read_or_opaque() {
        for kind in [ConnectorKind::Snowflake, ConnectorKind::Databricks] {
            let r = table_refs("select * from identifier('hr.pay')", kind);
            assert_eq!(names(&r.reads), ["hr.pay"], "{kind:?}");
            assert!(r.opaque.is_empty() && !r.hidden, "{kind:?}: {r:?}");
        }
        let r = table_refs(r#"select ssn from IDENTIFIER('"Hr"."Pay"') p join db.s.t using (id)"#, ConnectorKind::Snowflake);
        assert_eq!(names(&r.reads), ["Hr.Pay", "db.s.t"]);
        let r = table_refs("insert into identifier('s.dst') select 1", ConnectorKind::Snowflake);
        assert_eq!(names(&r.writes), ["s.dst"]);
        // Databricks reads this one as a table `identifier` with a column list: can't be told.
        let r = table_refs("insert into identifier('s.dst') select 1", ConnectorKind::Databricks);
        assert!(r.hidden && r.writes.is_empty(), "{r:?}");
        let r = table_refs("select * from identifier('a.b') x join identifier('c.d') y using (id)", ConnectorKind::Databricks);
        assert_eq!(names(&r.reads), ["a.b", "c.d"]);
        for sql in ["select * from identifier($t)", "select * from identifier(:t)", "select * from identifier('hr.' || 'pay')"] {
            let r = table_refs(sql, ConnectorKind::Snowflake);
            assert!(!r.opaque.is_empty() && r.hidden, "{sql}: {r:?}");
        }
    }

    /// Functions that read tables named in text or run SQL from text, and
    /// Snowflake's results of other queries: what they read can't be told.
    #[test]
    fn tables_read_through_text_are_hidden() {
        use ConnectorKind::*;
        for (kind, sql) in [
            (Postgres, "select table_to_xml('hr.pay', true, false, '')"),
            (Postgres, "select query_to_xml('select * from hr.pay', true, false, '')"),
            (Postgres, "select * from pg_catalog.query_to_xml_and_xmlschema('select 1', true, false, '')"),
            (Postgres, "select table_to_xmlschema('hr.pay', true, false, '')"),
            (Postgres, "select cursor_to_xml('c', 10, true, false, '')"),
            (Postgres, "select schema_to_xml('hr', true, false, '')"),
            (Postgres, "select database_to_xml(true, false, '')"),
            (Postgres, "select * from ts_stat('select tsv from hr.notes')"),
            (Postgres, "select ts_rewrite('a'::tsquery, 'select t, s from hr.aliases')"),
            (Postgres, "select * from crosstab('select * from hr.pay') as ct(a int, b int)"),
            (Postgres, "select * from public.connectby('hr.tree', 'id', 'parent', '1', 0) as t(id int, p int, l int)"),
            (Postgres, "select get_raw_page('hr.pay', 0)"),
            (Postgres, "select * from dblink('dbname=x', 'select * from hr.pay') as t(a int)"),
            (Duckdb, "select * from query('select * from hr.pay')"),
            (Duckdb, "select * from query_table('hr.pay')"),
            (Snowflake, "select * from table(result_scan('01a2-b3'))"),
            (Snowflake, "select * from table(result_scan(last_query_id()))"),
            (Snowflake, "select query_text from table(information_schema.query_history())"),
            (Snowflake, "select * from table(db.information_schema.query_history_by_user())"),
            (Clickhouse, "select * from merge('hr', '^pay')"),
            (Clickhouse, "select joinGet('hr.pay_join', 'ssn', 1)"),
            (Clickhouse, "select dictGet('hr.pay_dict', 'ssn', toUInt64(1))"),
            (Oracle, "select dbms_xmlgen.getxml('select * from hr.pay') from dual"),
            (Oracle, "select sys.dbms_sql.open_cursor() from dual"),
            (Mssql, "select * from openquery(srv, 'select * from hr.pay')"),
            (Mssql, "select * from openrowset('MSOLEDBSQL', 'Server=x;', 'select * from hr.pay') as t"),
            (Bigquery, "select * from external_query('proj.us.conn', 'select * from hr.pay')"),
            (Databricks, "select * from remote_query('pg', database => 'hr', query => 'select * from pay')"),
            (Databricks, "select * from table_changes('hr.pay', 0)"),
            (Clickhouse, "select * from cluster('c', 'hr', 'pay')"),
            (Clickhouse, "select * from clusterAllReplicas('c', hr.pay)"),
            (Clickhouse, "select * from remote('host:9000', 'hr', 'pay')"),
            (Clickhouse, "select * from remoteSecure('host:9440', 'hr.pay', 'u', 'p')"),
            (Clickhouse, "select * from loop('hr', 'pay') limit 10"),
            (Clickhouse, "select joinGetOrNull('hr.pay_join', 'ssn', 1)"),
            (Clickhouse, "select * from dictionary('hr.pay_dict')"),
            (Duckdb, "select * from postgres_query('pg', 'select * from hr.pay')"),
            (Duckdb, "select * from mysql_query('my', 'select * from hr.pay')"),
        ] {
            let r = table_refs(sql, kind);
            assert!(r.hidden && !r.opaque.is_empty(), "{kind:?}: {sql}: {r:?}");
        }
        // sqlparser can't read SQL Server's `opendatasource(…).db.schema.t`: opaque, so refused too.
        assert!(!table_refs("select * from opendatasource('MSOLEDBSQL', 'Data Source=x').hr.dbo.pay", Mssql).opaque.is_empty());
        // Their names elsewhere, and other functions, hide nothing.
        for (kind, sql) in [
            (Postgres, "select xpath('/a', x) from hr.docs"),
            (Postgres, "select * from merge_rows"),
            (Postgres, "select count(*), lower(name) from s.t"),
            (Mysql, "select query from s.t"),
            (Snowflake, "select * from table(flatten(input => parse_json('[1]')))"),
            (Clickhouse, "select * from hr.pay"),
            (Clickhouse, "select * from numbers(10)"),
            (Duckdb, "select * from read_csv('a.csv')"),
            (Duckdb, "select query from s.t"),
            (Oracle, "select upper(name) from hr.dept"),
            (Mssql, "select top 5 name from dbo.t"),
            (Bigquery, "select * from `proj.ds.t`"),
            (Databricks, "select * from cat.hr.pay_changes"),
            (Databricks, "select * from range(10)"),
        ] {
            let r = table_refs(sql, kind);
            assert!(!r.hidden && r.opaque.is_empty(), "{kind:?}: {sql}: {r:?}");
        }
    }

    #[test]
    fn other_dialects() {
        let r = table_refs("select top 5 * from dbo.orders", ConnectorKind::Mssql);
        assert_eq!(names(&r.reads), ["dbo.orders"]);
        let r = table_refs("select * from `proj.ds.t`", ConnectorKind::Bigquery);
        assert_eq!(r.reads.len(), 1);
        let r = table_refs("select * from cat.sch.t", ConnectorKind::Databricks);
        assert_eq!(names(&r.reads), ["cat.sch.t"]);
    }
}
