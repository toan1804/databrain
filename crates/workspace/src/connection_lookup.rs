//! Finding a saved connection by what someone typed.

use crate::ConnectionProfile;

/// The kind of the connection a combined query's part names (`@name` or
/// `@id:…`), as the run finds it; `None` when none does (the splitter then
/// reads the part with the tab's dialect, and the run refuses it).
pub fn part_kind(all: &[ConnectionProfile], r: &databrain_connector_core::sql::ConnectionRef) -> Option<databrain_connector_core::ConnectorKind> {
    use databrain_connector_core::sql::ConnectionRef;
    match r {
        ConnectionRef::Id(id) => all.iter().find(|c| c.id == *id),
        ConnectionRef::Name(n) => find_connection(all, n, "").ok(),
    }
    .map(|c| c.config.kind)
}

/// The saved connection `name` names: its name in any case (spaces around
/// it ignored) or its id, nothing else. A part of a name or a typo picks
/// none, so a command never runs on a connection that wasn't meant: the
/// error offers the names close to it, then `listing` (where to see them
/// all). `dbr -c` and the parts of a combined query (`@name`) find theirs so.
pub fn find_connection<'a>(all: &'a [ConnectionProfile], name: &str, listing: &str) -> Result<&'a ConnectionProfile, String> {
    let typed = name.trim();
    let low = typed.to_lowercase();
    // The id first (what can't be two), then the name as spelled, then in any case.
    if let Some(c) = all.iter().find(|c| c.id == typed) {
        return Ok(c);
    }
    for same in
        [all.iter().filter(|c| c.name.trim() == typed).collect::<Vec<_>>(), all.iter().filter(|c| c.name.trim().to_lowercase() == low).collect::<Vec<_>>()]
    {
        match same.as_slice() {
            [] => {}
            [one] => return Ok(one),
            many => {
                return Err(format!(
                    "several connections are named {name:?}: give one's id ({})",
                    many.iter().map(|c| format!("{:?} is {}", c.name, c.id)).collect::<Vec<_>>().join(", ")
                ));
            }
        }
    }
    if all.is_empty() {
        return Err(format!("no connection named {name:?}: none is saved (add one in DataBrain)"));
    }
    let close = close_names(all.iter().map(|c| c.name.as_str()), &low);
    let hint = match close.as_slice() {
        [] => String::new(),
        [one] => format!("; did you mean {one:?}?"),
        many => format!("; did you mean one of {}?", many.iter().map(|n| format!("{n:?}")).collect::<Vec<_>>().join(", ")),
    };
    Err(format!("no connection named {name:?}{hint}{listing}"))
}

/// Up to 5 of `names` close to `typed` (lower case): holding it or held in
/// it, or a few letters off; the closest first.
fn close_names<'a>(names: impl Iterator<Item = &'a str>, typed: &str) -> Vec<&'a str> {
    let mut scored: Vec<(usize, &str)> = names
        .filter_map(|n| {
            let low = n.trim().to_lowercase();
            let d = edit_distance(&low, typed);
            // Held in what was typed only when not a letter or two (`a` is in most words).
            let part = !typed.is_empty() && (low.contains(typed) || (low.chars().count() >= 3 && typed.contains(&low)));
            (part || d <= (typed.chars().count() / 3).max(1)).then_some((if part { 0 } else { d }, n))
        })
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    scored.into_iter().take(5).map(|(_, n)| n).collect()
}

/// Letters to add, remove, change or swap with the next to turn `a` into
/// `b` (Damerau-Levenshtein, optimal string alignment: `saels` is one from
/// `sales`).
fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    // d[i][j]: the distance between a[..i] and b[..j].
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, v) in d[0].iter_mut().enumerate() {
        *v = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut v = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = v;
        }
    }
    d[a.len()][b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_distance_counts_swaps_as_one() {
        assert_eq!(edit_distance("kitten", "sitting"), 3);
        assert_eq!(edit_distance("", "ab"), 2);
        assert_eq!(edit_distance("saels", "sales"), 1);
    }
}

/// One part of a combined query in some SQL (a job step's), resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlPart {
    /// The part's name (the CTE's).
    pub name: String,
    pub connection_id: String,
    pub kind: databrain_connector_core::ConnectorKind,
    /// Its SQL as written, in its connection's dialect.
    pub sql: String,
}

