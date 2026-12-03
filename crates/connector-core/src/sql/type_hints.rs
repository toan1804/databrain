//! Query hints from column types, for a statement that runs slowly:
//!
//! - **Slow types in the select list** (Oracle): XMLTYPE, LOBs, LONG,
//!   objects, SDO_GEOMETRY, ANYDATA, collections, native JSON and BFILE
//!   values come back as locators or object images the driver reads one
//!   value at a time. The hint converts each to text in SQL
//!   (`XMLSERIALIZE(CONTENT t.doc AS CLOB)`, `DBMS_LOB.SUBSTR(c, 1000, 1)`…),
//!   expanding `*` into the table's columns when it has to.
//! - **Filters that convert the column** (Oracle, MySQL, SQL Server): a
//!   text column compared with a number (`recid = 123`) is converted on
//!   every row, so an index on it can't be used. The hint quotes the
//!   number. A number column compared with text is fine on all three (the
//!   literal is converted) and gets no hint. Oracle DATE / TIMESTAMP
//!   columns compared with text depend on the session's date format: the
//!   hint writes a DATE / TIMESTAMP literal. SQL Server: a `varchar`
//!   column compared with `N'…'` is converted to `nvarchar`.
//!
//! Column types come from the caller (the explorer cache, a description,
//! the result's columns); a column whose type isn't known gets no hint.
//! Nothing here runs per keystroke: the app asks once a statement has run
//! past the slow-query threshold.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use sqlparser::ast::{
    BinaryOperator, Expr, Ident, JoinConstraint, JoinOperator, Query, SelectItem, SelectItemQualifiedWildcardKind, SetExpr, Spanned, Statement, TableFactor,
    TableWithJoins, UnaryOperator, Value,
};
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Location, Span};

use super::dialect_for;
use crate::tables::{TableName, table_refs};
use crate::types::ConnectorKind;

