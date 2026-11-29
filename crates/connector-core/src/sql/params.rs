use serde::Serialize;

use super::splitter::skip_token;
use crate::types::ConnectorKind;

/// A parameter in a script (byte offsets of `:name` / `&name`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ts_rs::TS)]
#[ts(export)]
#[ts(optional_fields = nullable)]
pub struct ParamSpan {
    pub name: String,
    pub start: usize,
    pub end: usize,
    /// Oracle substitution variable (`&name`, `&&name`, SQL*Plus style): the
    /// value replaces the text as typed, not as a literal.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub textual: bool,
}

/// The substitution variable `&name` / `&&name` starting at `i`, if any (an
/// optional `.` after the name ends it, as in SQL*Plus).
fn ampersand_at(text: &str, i: usize, to: usize) -> Option<ParamSpan> {
    let b = text.as_bytes();
    if b.get(i) != Some(&b'&') {
        return None;
    }
    let mut j = i + 1;
    if j < to && b[j] == b'&' {
        j += 1;
    }
    if !(j < to && (b[j].is_ascii_alphabetic() || b[j] == b'_')) {
        return None;
    }
    let name_start = j;
    while j < to && (b[j].is_ascii_alphanumeric() || b[j] == b'_' || b[j] == b'$' || b[j] == b'#') {
        j += 1;
    }
    let name = text[name_start..j].to_string();
    if j < to && b[j] == b'.' {
        j += 1;
    }
    Some(ParamSpan { name, start: i, end: j, textual: true })
}

/// `:name` parameters outside strings, quoted identifiers and comments.
/// Not parameters: `::type` casts, `col:field` / `$1:field` paths (a name,
/// digit, quote or bracket right before the colon), `:=` assignments, and
/// Oracle trigger `:new` / `:old`. Oracle also has SQL*Plus substitution
/// variables `&name` / `&&name`, in code only: text in quotes is kept as
/// written (`'Tom & Jerry'`, `'&a'`, `'b&a'`), unlike SQL*Plus.
pub fn find_parameters(text: &str, kind: ConnectorKind) -> Vec<ParamSpan> {
    if !kind.traits().syntax.colon_params {
        return vec![];
    }
    let amp = kind.traits().syntax.ampersand_vars;
    let b = text.as_bytes();
    let n = b.len();
    let syntax = &kind.traits().syntax;
    let mut out = Vec::new();
    let mut i = 0usize;
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    while i < n {
        let c = b[i];
        // Comments and quoted text as the splitter reads them.
        if c != b'&'
            && let Some((end, _)) = skip_token(text, i, syntax)
        {
            i = end;
            continue;
        }
        match c {
            b'&' if amp => match ampersand_at(text, i, n) {
                Some(p) => {
                    i = p.end;
                    out.push(p);
                }
                None => i += 1,
            },
            b':' => {
                if i + 1 < n && b[i + 1] == b':' {
                    i += 2;
                    continue;
                }
                let attached = i > 0 && (word(b[i - 1]) || matches!(b[i - 1], b'.' | b']' | b'"' | b'`' | b'\'' | b')' | b'$'));
                let starts = i + 1 < n && (b[i + 1].is_ascii_alphabetic() || b[i + 1] == b'_');
                if attached || !starts {
                    i += 1;
                    continue;
                }
                let mut j = i + 1;
                while j < n && word(b[j]) {
                    j += 1;
                }
                let name = &text[i + 1..j];
                let trigger_row = kind.traits().syntax.trigger_row_binds && (name.eq_ignore_ascii_case("new") || name.eq_ignore_ascii_case("old"));
                if !trigger_row {
                    out.push(ParamSpan { name: name.to_string(), start: i, end: j, textual: false });
                }
                i = j;
            }
            _ => i += 1,
        }
    }
    out
}

/// A value typed for a parameter.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize, Serialize, ts_rs::TS)]
#[ts(export)]
#[ts(optional_fields = nullable)]
pub struct ParamValue {
    pub value: String,
    /// Insert as typed (an SQL expression such as `current_date`), no quoting.
    #[serde(default)]
    #[ts(as = "Option<bool>", optional)]
    pub raw: bool,
    /// A value of this type (a job's `:watermark`, `:run_date`): written as
    /// its literal in the dialect it is bound in (`DATE '2026-11-16'`), so a
    /// combined query's parts each get their own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub typed: Option<super::MarkType>,
}

