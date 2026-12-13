//! Which columns of a result hold PII, found through the SQL that made it:
//! a masked column stays masked under an alias (`email AS e`), inside an
//! expression (`lower(email)`, `max(email)`) and through `SELECT *`.

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use databrain_connector_core::ConnectorKind;
use databrain_connector_core::sqlparser::ast::{Expr, ObjectNamePart, TableFactor, Visit, Visitor};
use databrain_connector_core::sqlparser::parser::Parser;
use databrain_lineage::{Catalog, EdgeKind, Lineage, NodeKind, analyze};

use crate::policy::{name_parts, same_table};

/// Whether `column` of `table` (a table as the SQL names it, `None` when
/// unknown) is sensitive.
pub type IsPii<'a> = dyn Fn(Option<&str>, &str) -> bool + 'a;

/// Views of the database, as masking reads them: `catalog` gives a view's
/// definition when it is known (the lineage then traces the view to the
/// tables it reads: a rule on `users.email` masks `v_users.contact` when the
/// view selects `email AS contact`); `opaque` says a table the lineage
/// reached is a view whose definition isn't known, so all it gives is
/// masked (fail closed). Tables are left to the rules by name.
pub struct Views<'a> {
    pub catalog: &'a dyn Catalog,
    pub opaque: &'a dyn Fn(&str) -> bool,
}

/// No views known: every table is taken as a table.
pub const NO_VIEWS: Views<'static> = Views { catalog: &databrain_lineage::NoCatalog, opaque: &|_| false };

/// One flag per result column (`columns`, in order). `rule_columns`: the
/// column part of every PII rule, for when the SQL can't be traced (then a
/// column is masked if the SQL mentions any of them: fail closed).
pub fn masked_columns(sql: &str, kind: ConnectorKind, columns: &[String], rule_columns: &[String], is_pii: &IsPii, views: &Views) -> Vec<bool> {
    if rule_columns.is_empty() {
        return vec![false; columns.len()];
    }
    if !kind.traits().language.is_sql() {
        return non_sql_masks(sql, kind, columns, rule_columns, is_pii);
    }
    // A table read where the SQL doesn't name it (`table_to_xml('users')`,
    // `IDENTIFIER($t)`, Snowflake's `result_scan`): any column may be from it.
    if databrain_connector_core::tables::table_refs(sql, kind).hidden {
        return vec![true; columns.len()];
    }
    // Snowflake `$3` names a column by its place: any column may be it.
    let positional = positional_columns(sql, kind);
    // `TABLE t` (`SELECT * FROM t`), `FROM ONLY t`: traced as the engine reads them.
    let parsed = databrain_connector_core::tables::parser_text(sql, kind);
    let sql = parsed.as_deref().unwrap_or(sql);
    let mentions = positional || mentions_any(sql, rule_columns);
    let g = analyze(sql, kind, views.catalog);
    let tables: Vec<&str> = g.nodes.iter().filter(|n| n.kind == NodeKind::Table).map(|n| n.name.as_str()).collect();
    // A view read whose definition isn't known: what comes from it is masked.
    let opaque: Vec<&str> = tables.iter().copied().filter(|t| (views.opaque)(t)).collect();
    // A view expanded: a column that can't be traced through it is masked
    // (its definition may not be what the view is now).
    let through_view = g.nodes.iter().any(|n| n.view);
    let result = g.nodes.iter().rev().find(|n| n.kind == NodeKind::Result);
    let names = names_in(sql, kind);
    // `row_to_json(u)`, `to_jsonb(users)`, `u::text`, `SELECT u FROM users u`:
    // lineage reads the row name as a column; it holds every column of the
    // table, so it is masked when any rule applies to that table.
    let ruled = |t: &str| rule_columns.iter().any(|rc| is_pii(Some(t), rc));
    let row_names = |t: &str| {
        let parts = name_parts(t);
        let mut out: Vec<String> = parts.last().cloned().into_iter().collect();
        out.extend(names.aliases.iter().filter(|(_, table)| same_table(table, &parts)).map(|(a, _)| a.clone()));
        out
    };
    let whole_row = |t: &str, col: &str| ruled(t) && row_names(t).iter().any(|n| n == col);
    // A row of a ruled table used as a value somewhere lineage can't place
    // (an ambiguous `c` in a join): untraced columns are masked.
    let row_used = tables.iter().any(|t| ruled(t) && row_names(t).iter().any(|n| names.idents.contains(n)));
    columns
        .iter()
        .map(|c| {
            // By name: the column as returned, from any table the SQL reads.
            if is_pii(None, c) || tables.iter().any(|t| is_pii(Some(t), c)) {
                return true;
            }
            let Some(r) = result.filter(|_| !g.partial) else { return mentions || row_used || !opaque.is_empty() };
            let (sources, untraced) = sources(&g, &r.id, c);
            // Not traced, or only in part (an expression the lineage can't
            // place, a name it had to guess): masked when the SQL names a
            // sensitive column, or a ruled table's whole row, at all, or
            // reads a view it can't see into.
            if (sources.is_empty() || untraced) && (mentions || row_used || !opaque.is_empty() || through_view) {
                return true;
            }
            sources.iter().any(|(t, col)| {
                opaque.contains(&t.as_str())
                    || match col.as_str() {
                        "*" => is_pii(Some(t), c),
                        "?" => ruled(t),
                        _ => is_pii(Some(t), col) || is_pii(None, col) || whole_row(t, col),
                    }
            })
        })
        .collect()
}

