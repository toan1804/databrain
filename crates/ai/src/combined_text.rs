//! Whether editor text may go to the AI when it holds combined statements
//! (docs/design/combined-phase3.md §0). A combined statement's parts name
//! other connections (`@crm`), and their SQL and names are theirs: the text
//! goes to a provider only when every part's connection allows the AI and
//! that provider. The UI clips what it sends to what passes; this is the
//! backend's check of what arrives, and it fails closed: what can't be read
//! is refused, not taken as "not combined".

use std::ops::Range;

use databrain_connector_core::ConnectorKind;
use databrain_connector_core::sql::{ConnectionRef, parse_combined, part_ref_positions, split_statements_with_parts};
use databrain_workspace::{ConnectionProfile, find_connection, part_kind};

const AI_OFF: &str = "a combined statement in it has a part on a connection where the AI is off";
const NOT_MCP: &str = "a combined statement in it has a part on a connection that isn't shared with MCP";
const PROVIDER: &str = "a combined statement in it has a part on a connection that doesn't allow this AI provider";
const UNREADABLE: &str =
    "a combined statement in it can't be read (an unknown connection, or a part that isn't closed), so its parts' connections can't be checked";
const CUT: &str = "it holds a part of a combined statement without the start of the statement (its WITH), so the part's connection can't be checked";

/// Why `text` can't go to the AI provider `provider` (`None` over MCP,
/// where only the AI switch applies), or `None` when it may: it holds no
/// part, or only parts on connections that allow it. `kind` is the editor's
/// connection's (how its statements split); `all` the saved connections.
/// Every part reference in it must be in a statement that reads as a
/// combined one whose parts all pass, so a window that starts after a
/// statement's `WITH` is refused. A window that starts inside a part's
/// body, after its `@connection`, can't be told from SQL of the editor's
/// own connection: the UI clips ghost text's window to the part there.
pub fn refusal(all: &[ConnectionProfile], text: &str, kind: ConnectorKind, provider: Option<&str>) -> Option<String> {
    refusal_for(all, text, kind, provider, false)
}

/// [`refusal`]; `mcp`: for an MCP client, which also needs every part's
/// connection shared with MCP.
pub fn refusal_for(all: &[ConnectionProfile], text: &str, kind: ConnectorKind, provider: Option<&str>, mcp: bool) -> Option<String> {
    let refs = part_ref_positions(text);
    if refs.is_empty() {
        return None;
    }
    let mut passed: Vec<Range<usize>> = Vec::new();
    for s in split_statements_with_parts(text, kind, &mut |r| part_kind(all, r)) {
        if !refs.iter().any(|r| (s.start..s.end).contains(r)) {
            continue;
        }
        if let Some(why) = statement_refusal(all, &s.sql, provider, mcp) {
            return Some(why.into());
        }
        passed.push(s.start..s.end);
    }
    refs.iter().any(|r| !passed.iter().any(|p| p.contains(r))).then(|| CUT.into())
}