/// A column and its type as the database names it (`VARCHAR2(20)`, `XMLTYPE`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
pub struct TypedColumn {
    pub name: String,
    pub data_type: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ts_rs::TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum TypeHintKind {
    /// A selected column of a type that is slow to fetch.
    SlowType,
    /// A filter that converts the column on every row (no index).
    Conversion,
    /// An Oracle date compared with text (the session's date format decides).
    DateText,
}

#[derive(Debug, Clone, PartialEq, Serialize, ts_rs::TS)]
#[ts(export)]
pub struct TypeHint {
    pub kind: TypeHintKind,
    /// Range in the statement as written, in UTF-16 code units (what the
    /// editor counts); `0..0` when it can't be placed.
    pub from: usize,
    pub to: usize,
    pub column: String,
    pub data_type: String,
    pub message: String,
    /// What the range becomes (shown with the hint), when there is a fix.
    #[ts(optional)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, ts_rs::TS)]
#[ts(export)]
pub struct TypeHints {
    pub hints: Vec<TypeHint>,
    /// The statement as written with every fix applied (the hint's
    /// "Rewrite"), when there is any.
    #[ts(optional)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rewrite: Option<String>,
}

/// Do these hints apply to `kind` at all? (Postgres refuses `text = int`;
/// the others aren't checked.)
pub fn type_hints_supported(kind: ConnectorKind) -> bool {
    matches!(kind, ConnectorKind::Oracle | ConnectorKind::Mysql | ConnectorKind::Mssql)
}

/// The tables a statement reads, as written (to look their columns up).
pub fn tables_read(sql: &str, kind: ConnectorKind) -> Vec<TableName> {
    table_refs(sql, kind).reads
}

/// Key of a table name as written, for the `tables` map of [`type_hints`].
pub fn table_key(parts: &[String]) -> String {
    parts.iter().map(|p| p.to_lowercase()).collect::<Vec<_>>().join(".")
}

/// Hints for one statement. `written` is the statement as in the editor
/// (positions and the rewrite are in it); `bound` the statement as run
/// (parameters replaced by their values), when different. `tables` holds
/// the columns of the tables it reads, by [`table_key`]; `result` the
/// result's columns when its first rows arrived.
pub fn type_hints(written: &str, bound: Option<&str>, kind: ConnectorKind, tables: &HashMap<String, Vec<TypedColumn>>, result: &[TypedColumn]) -> TypeHints {
    if !type_hints_supported(kind) {
        return TypeHints::default();
    }
    let bound = bound.filter(|b| *b != written);
    let Some(mut w) = Analysis::run(written, kind, tables, result) else {
        // Parameters written in a way the parser can't read: hints from the
        // statement as run, without positions or a rewrite.
        let Some(b) = bound.and_then(|b| Analysis::run(b, kind, tables, result)) else { return TypeHints::default() };
        let hints = b.found.into_iter().map(|f| TypeHint { from: 0, to: 0, fix: None, ..f.hint }).collect();
        return TypeHints { hints, rewrite: None };
    };
    // `recid = :id` with :id given as a number: told from the statement as run.
    if let Some(b) = bound.and_then(|b| Analysis::run(b, kind, tables, result)) {
        let mut numbers = b.number_filters;
        for p in std::mem::take(&mut w.param_filters) {
            if let Some(i) = numbers.iter().position(|n| n.0 == p.key) {
                let (_, value) = numbers.remove(i);
                let message = format!(
                    "{}: the parameter {} is given as a number ({value}) and {} is {}, so {}. Give the parameter as text ('{value}').",
                    p.column,
                    p.placeholder,
                    p.column,
                    p.data_type,
                    converts_column(kind, &p.column),
                );
                w.found.push(Found {
                    hint: TypeHint {
                        kind: TypeHintKind::Conversion,
                        from: p.range.0,
                        to: p.range.1,
                        column: p.column,
                        data_type: p.data_type,
                        message,
                        fix: None,
                    },
                    edits: vec![],
                });
            }
        }
    }
    w.finish(written)
}

// ------------------------------------------------------------------ types

/// What a column's type is, for the checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    /// Character data; `unicode`: SQL Server `nvarchar` / `nchar` / `ntext`.
    Text {
        unicode: bool,
    },
    Date,
    Timestamp,
    Other,
}

fn base_type(t: &str) -> String {
    let t = t.trim().to_ascii_lowercase();
    t.split('(').next().unwrap_or("").trim().to_string()
}

fn class_of(kind: ConnectorKind, data_type: &str) -> Class {
    let b = base_type(data_type);
    match kind {
        ConnectorKind::Oracle => match b.as_str() {
            "varchar2" | "nvarchar2" | "char" | "nchar" | "varchar" => Class::Text { unicode: false },
            "date" => Class::Date,
            _ if b.starts_with("timestamp") => Class::Timestamp,
            _ => Class::Other,
        },
        ConnectorKind::Mysql => match b.as_str() {
            "varchar" | "char" | "tinytext" | "text" | "mediumtext" | "longtext" => Class::Text { unicode: false },
            _ => Class::Other,
        },
        ConnectorKind::Mssql => match b.as_str() {
            "varchar" | "char" | "text" => Class::Text { unicode: false },
            "nvarchar" | "nchar" | "ntext" => Class::Text { unicode: true },
            _ => Class::Other,
        },
        _ => Class::Other,
    }
}

/// An Oracle type slow to fetch, and how to select it as text instead.
struct Slow {
    /// Why it is slow.
    why: &'static str,
    /// The expression that reads it as text (`{}` = the column), if any.
    convert: Option<&'static str>,
    /// More advice after the fix.
    note: &'static str,
}

/// `from_catalog`: the type is the catalog's (ALL_TAB_COLUMNS), where any
/// name that isn't a built-in type is an object or collection type. A
/// driver's names for result columns vary, so there only known ones count.
fn slow_type(data_type: &str, from_catalog: bool) -> Option<Slow> {
    let up = data_type.trim().to_ascii_uppercase();
    let (owner, name) = match up.rsplit_once('.') {
        Some((o, n)) => (Some(o.trim_matches('"').to_string()), n.trim_matches('"').to_string()),
        None => (None, up.clone()),
    };
    let base = name.split('(').next().unwrap_or("").trim().to_string();
    const LOB: &str = "LOB values come back as locators: the driver reads each value with extra round trips, so rows arrive a few at a time";
    const OBJECT: &str =
        "object values come back as object images the driver decodes one by one (or the server turns into text), with extra round trips per row";
    Some(match base.as_str() {
        "XMLTYPE" | "XML" => Slow {
            why: "XMLTYPE values come back as XML objects (stored as LOBs) the driver reads one value at a time, with extra round trips per row",
            convert: Some("XMLSERIALIZE(CONTENT {} AS CLOB)"),
            note: " When every document is shorter than 4,000 bytes, AS VARCHAR2(4000) is faster still (a longer one fails with ORA-19011).",
        },
        "CLOB" | "NCLOB" => Slow {
            why: LOB,
            convert: Some("DBMS_LOB.SUBSTR({}, 1000, 1)"),
            note: " This reads the first 1,000 characters as VARCHAR2 (1,000 fits the 4,000-byte limit in any character set); keep the column when you need whole values, and fetch fewer rows.",
        },
        "BLOB" => Slow {
            why: LOB,
            convert: Some("DBMS_LOB.SUBSTR({}, 2000, 1)"),
            note: " This reads the first 2,000 bytes as RAW; DBMS_LOB.GETLENGTH(column) gives only the size.",
        },
        "LONG" | "LONG RAW" => Slow {
            why: "LONG values are streamed piece by piece and stop the driver from fetching rows in batches (one row per round trip)",
            convert: None,
            note: " A LONG can't be converted in a query: leave it out of the select list, or change the column to CLOB / BLOB (ALTER TABLE … MODIFY (column CLOB)).",
        },
        "BFILE" => Slow {
            why: "each BFILE value is read from a file on the database server",
            convert: None,
            note: " Leave it out of the select list, or select only its size (DBMS_LOB.GETLENGTH(column)).",
        },
        "SDO_GEOMETRY" => Slow { why: OBJECT, convert: Some("SDO_UTIL.TO_WKTGEOMETRY({})"), note: " This reads the geometry as WKT text (a CLOB)." },
        "JSON" => Slow {
            why: "native JSON values come back in Oracle's binary JSON format, decoded value by value",
            convert: Some("JSON_SERIALIZE({} RETURNING CLOB)"),
            note: "",
        },
        "ANYDATA" | "ANYTYPE" | "ANYDATASET" => Slow {
            why: OBJECT,
            convert: None,
            note: " Select what it holds with its methods (e.g. column.GETTYPENAME(), ANYDATA.ACCESSVARCHAR2(column)) or leave it out.",
        },
        _ if is_builtin(&base) => return None,
        // Object, VARRAY, nested table or REF types.
        _ if from_catalog || owner.is_some() => Slow {
            why: OBJECT,
            convert: None,
            note: " Select the attributes you need (alias.column.attribute) or a collection's elements with TABLE(), or leave it out.",
        },
        _ => return None,
    })
}

fn is_builtin(base: &str) -> bool {
    matches!(
        base,
        "VARCHAR2"
            | "NVARCHAR2"
            | "CHAR"
            | "NCHAR"
            | "VARCHAR"
            | "NUMBER"
            | "FLOAT"
            | "BINARY_FLOAT"
            | "BINARY_DOUBLE"
            | "INTEGER"
            | "INT"
            | "SMALLINT"
            | "DECIMAL"
            | "REAL"
            | "DOUBLE PRECISION"
            | "DATE"
            | "RAW"
            | "ROWID"
            | "UROWID"
            | "BOOLEAN"
            | "VECTOR"
            | "MLSLABEL"
            | "UNDEFINED"
            | ""
    ) || base.starts_with("TIMESTAMP")
        || base.starts_with("INTERVAL")
}

fn converts_column(kind: ConnectorKind, col: &str) -> String {
    match kind {
        ConnectorKind::Oracle => format!(
            "Oracle compares TO_NUMBER({col}): it converts every row's value, can't use an index on {col}, and fails (ORA-01722) on a value that isn't a number"
        ),
        ConnectorKind::Mssql => format!(
            "SQL Server converts every row's {col} to a number (CONVERT_IMPLICIT; the number's type ranks higher): it scans instead of seeking an index on {col}, and fails on a value that isn't a number"
        ),
        _ => format!("MySQL compares them as numbers: it converts every row's {col} and can't use an index on it"),
    }
}

// --------------------------------------------------------------- analysis

/// A byte range replaced by text.
#[derive(Debug, Clone)]
struct Edit {
    from: usize,
    to: usize,
    text: String,
}

/// A hint (byte offsets until [`Analysis::finish`]) and the edits of its fix.
struct Found {
    hint: TypeHint,
    edits: Vec<Edit>,
}

/// `col = :p` on a text column, in the statement as written.
struct ParamFilter {
    key: String,
    range: (usize, usize),
    column: String,
    data_type: String,
    placeholder: String,
}

/// A table (or subquery) of a FROM, and what it is called in the query.
struct Rel {
    /// Alias, else the table name's last part.
    name: String,
    /// Table key, when it is a table.
    key: Option<String>,
    /// How to qualify its columns (its alias or name, as written).
    qualifier: String,
    columns: Option<Vec<TypedColumn>>,
}

struct Analysis<'a> {
    kind: ConnectorKind,
    text: &'a str,
    lines: Vec<usize>,
    tables: &'a HashMap<String, Vec<TypedColumn>>,
    result: &'a [TypedColumn],
    /// CTE names in scope (not tables).
    ctes: Vec<String>,
    found: Vec<Found>,
    param_filters: Vec<ParamFilter>,
    /// Text columns compared with a number: (column key, the number), in order.
    number_filters: Vec<(String, String)>,
}