/// What the SQL names, from its syntax tree (lower-cased): `(alias, table
/// parts)` of every aliased table (`FROM users u`, `JOIN public.orders AS
/// o`), and every bare identifier used as a value (`row_to_json(u)`,
/// `u::text`; not `u.email`). Empty when the SQL doesn't parse (the
/// lineage then fails closed on its own).
struct Names {
    aliases: Vec<(String, Vec<String>)>,
    idents: HashSet<String>,
}

impl Visitor for Names {
    type Break = ();
    fn pre_visit_table_factor(&mut self, f: &TableFactor) -> ControlFlow<()> {
        if let TableFactor::Table { name, alias: Some(a), .. } = f {
            let parts = name.0.iter().filter_map(|p| if let ObjectNamePart::Identifier(i) = p { Some(i.value.to_ascii_lowercase()) } else { None }).collect();
            self.aliases.push((a.name.value.to_ascii_lowercase(), parts));
        }
        ControlFlow::Continue(())
    }
    fn pre_visit_expr(&mut self, e: &Expr) -> ControlFlow<()> {
        if let Expr::Identifier(i) = e {
            self.idents.insert(i.value.to_ascii_lowercase());
        }
        ControlFlow::Continue(())
    }
}

fn names_in(sql: &str, kind: ConnectorKind) -> Names {
    let mut v = Names { aliases: Vec::new(), idents: HashSet::new() };
    let dialect = databrain_connector_core::sql::dialect_for(kind);
    if let Ok(stmts) = Parser::parse_sql(dialect.as_ref(), sql) {
        for s in &stmts {
            let _ = s.visit(&mut v);
        }
    }
    v
}

/// MongoDB and other non-SQL queries: no lineage, so a column is masked by
/// name, against the collections the query reads or writes (a rule
/// `users.email` masks `email` of `db.users.find({})`). When the
/// collections can't be told, a column named like any rule's column is
/// masked (fail closed). Dotted names (`profile.email`) match by their last
/// part too. The text is read with its escapes decoded, as the shell reads
/// it (`"$\u0065mail"` is `$email`).
fn non_sql_masks(sql: &str, kind: ConnectorKind, columns: &[String], rule_columns: &[String], is_pii: &IsPii) -> Vec<bool> {
    let refs = databrain_connector_core::tables::table_refs(sql, kind);
    let tables: Vec<String> = refs.reads.iter().chain(&refs.writes).map(|t| t.join(".")).collect();
    let known = refs.opaque.is_empty() && !tables.is_empty();
    let text = unescaped(sql);
    let mentions = mentions_any(sql, rule_columns) || mentions_any(&text, rule_columns);
    // Whole documents under a new name (`$lookup … as: 'u'`, `{x: '$$ROOT'}`,
    // `$push: '$$ROOT'`, `$facet: {all: []}`) come back as one JSON cell that
    // matches no rule by name, and a field named at run time (`$getField`
    // of a computed name, `$objectToArray` turning names into values,
    // JavaScript) can be any field: when a collection read has a rule,
    // every column is masked.
    let whole_doc = ["$$ROOT", "$$CURRENT", "$lookup", "$graphLookup", "$facet", "$getField", "$objectToArray", "$function", "$accumulator"]
        .iter()
        .any(|op| text.contains(op));
    if whole_doc && (!known || tables.iter().any(|t| rule_columns.iter().any(|r| is_pii(Some(t), r)))) {
        return vec![true; columns.len()];
    }
    columns
        .iter()
        .map(|c| {
            let col = c.to_ascii_lowercase();
            let leaf = col.rsplit('.').next().unwrap_or(&col).to_string();
            if mentions || is_pii(None, &col) || is_pii(None, &leaf) {
                return true;
            }
            if known {
                tables.iter().any(|t| is_pii(Some(t), &col) || is_pii(Some(t), &leaf))
            } else {
                rule_columns.iter().any(|r| r.eq_ignore_ascii_case(&col) || r.eq_ignore_ascii_case(&leaf))
            }
        })
        .collect()
}