/// [`refusal`] for one statement holding a part reference.
fn statement_refusal(all: &[ConnectionProfile], sql: &str, provider: Option<&str>, mcp: bool) -> Option<&'static str> {
    let mut why = None;
    let parsed = parse_combined(sql, &mut |r| {
        let p = match r {
            ConnectionRef::Id(id) => all.iter().find(|c| c.id == *id).ok_or_else(String::new)?,
            ConnectionRef::Name(n) => find_connection(all, n, "")?,
        };
        if !p.ai_policy.ai_enabled {
            why.get_or_insert(AI_OFF);
        } else if mcp && !p.ai_policy.mcp_enabled {
            why.get_or_insert(NOT_MCP);
        } else if !crate::policy::provider_allowed(&p.ai_policy, provider) {
            why.get_or_insert(PROVIDER);
        }
        Ok(p.config.kind)
    });
    match parsed {
        Ok(Some(_)) => why,
        // A reference that doesn't read as a part: what it names can't be told.
        Ok(None) => Some(CUT),
        Err(_) => Some(UNREADABLE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use databrain_connector_core::ConnectionConfig;
    use databrain_workspace::{AiPolicy, EnvTag};

    fn conn(id: &str, name: &str, kind: ConnectorKind, ai: AiPolicy) -> ConnectionProfile {
        ConnectionProfile {
            id: id.into(),
            name: name.into(),
            config: ConnectionConfig::new(kind, databrain_auth::AuthMethod::None),
            color: None,
            env: EnvTag::Dev,
            folder_id: None,
            has_secret: false,
            ai_policy: ai,
            created_at: 0,
            updated_at: 0,
        }
    }

    fn all() -> Vec<ConnectionProfile> {
        vec![
            conn("c1", "Sales PG", ConnectorKind::Postgres, AiPolicy::default()),
            conn("c2", "crm", ConnectorKind::Mysql, AiPolicy::default()),
            conn("c3", "Payroll", ConnectorKind::Postgres, AiPolicy { ai_enabled: false, ..Default::default() }),
            conn("c4", "Local only", ConnectorKind::Mssql, AiPolicy { allowed_providers: vec!["local".into()], ..Default::default() }),
            conn("c5", "Mongo", ConnectorKind::Mongodb, AiPolicy::default()),
            conn("c6", "Mongo HR", ConnectorKind::Mongodb, AiPolicy { ai_enabled: false, ..Default::default() }),
            conn("c7", "Graph", ConnectorKind::Neo4j, AiPolicy::default()),
        ]
    }

    fn check(text: &str, provider: &str) -> Option<String> {
        refusal(&all(), text, ConnectorKind::Postgres, Some(provider))
    }

    #[test]
    fn text_whose_parts_all_allow_the_ai_passes() {
        assert_eq!(check("select 1; select * from t where a = :x", "cloud"), None);
        let q = "WITH o AS (@\"Sales PG\" SELECT id FROM orders), c AS (@crm SELECT id FROM customers) SELECT * FROM o JOIN c USING (id)";
        assert_eq!(check(q, "cloud"), None);
        // By id, and a provider the part allows.
        assert_eq!(check("with a as (@id:c4 select 1) select * from a", "local"), None);
        // Two combined statements that both pass, and other SQL around them.
        assert_eq!(check(&format!("select 1;\n{q};\nwith b as (@crm select 2) select * from b;\nselect 2"), "cloud"), None);
        // Over MCP (no provider), only the AI switch counts.
        assert_eq!(refusal(&all(), "with a as (@id:c4 select 1) select * from a", ConnectorKind::Postgres, None), None);
        // SQL Server variables aren't parts.
        assert_eq!(refusal(&all(), "select * from t where id in (@a, @b)", ConnectorKind::Mssql, Some("cloud")), None);
    }

    #[test]
    fn text_with_a_part_that_doesnt_allow_the_ai_is_refused() {
        // For an MCP client, a part on a connection not shared with MCP;
        // the same text passes for the chat, and a shared part passes both.
        let mut conns = all();
        conns.push(conn("c8", "Internal", ConnectorKind::Postgres, AiPolicy { mcp_enabled: false, ..Default::default() }));
        conns.iter_mut().filter(|c| c.id != "c8").for_each(|c| c.ai_policy.mcp_enabled = true);
        let internal = "with a as (@Internal select 1) select * from a";
        assert_eq!(refusal_for(&conns, internal, ConnectorKind::Postgres, None, true).as_deref(), Some(NOT_MCP));
        assert_eq!(refusal_for(&conns, internal, ConnectorKind::Postgres, Some("cloud"), false), None);
        assert_eq!(refusal_for(&conns, "with a as (@crm select 1) select * from a", ConnectorKind::Postgres, None, true), None);

        let off = "with o as (@\"Sales PG\" select 1), p as (@Payroll select salary from staff) select * from o, p";
        assert_eq!(check(off, "cloud").as_deref(), Some(AI_OFF));
        assert_eq!(check("with a as (@\"Local only\" select 1) select * from a", "cloud").as_deref(), Some(PROVIDER));
        // The second combined statement of a window, after one that passes.
        let two = format!("with a as (@crm select 1) select * from a;\nselect 2;\n{off}");
        assert_eq!(check(&two, "cloud").as_deref(), Some(AI_OFF));
        // A window that starts after the WITH: its parts can't be told.
        assert_eq!(check("1), p as (@Payroll select salary from staff) select * from o, p", "cloud").as_deref(), Some(CUT));
        assert_eq!(check("select 1), p as (@crm select 2) select * from p", "cloud").as_deref(), Some(CUT));
        // An unknown connection, a part that isn't closed, a Neo4j part (not yet a part).
        assert_eq!(check("with a as (@nope select 1) select * from a", "cloud").as_deref(), Some(UNREADABLE));
        assert_eq!(check("with a as (@crm select 1 select * from a", "cloud").as_deref(), Some(UNREADABLE));
        assert_eq!(check("with a as (@Graph MATCH (n) RETURN n) select * from a", "cloud").as_deref(), Some(UNREADABLE));
        // A MongoDB part is checked as any part: its connection decides.
        assert_eq!(check("with a as (@Mongo db.x.find({a: ')'})) select * from a", "cloud"), None);
        assert_eq!(check("with a as (@\"Mongo HR\" db.staff.find({})) select * from a", "cloud").as_deref(), Some(AI_OFF));
        // Loose: a reference in a comment of a statement that isn't combined.
        assert_eq!(check("select 1 -- with a as (@crm\n", "cloud").as_deref(), Some(CUT));
    }
}