/// SQL (a job step's) read as it runs: its statements that run on its own
/// connection, and its combined queries' parts (each on its connection)
/// and outer queries (on DuckDB, each part read as `results.r0`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SqlPieces {
    pub plain: Vec<String>,
    pub parts: Vec<SqlPart>,
    pub outers: Vec<String>,
    /// Text that may name a part (`AS (@…`) outside a combined query (in a
    /// string, a comment, a statement that isn't one): it runs on its own
    /// connection, but a check that must not miss a part counts it.
    pub loose: bool,
}

/// `sql` (on a `kind` connection) split as a job run splits it, each
/// combined query's parts resolved against `all`. `Err` (the run's
/// message) when a statement has a part it can't read or whose connection
/// doesn't exist.
pub fn sql_pieces(all: &[ConnectionProfile], sql: &str, kind: databrain_connector_core::ConnectorKind) -> Result<SqlPieces, String> {
    use databrain_connector_core::sql::{ConnectionRef, parse_combined, part_ref_positions, split_statements, split_statements_with_parts};
    let mut out = SqlPieces::default();
    if !sql.contains('@') {
        out.plain = split_statements(sql, kind).into_iter().map(|s| s.sql).collect();
        return Ok(out);
    }
    let refs = part_ref_positions(sql);
    let mut covered = 0;
    for s in split_statements_with_parts(sql, kind, &mut |r| part_kind(all, r)) {
        let mut ids: Vec<String> = Vec::new();
        let parsed = parse_combined(&s.sql, &mut |r| {
            let p = match r {
                ConnectionRef::Id(id) => all.iter().find(|c| c.id == *id).ok_or_else(|| format!("no connection has the id {id:?}"))?,
                ConnectionRef::Name(n) => find_connection(all, n, "")?,
            };
            ids.push(p.id.clone());
            Ok(p.config.kind)
        })
        .map_err(|e| e.message)?;
        match parsed {
            Some(c) => {
                covered += refs.iter().filter(|&&at| at >= s.start && at < s.end).count();
                out.outers.push(c.outer_sql(&s.sql, |_| "(SELECT * FROM results.r0)".into()));
                for (p, id) in c.parts.into_iter().zip(ids) {
                    out.parts.push(SqlPart { name: p.name, connection_id: id, kind: p.kind, sql: p.sql });
                }
            }
            None => out.plain.push(s.sql),
        }
    }
    out.loose = covered < refs.len();
    Ok(out)
}

#[cfg(test)]
mod pieces_tests {
    use databrain_connector_core::ConnectorKind;

    use super::*;

    fn conn(id: &str, name: &str, kind: ConnectorKind) -> ConnectionProfile {
        let mut c = databrain_connector_core::ConnectionConfig::new(kind, databrain_auth::AuthMethod::None);
        c.host = Some("h".into());
        ConnectionProfile {
            id: id.into(),
            name: name.into(),
            config: c,
            color: None,
            env: Default::default(),
            folder_id: None,
            has_secret: false,
            ai_policy: Default::default(),
            created_at: 0,
            updated_at: 0,
        }
    }