/// `text` with the escapes a MongoDB shell command may hold decoded:
/// `\uXXXX`, `\u{X…}`, `\xHH`, and `\c` for any other character `c`
/// (a line continuation drops the line break). Unchanged without a backslash.
fn unescaped(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('\\') {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let hex = |chars: &mut std::iter::Peekable<std::str::Chars>, n: usize| -> Option<char> {
            let digits: String = chars.clone().take(n).collect();
            let v = (digits.len() == n).then(|| u32::from_str_radix(&digits, 16).ok()).flatten()?;
            chars.nth(n - 1);
            char::from_u32(v)
        };
        match chars.peek().copied() {
            Some('u') => {
                chars.next();
                if chars.peek() == Some(&'{') {
                    let digits: String = chars.clone().skip(1).take_while(|c| *c != '}').collect();
                    match u32::from_str_radix(&digits, 16).ok().and_then(char::from_u32) {
                        Some(ch) => {
                            chars.nth(digits.chars().count() + 1);
                            out.push(ch);
                        }
                        None => out.push('u'),
                    }
                } else {
                    out.push(hex(&mut chars, 4).unwrap_or('u'));
                }
            }
            Some('x') => {
                chars.next();
                out.push(hex(&mut chars, 2).unwrap_or('x'));
            }
            Some('\n' | '\r') => {
                chars.next();
            }
            Some(other) => {
                chars.next();
                out.push(other);
            }
            None => out.push(c),
        }
    }
    std::borrow::Cow::Owned(out)
}

/// `(table, column)` pairs whose values reach `column` of node `id`
/// (copied, computed or aggregated; not filters or joins). `*`: the whole
/// table, column by column. `?`: a column of the table that can't be
/// told: a `*` of columns that aren't known taken by place (`select 1 as
/// id union all select * from users`: `id` is users' first column). And
/// whether any column on the way is [`databrain_lineage::Column::untraced`]
/// (the pairs may not be all).
fn sources(g: &Lineage, id: &str, column: &str) -> (Vec<(String, String)>, bool) {
    let nodes: HashMap<&str, &databrain_lineage::Node> = g.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut untraced = false;
    // (node, column, any column of it)
    let mut todo = vec![(id.to_string(), column.to_ascii_lowercase(), false)];
    while let Some((node, col, any)) = todo.pop() {
        if !seen.insert((node.clone(), col.clone(), any)) {
            continue;
        }
        if let Some(n) = nodes.get(node.as_str()) {
            // A column the node doesn't name comes through one of its `x.*`
            // (columns that aren't known): untraced when that one is.
            untraced |= match n.columns.iter().find(|c| c.name.eq_ignore_ascii_case(&col)) {
                Some(c) => c.untraced,
                None => n.columns.iter().any(|c| c.untraced && c.name.ends_with('*')),
            };
        }
        for e in &g.edges {
            if e.to != node || matches!(e.kind, EdgeKind::Filter | EdgeKind::Join) {
                continue;
            }
            // An edge into the whole node (`*`) feeds every column.
            if !any && e.to_column.as_deref().is_some_and(|t| !t.eq_ignore_ascii_case(&col) && !t.ends_with('*')) {
                continue;
            }
            let star = e.from_column.as_deref().is_some_and(|c| c.ends_with('*'));
            let any = any || (star && e.to_column.as_deref().is_some_and(|t| !t.ends_with('*')));
            let from_col = e.from_column.clone().map(|c| c.to_ascii_lowercase()).filter(|c| !c.ends_with('*')).unwrap_or_else(|| col.clone());
            match nodes.get(e.from.as_str()) {
                // A view the lineage expanded: on to the tables it reads.
                Some(n) if n.kind == NodeKind::Table && n.view => todo.push((e.from.clone(), from_col, any)),
                Some(n) if n.kind == NodeKind::Table => out.push((
                    n.name.clone(),
                    if any {
                        "?".into()
                    } else if e.from_column.as_deref().is_none_or(|c| c.ends_with('*')) {
                        "*".into()
                    } else {
                        from_col
                    },
                )),
                Some(_) => todo.push((e.from.clone(), from_col, any)),
                None => {}
            }
        }
    }
    (out, untraced)
}

/// Snowflake SQL that names a column by its place (`select $3 from t`).
fn positional_columns(sql: &str, kind: ConnectorKind) -> bool {
    kind == ConnectorKind::Snowflake
        && sql.contains('$')
        && databrain_connector_core::sql::code_text(sql, kind).as_bytes().windows(2).any(|w| w[0] == b'$' && w[1].is_ascii_digit())
}