/// The value a column is compared with.
enum Lit {
    Number(String, Span),
    Text { value: String, national: bool, span: Span },
    Param(String, Span),
}

fn lit_of(e: &Expr) -> Option<Lit> {
    match e {
        Expr::Value(v) => match &v.value {
            Value::Number(n, _) => Some(Lit::Number(n.clone(), v.span)),
            Value::SingleQuotedString(s) => Some(Lit::Text { value: s.clone(), national: false, span: v.span }),
            Value::NationalStringLiteral(s) => Some(Lit::Text { value: s.clone(), national: true, span: v.span }),
            Value::Placeholder(p) => Some(Lit::Param(p.clone(), v.span)),
            _ => None,
        },
        Expr::UnaryOp { op: UnaryOperator::Minus, expr } => match expr.as_ref() {
            Expr::Value(v) => match &v.value {
                Value::Number(n, _) => Some(Lit::Number(format!("-{n}"), v.span)),
                _ => None,
            },
            _ => None,
        },
        Expr::Nested(inner) => lit_of(inner),
        _ => None,
    }
}

fn col_of(e: &Expr) -> Option<(Option<&Ident>, &Ident)> {
    match e {
        Expr::Identifier(i) => Some((None, i)),
        Expr::CompoundIdentifier(parts) if parts.len() >= 2 => Some((parts.get(parts.len() - 2), parts.last()?)),
        _ => None,
    }
}