    /// A step's parts resolve to their connections (by name in any case, or
    /// id); its other statements run on its own; an unknown connection is
    /// the run's refusal; text that may name a part elsewhere is loose.
    #[test]
    fn a_steps_sql_in_pieces() {
        let all = [conn("pg1", "Sales PG", ConnectorKind::Postgres), conn("my1", "crm", ConnectorKind::Mysql)];
        let p = sql_pieces(
            &all,
            "select 1;\nwith o as (@\"sales pg\" select * from orders), c as (@id:my1 select 'it\\'s') select * from o, c",
            ConnectorKind::Sqlite,
        )
        .unwrap();
        assert_eq!(p.plain, ["select 1"]);
        assert_eq!(
            p.parts.iter().map(|x| (x.name.as_str(), x.connection_id.as_str(), x.kind)).collect::<Vec<_>>(),
            [("o", "pg1", ConnectorKind::Postgres), ("c", "my1", ConnectorKind::Mysql)]
        );
        assert_eq!(p.parts[1].sql, "select 'it\\'s'");
        assert!(p.outers[0].contains("results.r0") && !p.outers[0].contains('@'), "{:?}", p.outers);
        assert!(!p.loose);
        let e = sql_pieces(&all, "with a as (@cmr select 1) select * from a", ConnectorKind::Sqlite).unwrap_err();
        assert!(e.contains("no connection named \"cmr\"") && e.contains("crm"), "{e}");
        assert!(sql_pieces(&all, "with a as (@crm select 1 select * from a", ConnectorKind::Sqlite).is_err());
        let plain = sql_pieces(&all, "select '@x' as a", ConnectorKind::Sqlite).unwrap();
        assert!(plain.parts.is_empty() && !plain.loose && plain.plain.len() == 1);
        assert!(sql_pieces(&all, "select 'x as (@crm'", ConnectorKind::Sqlite).unwrap().loose);
        // Which connections a step reads, also when another part names none.
        assert_eq!(
            part_connections(&all, "with o as (@crm select 1), c as (@\"SALES PG\" select 2) select * from o, c", ConnectorKind::Sqlite),
            ["my1", "pg1"]
        );
        assert_eq!(part_connections(&all, "with o as (@crm select 1), x as (@gone select 2) select * from o, x", ConnectorKind::Sqlite), ["my1"]);
        assert!(
            part_connections(&all, "with o as (@crm2 select 1), x as (@gone select 2) select * from o, x", ConnectorKind::Sqlite).is_empty(),
            "@crm2 isn't @crm"
        );
        // `@` that can't start a part (an e-mail, `@>`, a variable) in a WITH query isn't loose.
        for sql in [
            "with a as (select 'x@y.z' as m) select * from a",
            "with a as (select 1 as v) select * from a where '{1}'::int[] @> array[v]",
            "with a as (select @n as v) select v from a",
        ] {
            let p = sql_pieces(&all, sql, ConnectorKind::Postgres).unwrap();
            assert!(!p.loose && p.parts.is_empty() && p.plain.len() == 1, "{sql}: {p:?}");
        }
    }
}

/// The connections `sql`'s combined queries read (on a `kind` connection):
/// as the run resolves them, else (a part it can't read, an unknown
/// connection in another part) every connection a part reference names
/// (`@name`, `@"name"`, `@id:…`, any case), for checks that must not miss
/// one (who uses a connection, sign-in warnings, where rows come from).
pub fn part_connections(all: &[ConnectionProfile], sql: &str, kind: databrain_connector_core::ConnectorKind) -> Vec<String> {
    let mut ids: Vec<String> = match sql_pieces(all, sql, kind) {
        Ok(p) => p.parts.into_iter().map(|p| p.connection_id).collect(),
        Err(_) => {
            let low = sql.to_lowercase();
            // A reference ends where a name can't go on (`@crm` isn't `@crm2`).
            let names = |r: &str| {
                low.match_indices(r).any(|(at, _)| !low[at + r.len()..].starts_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '$')))
            };
            all.iter()
                .filter(|c| {
                    let name = c.name.trim().to_lowercase();
                    [format!("@{name}"), format!("@id:{}", c.id.to_lowercase())].iter().any(|r| names(r))
                        || low.contains(&format!("@\"{}\"", name.replace('"', "\"\"")))
                })
                .map(|c| c.id.clone())
                .collect()
        }
    };
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| seen.insert(id.clone()));
    ids
}

/// `sql` (on a `kind` connection) with its combined queries' parts that
/// name connection `old_name` (`@old`, any case; not `@id:…`, which
/// survives a rename) naming `new_name` instead, for connection `id`
/// renamed from `old_name`; `None` when no part names it. `all` is the
/// connections as they are now: when another one is named `old_name`, the
/// parts name that one and are left as they are.
pub fn rename_part_refs(
    all: &[ConnectionProfile],
    sql: &str,
    kind: databrain_connector_core::ConnectorKind,
    id: &str,
    old_name: &str,
    new_name: &str,
) -> Option<String> {
    use databrain_connector_core::sql::{ConnectionRef, parse_combined, split_statements_with_parts};
    if !sql.contains('@') || find_connection(all, old_name, "").is_ok() {
        return None;
    }
    let me = all.iter().find(|c| c.id == id)?;
    let old = old_name.trim().to_lowercase();
    let is_old = |r: &ConnectionRef| matches!(r, ConnectionRef::Name(n) if n.trim().to_lowercase() == old);
    // Another part naming no connection (yet) doesn't keep this one from
    // being renamed: read it as DuckDB's (only the references are changed).
    let mut resolve =
        |r: &ConnectionRef| if is_old(r) { Some(me.config.kind) } else { part_kind(all, r).or(Some(databrain_connector_core::ConnectorKind::Duckdb)) };
    // Byte ranges of the `@old` references, in `sql`.
    let mut refs: Vec<std::ops::Range<usize>> = Vec::new();
    for s in split_statements_with_parts(sql, kind, &mut resolve) {
        let Ok(Some(c)) = parse_combined(&s.sql, &mut |r| resolve(r).ok_or_else(String::new)) else { continue };
        for p in c.parts.iter().filter(|p| is_old(&p.connection)) {
            refs.push(s.start + p.ref_span.start..s.start + p.ref_span.end);
        }
    }
    if refs.is_empty() {
        return None;
    }
    let plain = !new_name.is_empty()
        && new_name.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '$'))
        && !new_name.to_ascii_lowercase().starts_with("id:");
    // A name another connection has too would name neither: its id then.
    let unique = find_connection(all, new_name, "").is_ok_and(|c| c.id == id);
    let new_ref = match (unique, plain) {
        (false, _) => format!("@id:{id}"),
        (true, true) => format!("@{new_name}"),
        (true, false) => format!("@\"{}\"", new_name.replace('"', "\"\"")),
    };
    let mut out = sql.to_string();
    for r in refs.into_iter().rev() {
        out.replace_range(r, &new_ref);
    }
    Some(out)
}