impl ParamValue {
    /// A plain value (a string or number as typed).
    pub fn text(value: impl Into<String>) -> Self {
        ParamValue { value: value.into(), ..Default::default() }
    }
    /// A value of type `ty`, written as its literal where it is bound.
    pub fn typed(value: impl Into<String>, ty: super::MarkType) -> Self {
        ParamValue { value: value.into(), typed: Some(ty), ..Default::default() }
    }
}

/// The SQL that replaces a parameter. Numbers (`2000`, `-1.5`, `1e3`),
/// `NULL`/`TRUE`/`FALSE` and complete string literals (`'2026-09-09'`) are
/// kept; anything else becomes a string literal (`2026-09-09` →
/// `'2026-09-09'`), escaped for the dialect. Numbers with a leading zero
/// (`007`, codes) are strings. `None` when the value is empty.
pub fn render_param(v: &ParamValue, kind: ConnectorKind) -> Option<String> {
    let t = v.value.trim();
    // A text mark may be empty (`''`): it is a value, not a missing one.
    if let Some(ty) = v.typed.filter(|ty| !v.raw && (*ty == super::MarkType::Text || !t.is_empty())) {
        return Some(ty.literal(&v.value, kind));
    }
    if t.is_empty() {
        return None;
    }
    if v.raw || is_number(t) || ["null", "true", "false"].iter().any(|k| t.eq_ignore_ascii_case(k)) || is_string_literal(t, kind) {
        return Some(t.to_string());
    }
    Some(quote_string(t, kind))
}

pub(super) fn is_number(t: &str) -> bool {
    let s = t.strip_prefix(['-', '+']).unwrap_or(t);
    let (mant, exp) = match s.find(['e', 'E']) {
        Some(p) => (&s[..p], Some(&s[p + 1..])),
        None => (s, None),
    };
    let (int, frac) = match mant.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (mant, None),
    };
    let digits = |x: &str| !x.is_empty() && x.bytes().all(|c| c.is_ascii_digit());
    let int_ok = digits(int) || (int.is_empty() && frac.is_some_and(digits));
    let frac_ok = frac.is_none_or(|f| f.is_empty() && !int.is_empty() || digits(f));
    let exp_ok = exp.is_none_or(|e| digits(e.strip_prefix(['-', '+']).unwrap_or(e)));
    // `007` is a code, not a number; `0`, `0.5` are numbers.
    let leading_zero = int.len() > 1 && int.starts_with('0');
    int_ok && frac_ok && exp_ok && !leading_zero
}

/// One complete `'…'` literal (optionally `N'…'` / `E'…'`), kept as typed.
/// A literal with a backslash isn't: where its end depends on whether the
/// server reads backslashes as escapes (MySQL `NO_BACKSLASH_ESCAPES`), the
/// typed text is quoted as a value instead.
fn is_string_literal(t: &str, kind: ConnectorKind) -> bool {
    // Where `\'` may escape (MySQL, or a Postgres/DuckDB `E'…'`), where the
    // literal ends depends on it: quoted as a value instead.
    if t.contains('\\') && (kind.traits().syntax.backslash_escapes || t.starts_with(['E', 'e'])) {
        return false;
    }
    let b = t.as_bytes();
    let start = match b.first() {
        Some(b'\'') => 0,
        Some(b'N' | b'n' | b'E' | b'e') if b.get(1) == Some(&b'\'') => 1,
        _ => return false,
    };
    // Where the literal closes; never (`'''`, `'abc''`: a doubled quote is
    // an escaped one) means a value to quote, or the text after the
    // parameter would end up inside the string.
    let mut j = start + 1;
    while j < b.len() {
        if b[j] == b'\'' {
            if b.get(j + 1) == Some(&b'\'') {
                j += 2;
                continue;
            }
            return j + 1 == b.len();
        }
        j += 1;
    }
    false
}