fn ident_eq(written: &Ident, name: &str) -> bool {
    if written.quote_style.is_some() { written.value == name } else { written.value.eq_ignore_ascii_case(name) }
}

/// An Oracle identifier for `name`: bare when Oracle would read it back
/// as the same name, else quoted.
fn oracle_ident(name: &str) -> String {
    let mut ch = name.chars();
    let plain = ch.next().is_some_and(|c| c.is_ascii_uppercase()) && ch.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || matches!(c, '_' | '$' | '#'));
    if plain { name.to_string() } else { format!("\"{}\"", name.replace('"', "\"\"")) }
}

fn comparison(op: &BinaryOperator) -> Option<bool> {
    // Some(true): equality (quoting keeps the meaning); Some(false): order.
    match op {
        BinaryOperator::Eq | BinaryOperator::NotEq => Some(true),
        BinaryOperator::Lt | BinaryOperator::LtEq | BinaryOperator::Gt | BinaryOperator::GtEq => Some(false),
        _ => None,
    }
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

impl<'a> Analysis<'a> {
    fn run(text: &'a str, kind: ConnectorKind, tables: &'a HashMap<String, Vec<TypedColumn>>, result: &'a [TypedColumn]) -> Option<Self> {
        let statements = Parser::parse_sql(dialect_for(kind).as_ref(), text).ok()?;
        let [statement] = statements.as_slice() else { return None };
        let mut lines = vec![0];
        lines.extend(text.match_indices('\n').map(|(i, _)| i + 1));
        let mut a = Analysis { kind, text, lines, tables, result, ctes: vec![], found: vec![], param_filters: vec![], number_filters: vec![] };
        match statement {
            Statement::Query(q) => a.query(q, &[], true),
            Statement::Update(u) => {
                let mut rels = vec![];
                a.from(std::slice::from_ref(&u.table), &[], &mut rels);
                if let Some(e) = &u.selection {
                    a.filter(e, &[rels]);
                }
            }
            Statement::Delete(d) => {
                let from = match &d.from {
                    sqlparser::ast::FromTable::WithFromKeyword(t) | sqlparser::ast::FromTable::WithoutKeyword(t) => t,
                };
                let mut rels = vec![];
                a.from(from, &[], &mut rels);
                if let Some(e) = &d.selection {
                    a.filter(e, &[rels]);
                }
            }
            Statement::Insert(i) => {
                if let Some(q) = &i.source {
                    a.query(q, &[], false);
                }
            }
            _ => {}
        }
        Some(a)
    }

    /// Byte offset of a parser location (line and column count characters).
    fn offset(&self, l: Location) -> Option<usize> {
        let start = *self.lines.get((l.line as usize).checked_sub(1)?)?;
        let col = (l.column as usize).checked_sub(1)?;
        let rest = &self.text[start..];
        Some(start + rest.char_indices().nth(col).map_or(rest.len(), |(i, _)| i))
    }

    fn range(&self, s: Span) -> Option<(usize, usize)> {
        let (a, b) = (self.offset(s.start)?, self.offset(s.end)?);
        (a < b).then_some((a, b))
    }

    /// A number's range; a negative one's starts at its minus sign (the
    /// parser's span is the digits').
    fn number_range(&self, n: &str, s: Span) -> Option<(usize, usize)> {
        let (a, b) = self.range(s)?;
        if !n.starts_with('-') {
            return Some((a, b));
        }
        let before = self.text[..a].trim_end();
        before.ends_with('-').then(|| (before.len() - 1, b))
    }

    fn src(&self, s: Span) -> Option<&'a str> {
        let (a, b) = self.range(s)?;
        Some(&self.text[a..b])
    }

    fn finish(self, written: &str) -> TypeHints {
        let utf16 = |b: usize| written[..b].encode_utf16().count();
        let mut edits: Vec<Edit> = self.found.iter().flat_map(|f| f.edits.iter().cloned()).collect();
        edits.sort_by_key(|e| (e.from, e.to));
        // Overlapping fixes (the same `*` twice): the first one stands.
        let mut kept: Vec<Edit> = Vec::new();
        for e in edits {
            if kept.last().is_none_or(|k| e.from >= k.to) {
                kept.push(e);
            }
        }
        let rewrite = (!kept.is_empty()).then(|| {
            let mut out = written.to_string();
            for e in kept.iter().rev() {
                out.replace_range(e.from..e.to, &e.text);
            }
            out
        });
        let mut found = self.found;
        found.sort_by_key(|f| f.hint.from);
        let hints = found.into_iter().map(|f| TypeHint { from: utf16(f.hint.from), to: utf16(f.hint.to), ..f.hint }).collect();
        TypeHints { hints, rewrite }
    }

    // ---- walking

    fn query(&mut self, q: &Query, outer: &[Vec<Rel>], top: bool) {
        let ctes_before = self.ctes.len();
        if let Some(w) = &q.with {
            for c in &w.cte_tables {
                self.query(&c.query, outer, false);
                self.ctes.push(c.alias.name.value.to_lowercase());
            }
        }
        self.set_expr(&q.body, outer, top);
        self.ctes.truncate(ctes_before);
    }

    fn set_expr(&mut self, body: &SetExpr, outer: &[Vec<Rel>], top: bool) {
        match body {
            SetExpr::Select(s) => {
                let mut rels = vec![];
                self.from(&s.from, outer, &mut rels);
                let mut scope: Vec<&[Rel]> = outer.iter().map(Vec::as_slice).collect();
                scope.push(&rels);
                let conds: Vec<&Expr> = s.from.iter().flat_map(|t| t.joins.iter().filter_map(|j| join_on(&j.join_operator))).collect();
                for e in conds.into_iter().chain(s.selection.as_ref()).chain(s.having.as_ref()) {
                    self.filter_in(e, &scope);
                }
                if top && self.kind == ConnectorKind::Oracle {
                    self.projection(&s.projection, &rels);
                }
            }
            SetExpr::Query(q) => self.query(q, outer, top),
            SetExpr::SetOperation { left, right, .. } => {
                self.set_expr(left, outer, false);
                self.set_expr(right, outer, false);
            }
            _ => {}
        }
    }

    /// The relations of a FROM; subqueries in it are walked too.
    fn from(&mut self, from: &[TableWithJoins], outer: &[Vec<Rel>], rels: &mut Vec<Rel>) {
        for t in from {
            self.factor(&t.relation, outer, rels);
            for j in &t.joins {
                self.factor(&j.relation, outer, rels);
            }
        }
    }

    fn factor(&mut self, f: &TableFactor, outer: &[Vec<Rel>], rels: &mut Vec<Rel>) {
        match f {
            TableFactor::Table { name, alias, args: None, .. } => {
                let parts = crate::tables::name_of(name).unwrap_or_default();
                let last = parts.last().cloned().unwrap_or_default();
                let cte = parts.len() == 1 && self.ctes.contains(&last.to_lowercase());
                let key = (!cte && !parts.is_empty()).then(|| table_key(&parts));
                let columns = key.as_ref().and_then(|k| self.tables.get(k)).cloned();
                let qualifier = match alias {
                    Some(a) => a.name.to_string(),
                    None => self.src(name.span()).map_or_else(|| name.to_string(), str::to_string),
                };
                rels.push(Rel { name: alias.as_ref().map_or(last, |a| a.name.value.clone()), key, qualifier, columns });
            }
            TableFactor::Derived { subquery, alias, .. } => {
                self.query(subquery, outer, false);
                let name = alias.as_ref().map(|a| a.name.value.clone()).unwrap_or_default();
                rels.push(Rel { qualifier: alias.as_ref().map(|a| a.name.to_string()).unwrap_or_default(), name, key: None, columns: None });
            }
            TableFactor::NestedJoin { table_with_joins, .. } => {
                self.from(std::slice::from_ref(table_with_joins.as_ref()), outer, rels);
                for j in &table_with_joins.joins {
                    if let Some(e) = join_on(&j.join_operator) {
                        let mut scope: Vec<&[Rel]> = outer.iter().map(Vec::as_slice).collect();
                        scope.push(rels);
                        self.filter_in(e, &scope);
                    }
                }
            }
            // Table functions and the like: columns unknown.
            _ => rels.push(Rel { name: String::new(), key: None, qualifier: String::new(), columns: None }),
        }
    }

    fn filter(&mut self, e: &Expr, scope: &[Vec<Rel>]) {
        let s: Vec<&[Rel]> = scope.iter().map(Vec::as_slice).collect();
        self.filter_in(e, &s);
    }

    /// The column `e` names, resolved in `scope` (innermost last): its rel
    /// and column. `None` when it isn't a column or can't be placed.
    fn resolve<'r>(&self, e: &Expr, scope: &[&'r [Rel]]) -> Option<(&'r Rel, TypedColumn)> {
        let (qual, col) = col_of(e)?;
        for level in scope.iter().rev() {
            let candidates: Vec<&Rel> = match qual {
                Some(q) => level.iter().filter(|r| ident_eq(q, &r.name) || (q.quote_style.is_none() && r.name.eq_ignore_ascii_case(&q.value))).collect(),
                None => level.iter().collect(),
            };
            if candidates.is_empty() {
                continue;
            }
            let hits: Vec<(&Rel, &TypedColumn)> =
                candidates.iter().filter_map(|r| r.columns.as_ref()?.iter().find(|c| ident_eq(col, &c.name)).map(|c| (*r, c))).collect();
            match hits.as_slice() {
                [(r, c)] => return Some((r, (*c).clone())),
                [] if qual.is_none() && candidates.iter().all(|r| r.columns.is_some()) => continue,
                _ => return None,
            }
        }
        None
    }

    fn filter_in(&mut self, e: &Expr, scope: &[&[Rel]]) {
        match e {
            Expr::BinaryOp { left, op: BinaryOperator::And | BinaryOperator::Or, right } => {
                self.filter_in(left, scope);
                self.filter_in(right, scope);
            }
            Expr::BinaryOp { left, op, right } => {
                if let Some(eq) = comparison(op) {
                    if let (Some(c), Some(l)) = (self.resolve(left, scope), lit_of(right)) {
                        self.compare(left, c, &[l], eq);
                    } else if let (Some(l), Some(c)) = (lit_of(left), self.resolve(right, scope)) {
                        self.compare(right, c, &[l], eq);
                    }
                }
                self.subqueries(left, scope);
                self.subqueries(right, scope);
            }
            Expr::Nested(x) | Expr::UnaryOp { expr: x, .. } => self.filter_in(x, scope),
            Expr::InList { expr, list, .. } => {
                if let Some(c) = self.resolve(expr, scope) {
                    let lits: Vec<Lit> = list.iter().filter_map(lit_of).collect();
                    if lits.len() == list.len() {
                        self.compare(expr, c, &lits, true);
                    }
                }
            }
            Expr::Between { expr, low, high, .. } => {
                if let (Some(c), Some(a), Some(b)) = (self.resolve(expr, scope), lit_of(low), lit_of(high)) {
                    self.compare(expr, c, &[a, b], false);
                }
            }
            _ => self.subqueries(e, scope),
        }
    }

    fn subqueries(&mut self, e: &Expr, scope: &[&[Rel]]) {
        let q = match e {
            Expr::InSubquery { subquery, .. } => subquery,
            Expr::Exists { subquery, .. } | Expr::Subquery(subquery) => subquery,
            _ => return,
        };
        // Outer levels are borrowed; the subquery sees copies of them.
        let outer: Vec<Vec<Rel>> = scope
            .iter()
            .map(|l| l.iter().map(|r| Rel { name: r.name.clone(), key: r.key.clone(), qualifier: r.qualifier.clone(), columns: r.columns.clone() }).collect())
            .collect();
        self.query(q, &outer, false);
    }

    /// A column compared with literals (several for IN / BETWEEN).
    fn compare(&mut self, col_expr: &Expr, (rel, col): (&Rel, TypedColumn), lits: &[Lit], equality: bool) {
        let class = class_of(self.kind, &col.data_type);
        let Some(col_range) = self.range(col_expr.span()) else { return };
        let col_text = &self.text[col_range.0..col_range.1];
        let key = format!("{}|{}", rel.key.clone().unwrap_or_else(|| rel.name.to_lowercase()), col.name.to_lowercase());
        match class {
            Class::Text { unicode } => {
                let numbers: Vec<(&String, Span)> = lits.iter().filter_map(|l| if let Lit::Number(n, s) = l { Some((n, *s)) } else { None }).collect();
                for (n, _) in &numbers {
                    self.number_filters.push((key.clone(), (*n).clone()));
                }
                for l in lits {
                    if let Lit::Param(p, s) = l
                        && let Some(range) = self.range(*s)
                    {
                        self.param_filters.push(ParamFilter {
                            key: key.clone(),
                            range,
                            column: col_text.to_string(),
                            data_type: col.data_type.clone(),
                            placeholder: p.clone(),
                        });
                    }
                }
                if !numbers.is_empty() {
                    let edits: Vec<Edit> = if equality {
                        numbers.iter().filter_map(|(n, s)| self.number_range(n, *s).map(|(a, b)| Edit { from: a, to: b, text: quote(n) })).collect()
                    } else {
                        vec![]
                    };
                    let shown = if lits.len() == 1 { numbers[0].0.clone() } else { numbers.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ") };
                    let fix_text = |q: &str| if lits.len() == 1 { format!("{col_text} = {q}") } else { format!("{col_text} IN ({q})") };
                    let quoted = numbers.iter().map(|(n, _)| quote(n)).collect::<Vec<_>>().join(", ");
                    let advice = if equality {
                        format!(" Compare with text: {} (it then matches only values written exactly so: not with leading zeros or spaces).", fix_text(&quoted))
                    } else {
                        " Compare with text instead, keeping in mind text sorts differently ('10' < '9'), or store the values in a number column.".to_string()
                    };
                    let message = format!(
                        "{col_text} is {} and {shown} {} a number, so {}.{advice}",
                        col.data_type,
                        if numbers.len() == 1 { "is" } else { "are" },
                        converts_column(self.kind, col_text)
                    );
                    self.found.push(Found {
                        hint: TypeHint {
                            kind: TypeHintKind::Conversion,
                            from: col_range.0,
                            to: col_range.1,
                            column: col.name.clone(),
                            data_type: col.data_type.clone(),
                            message,
                            fix: equality.then(|| fix_text(&quoted)),
                        },
                        edits,
                    });
                }
                // SQL Server: varchar column = N'…' converts the column.
                if self.kind == ConnectorKind::Mssql && !unicode {
                    for l in lits {
                        let Lit::Text { value, national: true, span } = l else { continue };
                        let Some((a, b)) = self.range(*span) else { continue };
                        let ascii = value.is_ascii();
                        let message = format!(
                            "{col_text} is {} and N'{value}' is nvarchar, which ranks higher, so SQL Server converts every row's {col_text} and may scan instead of seeking an index on it.{}",
                            col.data_type,
                            if ascii {
                                format!(" Drop the N: {col_text} = {}.", quote(value))
                            } else {
                                " Compare with a varchar value, or make the column nvarchar.".into()
                            }
                        );
                        self.found.push(Found {
                            hint: TypeHint {
                                kind: TypeHintKind::Conversion,
                                from: a,
                                to: b,
                                column: col.name.clone(),
                                data_type: col.data_type.clone(),
                                message,
                                fix: ascii.then(|| quote(value)),
                            },
                            edits: if ascii { vec![Edit { from: a, to: b, text: quote(value) }] } else { vec![] },
                        });
                    }
                }
            }
            Class::Date | Class::Timestamp if self.kind == ConnectorKind::Oracle => {
                for l in lits {
                    let Lit::Text { value, span, .. } = l else { continue };
                    let Some((a, b)) = self.range(*span) else { continue };
                    let fix = oracle_date_literal(value, class == Class::Date);
                    let message = format!(
                        "{col_text} is {} and {} is text: Oracle turns the text into a date with the session's NLS_DATE_FORMAT, so the query fails or matches other dates where that format differs. {}",
                        col.data_type,
                        quote(value),
                        match &fix {
                            Some(f) => format!("Write it as {f}."),
                            None => "Write a DATE literal (DATE 'YYYY-MM-DD') or TO_DATE with an explicit format.".to_string(),
                        }
                    );
                    self.found.push(Found {
                        hint: TypeHint {
                            kind: TypeHintKind::DateText,
                            from: a,
                            to: b,
                            column: col.name.clone(),
                            data_type: col.data_type.clone(),
                            message,
                            fix: fix.clone(),
                        },
                        edits: fix.map(|f| vec![Edit { from: a, to: b, text: f }]).unwrap_or_default(),
                    });
                }
            }
            _ => {}
        }
    }

    // ---- select list (Oracle)

    fn projection(&mut self, items: &[SelectItem], rels: &[Rel]) {
        let wildcards = items.iter().any(|i| matches!(i, SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..)));
        let scope: Vec<&[Rel]> = vec![rels];
        for (pos, item) in items.iter().enumerate() {
            match item {
                SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                    let alias = match item {
                        SelectItem::ExprWithAlias { alias, .. } => Some(alias),
                        _ => None,
                    };
                    let resolved = self.resolve(e, &scope).map(|(_, c)| (c, true));
                    // The result's column for the item: by its name, or by position when there's no `*`.
                    let out_name = alias.map(|a| a.value.clone()).or_else(|| col_of(e).map(|(_, c)| c.value.clone()));
                    let from_result = || {
                        let by_name = out_name.as_ref().and_then(|n| {
                            let m: Vec<&TypedColumn> = self.result.iter().filter(|c| c.name.eq_ignore_ascii_case(n)).collect();
                            (m.len() == 1).then(|| m[0].clone())
                        });
                        by_name.or_else(|| (!wildcards && self.result.len() == items.len()).then(|| self.result[pos].clone())).map(|c| (c, false))
                    };
                    let Some((col, catalog)) = resolved.or_else(from_result) else { continue };
                    let Some(slow) = slow_type(&col.data_type, catalog) else { continue };
                    let Some((a, b)) = self.range(e.span()) else { continue };
                    let expr_text = &self.text[a..b];
                    let name = match (alias, col_of(e)) {
                        (Some(_), _) => None,
                        (None, Some((_, c))) => Some(c.to_string()),
                        (None, None) => Some(oracle_ident(&col.name)),
                    };
                    let fix = slow.convert.map(|c| c.replace("{}", expr_text));
                    let edits = match (&fix, &name) {
                        (Some(f), Some(n)) => vec![Edit { from: a, to: b, text: format!("{f} AS {n}") }],
                        (Some(f), None) => vec![Edit { from: a, to: b, text: f.clone() }],
                        _ => vec![],
                    };
                    self.push_slow(&col, expr_text, &slow, (a, b), fix, edits);
                }
                SelectItem::Wildcard(w) => {
                    let Some(span) = self.range(w.wildcard_token.0.span) else { continue };
                    let single_unknown = rels.len() == 1 && rels[0].columns.is_none() && items.len() == 1 && !self.result.is_empty();
                    let picked: Vec<&Rel> = rels.iter().collect();
                    self.expand(&picked, span, single_unknown, rels.len() > 1);
                }
                SelectItem::QualifiedWildcard(SelectItemQualifiedWildcardKind::ObjectName(name), _) => {
                    let Some(q) = name.0.last().and_then(|p| p.as_ident()) else { continue };
                    let picked: Vec<&Rel> = rels.iter().filter(|r| ident_eq(q, &r.name)).collect();
                    let Some(span) = self.range(item.span()) else { continue };
                    if picked.len() == 1 {
                        self.expand(&picked, span, false, true);
                    }
                }
                _ => {}
            }
        }
    }

    /// `*` (or `t.*`) over `rels`: a hint per slow column, and a fix that
    /// lists the columns with the slow ones converted, when all are known.
    fn expand(&mut self, rels: &[&Rel], span: (usize, usize), from_result: bool, qualify: bool) {
        let mut list = Vec::new();
        let mut slow_cols = Vec::new();
        let mut complete = true;
        for r in rels {
            let (cols, catalog) = match (&r.columns, from_result) {
                (Some(c), _) => (c.clone(), true),
                (None, true) => (self.result.to_vec(), false),
                (None, false) => {
                    complete = false;
                    continue;
                }
            };
            for c in cols {
                let ident = oracle_ident(&c.name);
                let expr = if qualify && !r.qualifier.is_empty() { format!("{}.{ident}", r.qualifier) } else { ident.clone() };
                match slow_type(&c.data_type, catalog) {
                    Some(s) => {
                        let fix = s.convert.map(|f| f.replace("{}", &expr));
                        list.push(match &fix {
                            Some(f) => format!("{f} AS {ident}"),
                            None => expr.clone(),
                        });
                        slow_cols.push((c, expr, s, fix));
                    }
                    None => list.push(expr),
                }
            }
        }
        if slow_cols.is_empty() {
            return;
        }
        let convertible = slow_cols.iter().any(|(_, _, _, f)| f.is_some());
        let edits = if complete && convertible { vec![Edit { from: span.0, to: span.1, text: list.join(", ") }] } else { vec![] };
        let mut edits = Some(edits);
        for (c, expr, s, fix) in slow_cols {
            // The `*`'s one edit goes with its first hint.
            let e = edits.take().unwrap_or_default();
            self.push_slow(&c, &expr, &s, span, fix, e);
        }
    }

    fn push_slow(&mut self, col: &TypedColumn, expr: &str, slow: &Slow, range: (usize, usize), fix: Option<String>, edits: Vec<Edit>) {
        let message = format!(
            "{expr} is {}: {}, which makes a query slow.{}{}",
            col.data_type,
            slow.why,
            fix.as_ref().map(|f| format!(" Select it as text: {f}.")).unwrap_or_default(),
            slow.note
        );
        self.found.push(Found {
            hint: TypeHint {
                kind: TypeHintKind::SlowType,
                from: range.0,
                to: range.1,
                column: col.name.clone(),
                data_type: col.data_type.clone(),
                message,
                fix,
            },
            edits,
        });
    }
}