#[cfg(test)]
mod rename_tests {
    use databrain_connector_core::ConnectorKind;

    use super::*;

    fn conn(id: &str, name: &str) -> ConnectionProfile {
        let mut c = databrain_connector_core::ConnectionConfig::new(ConnectorKind::Postgres, databrain_auth::AuthMethod::None);
        c.host = Some("h".into());
        ConnectionProfile {
            id: id.into(),
            name: name.into(),
            config: c,
            color: None,
            env: Default::default(),
            folder_id: None,
            has_secret: false,
            ai_policy: Default::default(),
            created_at: 0,
            updated_at: 0,
        }
    }

    /// A renamed connection's `@old` parts name it anew (quoted when the new
    /// name needs it); `@id:…`, other connections' parts, text outside a
    /// part and a name another connection took are left as written.
    #[test]
    fn renamed_connections_parts() {
        let all = [conn("a", "Sales PG"), conn("b", "crm")];
        let sql = "with o as (@sales select 1 /* @sales */), p as (@\"SALES\"  select 2), q as (@id:a select 3), c as (@crm select '@sales') select * from o, p, q, c";
        let out = rename_part_refs(&all, sql, ConnectorKind::Sqlite, "a", "sales", "Sales PG").unwrap();
        assert_eq!(
            out,
            "with o as (@\"Sales PG\" select 1 /* @sales */), p as (@\"Sales PG\"  select 2), q as (@id:a select 3), c as (@crm select '@sales') select * from o, p, q, c"
        );
        assert_eq!(
            rename_part_refs(&[conn("a", "sales_pg")], "with o as (@sales select 1) select * from o", ConnectorKind::Sqlite, "a", "sales", "sales_pg").unwrap(),
            "with o as (@sales_pg select 1) select * from o"
        );
        // A comment before the reference holding `@`, another part naming no
        // connection, and several statements: only the references change.
        let sql =
            "select 1;\nwith o as (/* by @bob */ @sales select 1), x as (@gone select 2) select * from o, x;\nwith p as (@sales select 3) select * from p";
        assert_eq!(
            rename_part_refs(&all, sql, ConnectorKind::Sqlite, "a", "sales", "Sales PG").unwrap(),
            "select 1;\nwith o as (/* by @bob */ @\"Sales PG\" select 1), x as (@gone select 2) select * from o, x;\nwith p as (@\"Sales PG\" select 3) select * from p"
        );
        // Renamed to a name another connection has too: by its id.
        let twice = [conn("a", "crm2"), conn("b", "crm2")];
        assert_eq!(
            rename_part_refs(&twice, "with o as (@sales select 1) select * from o", ConnectorKind::Sqlite, "a", "sales", "crm2").unwrap(),
            "with o as (@id:a select 1) select * from o"
        );
        // Nothing names it; or another connection is named so now.
        assert_eq!(rename_part_refs(&all, "with c as (@crm select 1) select * from c", ConnectorKind::Sqlite, "a", "sales", "Sales PG"), None);
        assert_eq!(rename_part_refs(&all, "with c as (@crm select 1) select * from c", ConnectorKind::Sqlite, "a", "crm", "Sales PG"), None);
    }
}