/// `'text'` with the dialect's escaping: the one text escaper (parameters,
/// load INSERTs, SQL export). Where backslashes may escape, they are
/// doubled, so a value ending in `\` can't escape the closing quote.
/// Quotes are doubled where the dialect accepts it, so the literal ends at
/// the same place whether or not the server reads backslashes as escapes
/// (MySQL `NO_BACKSLASH_ESCAPES`); BigQuery and Databricks only accept `\'`.
pub fn quote_string(t: &str, kind: ConnectorKind) -> String {
    if !kind.traits().syntax.backslash_escapes {
        return format!("'{}'", t.replace('\'', "''"));
    }
    let t = t.replace('\\', "\\\\");
    match kind {
        ConnectorKind::Bigquery | ConnectorKind::Databricks => format!("'{}'", t.replace('\'', "\\'")),
        _ => format!("'{}'", t.replace('\'', "''")),
    }
}

/// Replace every parameter of `sql`. Errors with the names that have no value.
pub fn substitute_parameters(sql: &str, kind: ConnectorKind, values: &std::collections::HashMap<String, ParamValue>) -> Result<String, Vec<String>> {
    substitute(sql, kind, values, false, None)
}

/// Where values replaced parameters: each `(written, bound)` byte range,
/// in the text as written and in the bound text, in order.
pub type ParamMap = Vec<(std::ops::Range<usize>, std::ops::Range<usize>)>;

/// [`substitute_parameters`], and where each value went ([`ParamMap`]):
/// a server's error position in the bound text maps back to the written one
/// ([`written_position`]).
pub fn substitute_with_map(sql: &str, kind: ConnectorKind, values: &std::collections::HashMap<String, ParamValue>) -> Result<(String, ParamMap), Vec<String>> {
    let mut map = ParamMap::new();
    substitute(sql, kind, values, false, Some(&mut map)).map(|s| (s, map))
}

/// A 1-based character position in `bound` (a server's error position) as
/// one in `written`, through `map`; inside a value, the parameter's start.
pub fn written_position(written: &str, bound: &str, map: &ParamMap, pos: u32) -> u32 {
    let byte = bound.char_indices().nth(pos.saturating_sub(1) as usize).map_or(bound.len(), |(b, _)| b);
    let mut delta: isize = 0;
    for (w, b) in map {
        if byte < b.start {
            break;
        }
        if byte < b.end {
            return written.get(..w.start).map_or(1, |t| t.chars().count() as u32 + 1);
        }
        delta += w.len() as isize - b.len() as isize;
    }
    let at = (byte as isize + delta).clamp(0, written.len() as isize) as usize;
    let at = (0..=at).rev().find(|&k| written.is_char_boundary(k)).unwrap_or(0);
    written[..at].chars().count() as u32 + 1
}

/// Replace the parameters of `sql` that `values` has; the others stay as
/// written (`:name`), for a preview of some of them.
pub fn substitute_known_parameters(sql: &str, kind: ConnectorKind, values: &std::collections::HashMap<String, ParamValue>) -> String {
    substitute(sql, kind, values, true, None).unwrap_or_else(|_| sql.to_string())
}

fn substitute(
    sql: &str,
    kind: ConnectorKind,
    values: &std::collections::HashMap<String, ParamValue>,
    keep_missing: bool,
    mut map: Option<&mut ParamMap>,
) -> Result<String, Vec<String>> {
    let spans = find_parameters(sql, kind);
    if spans.is_empty() {
        return Ok(sql.to_string());
    }
    let mut missing: Vec<String> = Vec::new();
    let mut out = String::with_capacity(sql.len());
    let mut at = 0;
    for s in &spans {
        let lit = values.get(&s.name).and_then(|v| match s.textual {
            // SQL*Plus: the text as typed; a typed value as its literal
            // (`&run_date` is `DATE '2026-11-16'`, not `2026-11-16`).
            true if v.typed.is_some() && !v.raw => render_param(v, kind),
            true => Some(v.value.clone()).filter(|t| !t.trim().is_empty()),
            false => render_param(v, kind),
        });
        match lit {
            Some(lit) => {
                out.push_str(&sql[at..s.start]);
                let from = out.len();
                // A value must not join the text around it into a comment
                // marker: `1-:p` with `-1` is `1- -1`, not `1--1` (the rest
                // of the line a comment, a WHERE losing its conditions).
                let joins = |a: Option<char>, b: Option<char>| matches!((a, b), (Some('-'), Some('-')) | (Some('/'), Some('*')) | (Some('*'), Some('/')));
                if joins(out.chars().last(), lit.chars().next()) {
                    out.push(' ');
                }
                out.push_str(&lit);
                if joins(lit.chars().last(), sql[s.end..].chars().next()) {
                    out.push(' ');
                }
                if let Some(m) = map.as_deref_mut() {
                    m.push((s.start..s.end, from..out.len()));
                }
                at = s.end;
            }
            // Left as written: copied with the text around it.
            None if keep_missing => {}
            None if !missing.contains(&s.name) => missing.push(s.name.clone()),
            None => {}
        }
    }
    if !missing.is_empty() {
        return Err(missing);
    }
    out.push_str(&sql[at..]);
    Ok(out)
}