fn join_on(op: &JoinOperator) -> Option<&Expr> {
    use JoinOperator::*;
    let c = match op {
        Join(c) | Inner(c) | Left(c) | LeftOuter(c) | Right(c) | RightOuter(c) | FullOuter(c) | CrossJoin(c) | Semi(c) | LeftSemi(c) | RightSemi(c)
        | Anti(c) | LeftAnti(c) | RightAnti(c) | StraightJoin(c) => c,
        AsOf { constraint, .. } => constraint,
        _ => return None,
    };
    match c {
        JoinConstraint::On(e) => Some(e),
        _ => None,
    }
}

/// An Oracle literal for a date written as text, when its format is clear:
/// `DATE '2024-01-31'`, or for a time of day `TO_DATE(…)` on a DATE column
/// (a TIMESTAMP literal would convert the column instead) and a
/// `TIMESTAMP '…'` literal on a TIMESTAMP one.
fn oracle_date_literal(s: &str, date_column: bool) -> Option<String> {
    let b = s.trim().as_bytes();
    let digits = |r: std::ops::Range<usize>| b.get(r).is_some_and(|x| x.iter().all(u8::is_ascii_digit));
    let ymd = b.len() >= 10 && digits(0..4) && b[4] == b'-' && digits(5..7) && b[7] == b'-' && digits(8..10);
    if !ymd {
        return None;
    }
    let s = s.trim();
    if b.len() == 10 {
        return Some(format!("DATE '{s}'"));
    }
    let sep = b[10] == b' ' || b[10] == b'T';
    let hm = sep && b.len() >= 16 && digits(11..13) && b[13] == b':' && digits(14..16);
    if !hm {
        return None;
    }
    let secs = b.len() >= 19 && b[16] == b':' && digits(17..19);
    let frac = b.len() > 19 && b[19] == b'.' && digits(20..b.len());
    if b.len() != 16 && !(secs && (b.len() == 19 || frac)) {
        return None;
    }
    let time = format!("{} {}{}", &s[..10], &s[11..16], if secs { &s[16..] } else { ":00" });
    if date_column {
        if frac {
            return None;
        }
        Some(format!("TO_DATE('{time}', 'YYYY-MM-DD HH24:MI:SS')"))
    } else {
        Some(format!("TIMESTAMP '{time}'"))
    }
}

#[cfg(test)]
mod tests;