/// Whether `sql` names any of `names` as a word (case-insensitive).
fn mentions_any(sql: &str, names: &[String]) -> bool {
    let words: HashSet<String> = sql.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| !w.is_empty()).map(str::to_ascii_lowercase).collect();
    names.iter().any(|n| words.contains(&n.to_ascii_lowercase())) || sql.contains('*')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::is_pii;
    use databrain_workspace::AiPolicy;

    /// Columns masked under `rules` (as a connection's PII settings), the way the tools ask.
    fn masked(kind: ConnectorKind, rules: &[&str], sql: &str, columns: &[&str]) -> Vec<bool> {
        let pol = AiPolicy { pii_columns: rules.iter().map(|r| r.to_string()).collect(), ..Default::default() };
        let rule_columns: Vec<String> = pol.pii_columns.iter().map(|p| p.rsplit('.').next().unwrap_or("").to_ascii_lowercase()).collect();
        let cols: Vec<String> = columns.iter().map(|c| c.to_string()).collect();
        masked_columns(sql, kind, &cols, &rule_columns, &|t, c| is_pii(&pol, t, c), &NO_VIEWS)
    }

    fn pg(rules: &[&str], sql: &str, columns: &[&str]) -> Vec<bool> {
        masked(ConnectorKind::Postgres, rules, sql, columns)
    }

    #[test]
    fn traces_sensitive_columns_through_the_sql() {
        let users = &["users.email"];
        assert_eq!(pg(users, "select email, name from users", &["email", "name"]), [true, false]);
        // Renamed, computed, aggregated: still the email.
        assert_eq!(pg(users, "select email as contact, name from users", &["contact", "name"]), [true, false]);
        assert_eq!(pg(users, "select lower(email) l, count(id) n from users group by 1", &["l", "n"]), [true, false]);
        // count(*) comes from no column: masked like anything not traced, as the SQL names email.
        assert_eq!(pg(users, "select lower(email) l, count(*) n from users group by 1", &["l", "n"]), [true, true]);
        assert_eq!(pg(users, "select max(u.email) m from public.users u", &["m"]), [true]);
        assert_eq!(pg(users, "select * from users", &["id", "email", "name"]), [false, true, false]);
        assert_eq!(pg(users, "select u.* from users u", &["id", "email"]), [false, true]);
        assert_eq!(pg(users, "with x as (select email as m from users) select m as k from x", &["k"]), [true]);
        assert_eq!(pg(users, "select k from (select email k from users) s", &["k"]), [true]);
        assert_eq!(pg(users, "select o.id, u.email as who from orders o join users u on u.id = o.user_id", &["id", "who"]), [false, true]);
        assert_eq!(pg(users, "select name from users union all select email from users", &["name"]), [true], "a union mixes the columns");
        // Used only to filter or join: the values are not in the result.
        assert_eq!(pg(users, "select id from users where email like '%@x.io'", &["id"]), [false]);
        // A rule for one table does not mask the same name elsewhere.
        assert_eq!(pg(users, "select email from leads", &["email"]), [false]);
        // Whole rows: every column of the table in one value.
        for sql in [
            "select row_to_json(u) j from users u",
            "select to_jsonb(users) j from users",
            "select u::text j from users u",
            "select u j from users u",
            "select json_agg(x) j from public.users as x",
            "select row_to_json(u.*) j from users u",
            "select row_to_json(s) j from (select email from users) s",
            "select o.id, row_to_json(c) j from orders o join users c on c.id = o.user_id",
        ] {
            assert_eq!(pg(users, sql, &["j"]), [true], "{sql}");
        }
        assert_eq!(pg(users, "select o.id, row_to_json(c) j from orders o join users c on c.id = o.user_id", &["id", "j"]), [false, true]);
        // A whole row of a table without rules stays visible.
        assert_eq!(pg(users, "select row_to_json(o) j from orders o", &["j"]), [false]);
        assert_eq!(pg(&["ssn"], "select row_to_json(p) j from people p", &["j"]), [true], "a table-less rule may be in any row");
        // A rule with a schema masks SQL that leaves the schema out.
        assert_eq!(pg(&["public.users.email"], "select email, name from users", &["email", "name"]), [true, false]);
        assert_eq!(pg(&["public.users.email"], "select u.email e from public.users u", &["e"]), [true]);
        assert_eq!(pg(&["public.users.email"], "select email from sales.users", &["email"]), [false]);
        // A rule without a table masks the column anywhere.
        assert_eq!(pg(&["ssn"], "select ssn as s, id from people", &["s", "id"]), [true, false]);
        // No rules: nothing masked.
        assert_eq!(pg(&[], "select email from users", &["email"]), [false]);
    }

    #[test]
    fn masks_what_lineage_traces_wrongly_or_in_part() {
        use ConnectorKind::*;
        let users = &["users.email"];
        // `* REPLACE`: `name` holds the emails.
        for kind in [Bigquery, Duckdb, Snowflake, Clickhouse] {
            assert_eq!(masked(kind, users, "select * replace (email as name) from users", &["id", "name"]), [false, true], "{kind:?}");
            assert_eq!(masked(kind, users, "select * replace (upper(name) as name) from users", &["id", "name"]), [false, false], "{kind:?}");
        }
        // `* RENAME` / `* EXCLUDE`.
        assert_eq!(masked(Snowflake, users, "select * rename (email as contact) from users", &["id", "contact"]), [false, true]);
        assert_eq!(masked(Duckdb, users, "select * exclude (email) from users", &["id", "name"]), [false, false]);
        // UNPIVOT: the listed columns' values end up in `val`.
        for kind in [Snowflake, Duckdb] {
            let sql = "select * from users unpivot (val for col in (email, name)) p";
            assert_eq!(masked(kind, users, sql, &["id", "col", "val"]), [false, false, true], "{kind:?}");
            let sql = "select * from users unpivot (val for col in (city, name)) p";
            assert_eq!(masked(kind, users, sql, &["id", "col", "val"]), [false, false, false], "{kind:?}");
        }
        // PIVOT over the masked column.
        let sql = "select * from (select id, kind, email from users) s pivot (max(email) for kind in ('a', 'b')) p";
        assert_eq!(masked(Snowflake, users, sql, &["id", "'a'", "'b'"]), [true, true, true]);
        // Table functions over a column.
        let sql = "select f.value from users u, lateral flatten(input => u.email) f";
        assert_eq!(masked(Snowflake, users, sql, &["value"]), [true]);
        let sql = "select f.value from users u, lateral flatten(input => u.tags) f";
        assert_eq!(masked(Snowflake, users, sql, &["value"]), [false]);
        // `*` over a table function read in part (`email` can't be placed:
        // two tables could have it): its columns are masked, the others not.
        let sql = "select * from orders o join users u on u.id = o.user_id, lateral flatten(input => o.tags || email) f";
        assert_eq!(masked(Snowflake, users, sql, &["VALUE"]), [true]);
        let sql = "select * from orders o join users u on u.id = o.user_id, lateral flatten(input => o.tags) f";
        assert_eq!(masked(Snowflake, users, sql, &["VALUE"]), [false]);
        // A PIVOT read in part, its columns named by the alias.
        let sql = "select a from (select * from orders o join users u on u.id = o.user_id) s pivot (max(email) for kind in ('a', 'b')) as p (id, a, b)";
        assert_eq!(masked(Snowflake, users, sql, &["a"]), [true]);
        let sql = "select p.a from orders o join users u on u.id = o.user_id pivot (max(o.amount) for o.kind in ('a', 'b')) as p (id, a, b)";
        assert_eq!(masked(Snowflake, users, sql, &["a"]), [false]);
        let sql = "select g.v from users u, lateral string_to_table(u.email, '@') as g(v)";
        assert_eq!(pg(users, sql, &["v"]), [true]);
        let sql = "select g.v from users u, lateral string_to_table(u.city, '@') as g(v)";
        assert_eq!(pg(users, sql, &["v"]), [false]);
        let sql = "select x from users u cross join lateral unnest(string_to_array(u.email, '@')) as x";
        assert_eq!(pg(users, sql, &["x"]), [true]);
        // Hive / Databricks LATERAL VIEW.
        let sql = "select t.tag from users u lateral view explode(split(u.email, '@')) t as tag";
        assert_eq!(masked(Databricks, users, sql, &["tag"]), [true]);
        let sql = "select t.tag from users u lateral view explode(u.tags) t as tag";
        assert_eq!(masked(Databricks, users, sql, &["tag"]), [false]);
        // SQL Server APPLY sees the tables before it.
        let sql = "select x.e from users u cross apply (select u.email as e) x";
        assert_eq!(masked(Mssql, users, sql, &["e"]), [true]);
        // Partly traced: `o.id` is placed, the bare `email` (two tables, columns unknown) is not.
        let sql = "select o.id || email as x, o.id from orders o join users u on u.id = o.user_id";
        assert_eq!(pg(users, sql, &["x", "id"]), [true, false]);
        let sql = "select o.id || note as x from orders o join users u on u.id = o.user_id";
        assert_eq!(pg(users, sql, &["x"]), [false], "it names no sensitive column");
        // A qualifier that is no source: a guess, not a trace.
        let sql = "select o.id, uu.email as x from orders o join users u on u.id = o.user_id";
        assert_eq!(pg(users, sql, &["id", "x"]), [false, true]);
    }

    #[test]
    fn fails_closed_when_the_sql_cannot_be_traced() {
        let users = &["users.email"];
        // Unparseable SQL that names a sensitive column: every column masked.
        assert_eq!(pg(users, "selec email frm users", &["a", "b"]), [true, true]);
        assert_eq!(pg(users, "selec name frm users", &["a"]), [false], "it names no sensitive column");
        // Not SQL (MongoDB): by name, or masked when the query mentions a sensitive column.
        assert_eq!(masked(ConnectorKind::Mongodb, users, "db.users.find({}, {email: 1})", &["_id", "email"]), [true, true]);
        assert_eq!(masked(ConnectorKind::Mongodb, &["ssn"], "db.people.find({})", &["_id", "ssn"]), [false, true]);
    }

    /// Tables read where the SQL doesn't name them as tables: `TABLE t`,
    /// `IDENTIFIER('…')`, functions that read a table named in a string or
    /// run SQL from text, another query's results. Masked by the table they
    /// name, or all of it when that can't be told; other SQL keeps its columns.
    #[test]
    fn tables_named_outside_the_from_clause_are_masked() {
        let users = &["users.email"];
        assert_eq!(pg(users, "table users", &["id", "email"]), [false, true]);
        assert_eq!(pg(users, "table public.users", &["id", "email"]), [false, true]);
        assert!(pg(users, "select id, email from leads union table users", &["id", "email"])[1]);
        assert!(pg(users, "with x as (table users) select * from x", &["id", "email"])[1]);
        assert_eq!(pg(users, "table leads", &["id", "email"]), [false, false], "another table");
        // Postgres functions that read tables by name or run SQL text.
        for sql in [
            "select table_to_xml('users', true, false, '') as x",
            "select table_to_xml_and_xmlschema('public.users', true, false, '') as x",
            "select query_to_xml('select * from users', true, false, '') as x",
            "select cursor_to_xml('c', 10, true, false, '') as x",
            "select database_to_xml(true, false, '') as x",
            "select * from ts_stat('select tsv from users') as x",
        ] {
            assert_eq!(pg(users, sql, &["x"]), [true], "{sql}");
        }
        assert_eq!(pg(users, "select xmlelement(name a, id) as x from leads", &["x"]), [false]);
        // Snowflake and Databricks IDENTIFIER: the table it names, or everything.
        let pay = &["hr.pay.ssn"];
        for kind in [ConnectorKind::Snowflake, ConnectorKind::Databricks] {
            assert_eq!(masked(kind, pay, "select ssn from identifier('hr.pay')", &["ssn"]), [true], "{kind:?}");
            assert_eq!(masked(kind, pay, "select ssn as x, id from identifier('hr.pay')", &["x", "id"]), [true, false], "{kind:?}");
            assert_eq!(masked(kind, pay, "select ssn as x from identifier('sales.orders')", &["x"]), [false], "{kind:?}");
        }
        assert_eq!(masked(ConnectorKind::Snowflake, pay, "select $1 as a, $2 as b from identifier($t)", &["a", "b"]), [true, true]);
        // Snowflake: another query's results, and query texts.
        assert_eq!(masked(ConnectorKind::Snowflake, pay, "select $1 as a from table(result_scan(last_query_id()))", &["a"]), [true]);
        assert_eq!(masked(ConnectorKind::Snowflake, pay, "select query_text from table(information_schema.query_history())", &["query_text"]), [true]);
        assert_eq!(masked(ConnectorKind::Snowflake, pay, "select id from sales.orders", &["id"]), [false]);
    }

    /// Postgres `ONLY` and one-part `TABLE t`, which sqlparser reads wrong
    /// (`TABLE only users` as a table `only`), are traced to their table.
    #[test]
    fn only_and_one_part_table_bodies_are_masked() {
        let users = &["users.email"];
        // A union takes `users`' columns by place, which aren't known here: any may be the email.
        assert_eq!(pg(users, "select 1 as id, 'x' as contact union all table only users", &["id", "contact"]), [true, true]);
        assert_eq!(pg(users, "select 1 as id, 'x' as contact union all table users", &["id", "contact"]), [true, true]);
        assert_eq!(pg(users, "table only users", &["id", "email"]), [false, true]);
        assert_eq!(pg(users, "select * from only users", &["id", "email", "name"]), [false, true, false]);
        assert_eq!(pg(users, "select u.email as c from only public.users u", &["c"]), [true]);
        assert_eq!(pg(users, "with x as (table users) select email as c from x", &["c"]), [true]);
        // A union takes columns by place: users' first or second may be the email.
        assert_eq!(pg(users, "select 1 as x, 'y' as id union all select * from users", &["x", "id"]), [true, true]);
        assert_eq!(pg(users, "select 1 as x, 'y' as id union all select * from (select * from users) s", &["x", "id"]), [true, true]);
        // `x` is leads' first column, which has no rule; `id` isn't traced past the `*` (masked, as `*` may be anything).
        assert_eq!(pg(users, "select 1 as x, 'y' as id union all select * from leads", &["x", "id"]), [false, true]);
        // What doesn't come from the ruled column keeps its values.
        assert_eq!(pg(users, "select name from only users", &["name"]), [false]);
        assert_eq!(pg(users, "select id, name from only users union all select id, name from leads", &["id", "name"]), [false, false]);
        assert_eq!(pg(users, "table only leads", &["id", "email"]), [false, false]);
    }

    /// Snowflake's `TABLE('hr.pay')` is that table; a variable there could
    /// be any; `$3` is a column by its place, which can't be traced.
    /// Databricks `table_changes` and ClickHouse `dictionary` read a table
    /// named in text: all they return is masked.
    #[test]
    fn table_literals_positions_and_text_named_tables_are_masked() {
        let pay = &["hr.pay.ssn"];
        let sf = |sql: &str, cols: &[&str]| masked(ConnectorKind::Snowflake, pay, sql, cols);
        assert_eq!(sf("select ssn from table('hr.pay')", &["ssn"]), [true]);
        assert_eq!(sf("select ssn as x, id from table('hr.pay')", &["x", "id"]), [true, false]);
        assert_eq!(sf("select $3 as x from table('hr.pay')", &["x"]), [true]);
        assert_eq!(sf("select $3 as x from hr.pay", &["x"]), [true]);
        assert_eq!(sf("select $1 as a, $2 as b from table($t)", &["a", "b"]), [true, true]);
        assert_eq!(sf("select ssn as x from table('sales.orders')", &["x"]), [false]);
        assert_eq!(sf("select id, '$3' as s from sales.orders", &["id", "s"]), [false, false], "a string, not a position");
        let all = |kind, sql: &str| masked(kind, pay, sql, &["a", "b"]);
        assert_eq!(all(ConnectorKind::Databricks, "select id as a, name as b from table_changes('hr.pay', 0)"), [true, true]);
        assert_eq!(all(ConnectorKind::Clickhouse, "select id as a, name as b from dictionary('hr.pay_dict')"), [true, true]);
        assert_eq!(all(ConnectorKind::Databricks, "select id as a, name as b from sales.orders"), [false, false]);
    }

    /// MongoDB: the shell reads escapes in strings and names (`"$\u0065mail"`
    /// is `$email`), and `$getField` names a field at run time; masking
    /// reads the text decoded, and masks everything a computed name could reach.
    #[test]
    fn escaped_or_computed_mongodb_field_names_are_masked() {
        databrain_connector_core::language::set_mongo_analyzer(databrain_connector_mongodb::analyze);
        let users = &["users.email"];
        let mg = |cmd: &str, cols: &[&str]| masked(ConnectorKind::Mongodb, users, cmd, cols);
        assert_eq!(mg(r#"db.users.find({}, {x: "$\u0065mail"})"#, &["_id", "x"]), [true, true]);
        assert_eq!(mg(r#"db.users.aggregate([{$project: {x: "$\x65mail"}}])"#, &["_id", "x"]), [true, true]);
        assert_eq!(mg(r#"db.users.aggregate([{$project: {x: "\u0024\u0024ROOT"}}])"#, &["_id", "x"]), [true, true]);
        assert_eq!(mg(r#"db.users.aggregate([{$project: {x: {$getField: {$concat: ["em", "ail"]}}}}])"#, &["_id", "x"]), [true, true]);
        assert_eq!(mg(r#"db.users.aggregate([{$project: {x: {$objectToArray: "$profile"}}}])"#, &["_id", "x"]), [true, true]);
        // Allowed: plain fields, escapes that spell nothing ruled, other collections.
        assert_eq!(mg(r#"db.users.find({}, {x: "$n\u0061me"})"#, &["_id", "x"]), [false, false]);
        assert_eq!(mg(r#"db.leads.aggregate([{$project: {x: {$getField: {$concat: ["em", "ail"]}}}}])"#, &["_id", "x"]), [false, false]);
        assert_eq!(mg("db.users.find({}, {name: 1})", &["_id", "name"]), [false, false]);
    }

    #[test]
    fn table_rules_mask_mongodb_results() {
        // As in the app: the MongoDB shell parser tells which collections a command uses.
        databrain_connector_core::language::set_mongo_analyzer(databrain_connector_mongodb::analyze);
        let users = &["users.email"];
        // The rule names a collection: its column is masked without being named in the query.
        assert_eq!(masked(ConnectorKind::Mongodb, users, "db.users.find({})", &["_id", "email", "name"]), [false, true, false]);
        assert_eq!(masked(ConnectorKind::Mongodb, users, "db.getSiblingDB('crm').getCollection('users').find({})", &["email"]), [true]);
        assert_eq!(masked(ConnectorKind::Mongodb, users, r#"{"find": "users", "filter": {}}"#, &["email"]), [true]);
        assert_eq!(masked(ConnectorKind::Mongodb, users, "db.users.find({})", &["contact.email"]), [true], "nested field");
        // Another collection's column of the same name is not masked.
        assert_eq!(masked(ConnectorKind::Mongodb, users, "db.leads.find({})", &["email"]), [false]);
        assert_eq!(masked(ConnectorKind::Mongodb, users, "db.users.aggregate([{$match: {}}])", &["email"]), [true]);
        // Collections that can't be told: masked by the rule's column name (fail closed).
        assert_eq!(masked(ConnectorKind::Mongodb, users, "db.runCommand({ping: 1})", &["email", "ok"]), [true, false]);
    }

    #[test]
    fn whole_documents_of_mongodb_collections_with_rules_are_masked() {
        databrain_connector_core::language::set_mongo_analyzer(databrain_connector_mongodb::analyze);
        let users = &["users.email"];
        // A document of `users` under another name: one JSON cell holding `email`.
        for cmd in [
            "db.orders.aggregate([{$lookup: {from: 'users', localField: 'uid', foreignField: '_id', as: 'u'}}])",
            "db.users.aggregate([{$project: {x: '$$ROOT'}}])",
            "db.users.aggregate([{$group: {_id: null, all: {$push: '$$ROOT'}}}])",
            "db.users.aggregate([{$facet: {all: []}}])",
            "db.orders.aggregate([{$graphLookup: {from: 'users', startWith: '$uid', connectFromField: 'ref', connectToField: '_id', as: 'u'}}])",
        ] {
            assert_eq!(masked(ConnectorKind::Mongodb, users, cmd, &["_id", "u"]), [true, true], "{cmd}");
        }
        // Collections without rules keep their columns.
        assert_eq!(masked(ConnectorKind::Mongodb, users, "db.orders.aggregate([{$project: {x: '$$ROOT'}}])", &["_id", "x"]), [false, false]);
        assert_eq!(
            masked(
                ConnectorKind::Mongodb,
                users,
                "db.orders.aggregate([{$lookup: {from: 'items', localField: 'iid', foreignField: '_id', as: 'i'}}])",
                &["_id", "i"]
            ),
            [false, false]
        );
    }

    /// Views: a rule on a table masks what a view gives of it (under any
    /// name, through a view of a view); a view whose definition isn't known
    /// is masked whole; what the view takes from elsewhere isn't masked.
    #[test]
    fn rules_follow_tables_through_views() {
        let defs = |parts: &[String]| -> Option<databrain_lineage::CatalogTable> {
            let name = parts.last()?.as_str();
            let (schema, cols, sql) = match name {
                "v_users" => ("public", vec!["id", "contact"], Some("CREATE VIEW public.v_users AS SELECT id, email AS contact FROM public.users")),
                "v_top" => ("public", vec!["who"], Some("select contact as who from public.v_users")),
                "v_secret" => ("public", vec!["id", "contact"], None),
                // Views of another schema whose definitions name tables and
                // views on the search path bare (as pg_get_viewdef writes them).
                "r_contact" => ("reporting", vec!["contact"], Some("SELECT users.email AS contact FROM users")),
                "r_name" => ("reporting", vec!["who"], Some("SELECT users.name AS who FROM users")),
                "r_users" => ("reporting", vec!["c"], Some("SELECT v_users.contact AS c FROM v_users")),
                "r_secret" => ("reporting", vec!["c"], Some("SELECT v_secret.contact AS c FROM v_secret")),
                _ => return None,
            };
            if parts.len() > 1 && !parts[parts.len() - 2].eq_ignore_ascii_case(schema) {
                return None;
            }
            Some(databrain_lineage::CatalogTable {
                name: format!("{schema}.{name}"),
                columns: cols.into_iter().map(String::from).collect(),
                view_sql: sql.map(String::from),
            })
        };
        let opaque = |t: &str| t.eq_ignore_ascii_case("public.v_secret");
        let views = Views { catalog: &defs, opaque: &opaque };
        let pol = AiPolicy { pii_columns: vec!["public.users.email".into()], ..Default::default() };
        let check = |sql: &str, cols: &[&str]| {
            let cols: Vec<String> = cols.iter().map(|c| c.to_string()).collect();
            masked_columns(sql, ConnectorKind::Postgres, &cols, &["email".to_string()], &|t, c| is_pii(&pol, t, c), &views)
        };
        // Refused: the email through a view, renamed, and through a view of it.
        assert_eq!(check("select id, contact from v_users", &["id", "contact"]), [false, true]);
        assert_eq!(check("select * from public.v_users", &["id", "contact"]), [false, true]);
        assert_eq!(check("select upper(who) as w from v_top", &["w"]), [true]);
        // A view it can't see into: all of it.
        assert_eq!(check("select id, contact from v_secret", &["id", "contact"]), [true, true]);
        // A view of another schema: its bare names are on the search path,
        // not its schema's (Postgres), so the rule on public.users applies.
        assert_eq!(check("select contact from reporting.r_contact", &["contact"]), [true]);
        assert_eq!(check("select c from reporting.r_users", &["c"]), [true]);
        assert_eq!(check("select c from reporting.r_secret", &["c"]), [true]);
        assert_eq!(check("select who from reporting.r_name", &["who"]), [false]);
        // Several schemas on the search path: a bare table may be any of
        // theirs, so the rule on public.users applies.
        assert_eq!(check("set search_path to analytics, public; select email from users", &["email"]), [true]);
        assert_eq!(check("set search_path to analytics, public; select name from users", &["name"]), [false]);
        // Allowed: what doesn't come from the ruled column, and other tables.
        assert_eq!(check("select id from v_users", &["id"]), [false]);
        assert_eq!(check("select id, name from public.orders", &["id", "name"]), [false, false]);
        // Without the view's definition (no catalog), the renamed column would pass.
        let pol2 = &pol;
        let none = masked_columns(
            "select contact from v_users",
            ConnectorKind::Postgres,
            &["contact".into()],
            &["email".to_string()],
            &|t, c| is_pii(pol2, t, c),
            &NO_VIEWS,
        );
        assert_eq!(none, [false], "what this change fixes");
    }
}