#[cfg(test)]
mod param_tests {
    use super::*;
    use ConnectorKind as K;
    use std::collections::HashMap;

    /// A typed value is its type's literal in the dialect it is bound in
    /// (a combined query's parts each get their own); `raw` wins; plain
    /// values are as before.
    #[test]
    fn typed_values_take_each_dialects_literal() {
        let d = ParamValue::typed("2026-11-16", crate::sql::MarkType::Date);
        assert_eq!(render_param(&d, K::Postgres).as_deref(), Some("DATE '2026-11-16'"));
        assert_eq!(render_param(&d, K::Sqlite).as_deref(), Some("'2026-11-16'"));
        assert_eq!(render_param(&d, K::Mssql).as_deref(), Some("CAST('2026-11-16' AS date)"));
        let n = ParamValue::typed("12", crate::sql::MarkType::Text);
        assert_eq!(render_param(&n, K::Postgres).as_deref(), Some("'12'"), "a text mark stays text");
        let raw = ParamValue { raw: true, ..ParamValue::typed("current_date", crate::sql::MarkType::Date) };
        assert_eq!(render_param(&raw, K::Postgres).as_deref(), Some("current_date"));
        assert_eq!(render_param(&ParamValue::text("2026-11-16"), K::Postgres).as_deref(), Some("'2026-11-16'"));
        assert_eq!(render_param(&ParamValue::typed(" ", crate::sql::MarkType::Date), K::Postgres), None);
        assert_eq!(render_param(&ParamValue::typed("", crate::sql::MarkType::Text), K::Postgres).as_deref(), Some("''"), "an empty text mark is a value");
        // Oracle's SQL*Plus `&name`: a typed value as its literal too.
        let vals = HashMap::from([("run_date".to_string(), d.clone())]);
        assert_eq!(substitute_parameters("select * from t where d = &run_date", K::Oracle, &vals).unwrap(), "select * from t where d = DATE '2026-11-16'");
        // Over the wire it is a type name, absent when untyped.
        assert_eq!(serde_json::to_string(&d).unwrap(), r#"{"value":"2026-11-16","raw":false,"typed":"date"}"#);
        assert_eq!(serde_json::to_string(&ParamValue::text("x")).unwrap(), r#"{"value":"x","raw":false}"#);
    }

    /// A server's position in the bound text maps back to the written one:
    /// before, between and after values of other lengths, and inside one
    /// (its parameter's start); characters, not bytes.
    #[test]
    fn positions_map_back_through_values() {
        let written = "select :long, 'é', :x from t where oops";
        let mut v = HashMap::new();
        v.insert("long".to_string(), ParamValue { value: "1".into(), raw: false, typed: None });
        v.insert("x".to_string(), ParamValue { value: "a much longer value".into(), raw: false, typed: None });
        let (bound, map) = substitute_with_map(written, K::Postgres, &v).unwrap();
        assert_eq!(bound, "select 1, 'é', 'a much longer value' from t where oops");
        let pos_of = |s: &str, w: &str| s[..s.find(w).unwrap()].chars().count() as u32 + 1;
        // `oops` after both values, `'é'` between them, `select` before.
        for w in ["oops", "'é'", "select", "from"] {
            assert_eq!(written_position(written, &bound, &map, pos_of(&bound, w)), pos_of(written, w), "{w}");
        }
        // Inside a value: its parameter's start.
        assert_eq!(written_position(written, &bound, &map, pos_of(&bound, "much")), pos_of(written, ":x"));
        // Unchanged text: the same position.
        assert_eq!(written_position("select 1", "select 1", &ParamMap::new(), 3), 3);
        // Past the end: clamped to the end.
        assert!(written_position(written, &bound, &map, 999) <= written.chars().count() as u32 + 1);
    }

    /// A value next to a `-` or `/` doesn't make a comment marker.
    #[test]
    fn values_dont_join_into_comments() {
        let v = |s: &str| HashMap::from([("p".to_string(), ParamValue { value: s.into(), raw: false, typed: None })]);
        let out = substitute_parameters("delete from t where a = 1-:p and owner = 'me'", K::Postgres, &v("-1")).unwrap();
        assert_eq!(out, "delete from t where a = 1- -1 and owner = 'me'");
        let raw = HashMap::from([("p".to_string(), ParamValue { value: "*x".into(), raw: true, typed: None })]);
        assert_eq!(substitute_parameters("select 4/:p", K::Postgres, &raw).unwrap(), "select 4/ *x");
        assert_eq!(substitute_parameters("select :p - 1", K::Postgres, &v("-1")).unwrap(), "select -1 - 1");
    }

    /// A rendered value is one literal that ends at its last character
    /// whether or not the server reads backslashes as escapes (MySQL
    /// `NO_BACKSLASH_ESCAPES`), for hostile values and typed literals alike.
    #[test]
    fn parameters_inside_strings_are_text_for_every_string_form() {
        let names = |sql: &str, k: K| find_parameters(sql, k).into_iter().map(|p| p.name).collect::<Vec<_>>();
        // The splitter and the parameter finder read strings the same way.
        assert_eq!(names("select E'it\\'s :x' , :y", K::Postgres), vec!["y"]);
        assert_eq!(names("select e'a\\\\' || :z from t where id = :id", K::Duckdb), vec!["z", "id"], "an escaped backslash ends nothing");
        assert!(names("select e'a\\' || :z", K::Duckdb).is_empty(), "\\' doesn't end it: still in the string");
        assert_eq!(names("select q'[it's :x]' from dual where a = :a", K::Oracle), vec!["a"]);
        assert_eq!(names("select nq'{:x}' from dual", K::Oracle), Vec::<String>::new());
        // Not an escape string where E'…' isn't one: \' ends the string.
        assert_eq!(names("select E'a\\' , :b", K::Mssql), vec!["b"]);
    }

    #[test]
    fn values_stay_inside_their_quotes() {
        use super::super::splitter::skip_quoted;
        let ends_at_last = |lit: &str, backslash: bool| {
            let b = lit.as_bytes();
            let start = usize::from(b[0] != b'\'');
            skip_quoted(b, start, b'\'', backslash) == b.len()
        };
        let hostile = ["x\\' or 1=1 --", "a\\", "it's", "\\\\'; drop table t; --", "'x\\' or 1=1 --'", "plain"];
        for kind in [K::Mysql, K::Clickhouse, K::Snowflake, K::Postgres, K::Mssql] {
            for v in hostile {
                let lit = render_param(&ParamValue { value: v.into(), raw: false, typed: None }, kind).unwrap();
                // Engines that may read backslashes are checked both ways.
                let both = !kind.traits().syntax.backslash_escapes || ends_at_last(&lit, true);
                assert!(both && ends_at_last(&lit, false), "{kind:?}: {v} → {lit}");
            }
        }
        // BigQuery and Databricks always read backslashes (and don't accept '').
        for kind in [K::Bigquery, K::Databricks] {
            for v in hostile {
                let lit = render_param(&ParamValue { value: v.into(), raw: false, typed: None }, kind).unwrap();
                assert!(ends_at_last(&lit, true) && !lit[1..lit.len() - 1].contains("''"), "{kind:?}: {v} → {lit}");
            }
            assert_eq!(quote_string("it's", kind), "'it\\'s'");
        }
        assert_eq!(quote_string("a\\b'c", K::Mysql), "'a\\\\b''c'");
        // A typed literal is kept unless its end depends on the backslash mode.
        assert_eq!(render_param(&ParamValue { value: "'2026-09-09'".into(), raw: false, typed: None }, K::Mysql).as_deref(), Some("'2026-09-09'"));
        assert_ne!(render_param(&ParamValue { value: "'x\\' or 1=1 --'".into(), raw: false, typed: None }, K::Mysql).as_deref(), Some("'x\\' or 1=1 --'"));
        // Unterminated literals are values to quote, not literals to keep:
        // kept as typed, they would swallow the SQL after the parameter.
        for v in ["'''", "'abc''", "'a'' or 1=1", "''''x"] {
            for k in [K::Postgres, K::Mssql, K::Oracle] {
                let r = render_param(&ParamValue { value: v.into(), raw: false, typed: None }, k).unwrap();
                assert_ne!(r, v, "{k:?}: {v}");
                assert!(r.starts_with('\'') && r.ends_with('\''), "{k:?}: {v} → {r}");
            }
        }
        // A Postgres/DuckDB E'…' value with a backslash: where it ends depends
        // on the escape, so it is quoted, not kept as typed.
        for k in [K::Postgres, K::Duckdb] {
            let v = "E'\\'' or 1=1 --'";
            let r = render_param(&ParamValue { value: v.into(), raw: false, typed: None }, k).unwrap();
            assert_ne!(r, v, "{k:?}");
            assert_eq!(crate::sql::classify(&format!("select * from t where name = {r}"), k).kind, crate::sql::StatementKind::Read);
        }
        assert_eq!(render_param(&ParamValue { value: "E'tab'".into(), raw: false, typed: None }, K::Postgres).as_deref(), Some("E'tab'"));
        // Complete ones are kept.
        assert_eq!(render_param(&ParamValue { value: "'it''s'".into(), raw: false, typed: None }, K::Postgres).as_deref(), Some("'it''s'"));
        assert_eq!(render_param(&ParamValue { value: "''".into(), raw: false, typed: None }, K::Postgres).as_deref(), Some("''"));
    }

    fn names(sql: &str, k: K) -> Vec<String> {
        find_parameters(sql, k).into_iter().map(|p| p.name).collect()
    }

    #[test]
    fn finds_parameters_in_code_only() {
        assert_eq!(names("select * from t where d = :data_date and n > :min_n", K::Postgres), vec!["data_date", "min_n"]);
        assert_eq!(names("select x::date, ':nope', \"a:b\" -- :c\n /* :d */ from t where y = :p", K::Postgres), vec!["p"]);
        assert_eq!(names("select $$ :x $$, $f$ :y $f$, :z", K::Postgres), vec!["z"]);
        assert_eq!(names("select src:customer.name, $1:field, t.c:path from s where a = :p", K::Snowflake), vec!["p"]);
        assert_eq!(names("set @a := 1; select `x:y`, :p # :q", K::Mysql), vec!["p"]);
        assert_eq!(names("select [a:b], :p from t", K::Mssql), vec!["p"]);
        assert_eq!(names("select '12:30', 12:30, :p1, :_x, :1 from dual", K::Oracle), vec!["p1", "_x"]);
        assert_eq!(names("create trigger t before insert on x for each row begin :new.id := :seq; end;", K::Oracle), vec!["seq"]);
        let p = &find_parameters("a = :name", K::Sqlite)[0];
        assert_eq!((p.start, p.end), (4, 9));
    }

    #[test]
    fn oracle_substitution_variables() {
        let spans = find_parameters("select * from emp where deptno = &dept and ename = &&who and x = 'Tom & Jerry' -- &c\n and t = &tbl._x", K::Oracle);
        let v: Vec<(&str, bool)> = spans.iter().map(|p| (p.name.as_str(), p.textual)).collect();
        assert_eq!(v, vec![("dept", true), ("who", true), ("tbl", true)]);
        // Text in quotes is kept as written, wherever the `&` is.
        for q in ["select '&a' from dual", "select 'b&a' from dual", "select q'[&a]' from dual", "select \"&a\" from dual", "/* &a */ select 1 from dual"] {
            assert_eq!(names(q, K::Oracle), Vec::<String>::new(), "{q}");
        }
        assert_eq!(names("select a & b from t", K::Postgres), Vec::<String>::new(), "only Oracle");
        let mut vals = HashMap::new();
        vals.insert("dept".to_string(), ParamValue { value: "10".into(), raw: false, typed: None });
        vals.insert("who".to_string(), ParamValue { value: "SMITH".into(), raw: false, typed: None });
        vals.insert("tbl".to_string(), ParamValue { value: "emp".into(), raw: false, typed: None });
        let sql = "select * from emp where deptno = &dept and ename = '&&who' and t = &tbl._x and n = :n and s = 'b&dept'";
        vals.insert("n".to_string(), ParamValue { value: "O'Hara".into(), raw: false, typed: None });
        assert_eq!(
            substitute_parameters(sql, K::Oracle, &vals).unwrap(),
            "select * from emp where deptno = 10 and ename = '&&who' and t = emp_x and n = 'O''Hara' and s = 'b&dept'",
            "as typed, never inside quotes; `.` ends the name"
        );
    }

    #[test]
    fn renders_values_by_type() {
        let r = |v: &str, k: K| render_param(&ParamValue { value: v.into(), raw: false, typed: None }, k);
        assert_eq!(r("2026-09-09", K::Postgres).as_deref(), Some("'2026-09-09'"));
        assert_eq!(r("'2026-09-09'", K::Postgres).as_deref(), Some("'2026-09-09'"), "already a literal");
        assert_eq!(r(" 2000 ", K::Postgres).as_deref(), Some("2000"));
        for n in ["-1.5", "0", "0.25", ".5", "1e6", "3.", "+7"] {
            assert_eq!(r(n, K::Postgres).as_deref(), Some(n), "{n}");
        }
        assert_eq!(r("007", K::Postgres).as_deref(), Some("'007'"), "codes keep their zeros");
        assert_eq!(r("1.2.3", K::Postgres).as_deref(), Some("'1.2.3'"));
        assert_eq!(r("NULL", K::Postgres).as_deref(), Some("NULL"));
        assert_eq!(r("O'Brien", K::Postgres).as_deref(), Some("'O''Brien'"));
        assert_eq!(r("O'Brien", K::Bigquery).as_deref(), Some("'O\\'Brien'"));
        assert_eq!(r("a\\b", K::Mysql).as_deref(), Some("'a\\\\b'"));
        assert_eq!(r("'it''s'", K::Postgres).as_deref(), Some("'it''s'"));
        assert_eq!(r("'a' or '1'='1'", K::Postgres).as_deref(), Some("'''a'' or ''1''=''1'''"), "not one literal: quoted whole");
        assert_eq!(r("N'x'", K::Mssql).as_deref(), Some("N'x'"));
        assert_eq!(r("   ", K::Postgres), None);
        assert_eq!(render_param(&ParamValue { value: "current_date - 1".into(), raw: true, typed: None }, K::Postgres).as_deref(), Some("current_date - 1"));
    }

    #[test]
    fn substitutes_or_reports_missing() {
        let mut v = HashMap::new();
        v.insert("d".to_string(), ParamValue { value: "2026-09-09".into(), raw: false, typed: None });
        v.insert("n".to_string(), ParamValue { value: "2000".into(), raw: false, typed: None });
        assert_eq!(substitute_parameters("select :d, :n, ':d', :d", K::Postgres, &v).unwrap(), "select '2026-09-09', 2000, ':d', '2026-09-09'");
        assert_eq!(substitute_parameters("select :d, :x, :y, :x", K::Postgres, &v).unwrap_err(), vec!["x", "y"]);
        assert_eq!(substitute_parameters("select 1", K::Postgres, &HashMap::new()).unwrap(), "select 1");
    }
}

#[cfg(test)]
mod known_tests {
    use super::*;

    /// A preview fills only the values it has: the others stay as written,
    /// in place, and a value never joins the text around it into a comment.
    #[test]
    fn substitute_known_leaves_the_others_as_written() {
        let v = std::collections::HashMap::from([("run_date".to_string(), ParamValue { value: "DATE '2026-11-18'".into(), raw: true, typed: None })]);
        let k = ConnectorKind::Oracle;
        assert_eq!(substitute_known_parameters("select :run_date - 1, :other from dual", k, &v), "select DATE '2026-11-18' - 1, :other from dual");
        assert_eq!(substitute_known_parameters("select ':run_date', :x", k, &v), "select ':run_date', :x");
        assert_eq!(substitute_known_parameters("select 1", k, &v), "select 1");
        let neg = std::collections::HashMap::from([("d".to_string(), ParamValue { value: "-1".into(), raw: false, typed: None })]);
        assert_eq!(substitute_known_parameters("select 1-:d, :e", k, &neg), "select 1- -1, :e");
        // The full substitution still refuses what has no value.
        assert_eq!(substitute_parameters("select :run_date, :other", k, &v), Err(vec!["other".to_string()]));
    }
}
