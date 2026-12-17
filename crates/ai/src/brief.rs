//! The session bot's brief: what DataBrain knows locally about the editor
//! in front and its connection. The tables the editor's SQL names, the
//! tables the user's latest runs used, the most used ones (learned from
//! history), and the last failed run. Read from the workspace only: no
//! database and no AI call. The bot hands its "Ask AI" questions to the
//! assistant, which applies the connection's AI policy as for any question.

use std::collections::HashSet;

use databrain_connector_core::tables::table_refs;
use databrain_workspace::{ConnectionProfile, HistoryQuery, NoteStatus, Origin, RunStatus, TableUsage, Workspace, target_mentions};
use serde::Serialize;

use crate::catalog::AiTables;
use crate::learn::Resolver;
use crate::types::Result;

/// The user's latest runs read for recent tables.
pub const RECENT_RUNS: u32 = 40;
/// Tables listed per section.
pub const MAX_TABLES: usize = 8;
/// Most used tables listed.
pub const MAX_MOST_USED: usize = 5;
/// The last failure's error text is cut to this many characters.
pub const MAX_ERROR_CHARS: usize = 300;

#[derive(Debug, Clone, Serialize, PartialEq, ts_rs::TS)]
#[ts(export)]
pub struct BriefTable {
    /// `schema.name` when the table was placed, else the name as written.
    pub name: String,
    /// Placed in the knowledge index or the explorer cache.
    pub known: bool,
    /// Named with its schema (`sales.ordrs`), that schema's listing is in the
    /// explorer cache, and nothing in it has this name: likely a wrong name.
    /// False whenever the bot can't tell (no schema, a schema never listed).
    pub missing: bool,
    /// `table`, `view`… when known.
    pub kind: Option<String>,
    pub comment: Option<String>,
    #[ts(as = "Option<f64>")]
    pub row_estimate: Option<i64>,
    /// Approved knowledge notes about the table or its columns.
    pub notes: usize,
    /// The editor's SQL writes to it (`insert`, `update`…).
    pub written: bool,
    /// When a run last used it (recent tables only), ms.
    #[ts(as = "Option<f64>")]
    pub last_used: Option<i64>,
}

#[derive(Debug, Clone, Serialize, PartialEq, ts_rs::TS)]
#[ts(export)]
pub struct BriefFailure {
    pub sql: String,
    pub error: String,
    #[ts(as = "f64")]
    pub at: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq, ts_rs::TS)]
#[ts(export)]
pub struct SessionBrief {
    pub connection_name: String,
    /// The connector kind's id (`postgres`…).
    pub kind: String,
    /// Tables the editor's SQL names: those it writes first (a table both
    /// written and read is marked written), then those it reads, in order.
    pub editor: Vec<BriefTable>,
    /// Tables of the user's latest successful runs on the connection, latest first.
    pub recent: Vec<BriefTable>,
    /// Most used tables, learned from history (empty when learning is off).
    pub most_used: Vec<TableUsage>,
    /// The user's latest run failed: its statement and error.
    pub last_failure: Option<BriefFailure>,
    /// The connection has a knowledge index (an index run finished once).
    pub indexed: bool,
}

/// Runs the user made: not the assistant's or an MCP client's.
fn by_user(o: Origin) -> bool {
    !matches!(o, Origin::Ai | Origin::Mcp)
}

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() } else { format!("{}…", s.chars().take(max).collect::<String>()) }
}

pub fn session_brief(ws: &Workspace, profile: &ConnectionProfile, sql: &str) -> Result<SessionBrief> {
    let kind = profile.config.kind;
    let names = Resolver::new(ws, profile);
    // Facts through the AI's view of the tables (its scope and table rules):
    // the brief's tables can go to the assistant from its "Ask AI" questions.
    let facts = AiTables::with_profile(ws, profile);
    // Not placed: wrong only when its schema was listed whole without it (a table function there is listed too).
    let missing = |parts: &[String]| match parts.split_last() {
        Some((name, qual)) if !qual.is_empty() => facts.listed_without(&qual.join("."), name).unwrap_or(false),
        _ => false,
    };
    let notes: Vec<String> = ws.kn_notes(&profile.id)?.into_iter().filter(|n| n.status == NoteStatus::Approved).filter_map(|n| n.target).collect();
    let table = |parts: &[String], written: bool, last_used: Option<i64>| -> BriefTable {
        match names.lookup(parts) {
            Some((schema, name)) => {
                let o = facts.get(&format!("{schema}.{name}")).ok().flatten();
                // Notes count only for a table the AI may see.
                let noted = if o.is_some() { notes.iter().filter(|t| target_mentions(t, &schema, &name)).count() } else { 0 };
                BriefTable {
                    name: format!("{schema}.{name}"),
                    known: true,
                    missing: false,
                    kind: o.as_ref().map(|o| o.kind.clone()),
                    comment: o.as_ref().and_then(|o| o.comment.clone()).filter(|c| !c.trim().is_empty()),
                    row_estimate: o.and_then(|o| o.row_estimate),
                    notes: noted,
                    written,
                    last_used,
                }
            }
            None => BriefTable {
                name: parts.join("."),
                known: false,
                missing: missing(parts),
                kind: None,
                comment: None,
                row_estimate: None,
                notes: 0,
                written,
                last_used,
            },
        }
    };

    let mut editor: Vec<BriefTable> = Vec::new();
    // Like learning, very long SQL (generated scripts, data loads) is not parsed.
    let refs = if sql.len() > crate::learn::MAX_SQL_BYTES { Default::default() } else { table_refs(sql, kind) };
    for (parts, written) in refs.writes.iter().map(|p| (p, true)).chain(refs.reads.iter().map(|p| (p, false))) {
        let t = table(parts, written, None);
        if !editor.iter().any(|e| e.name.eq_ignore_ascii_case(&t.name)) {
            editor.push(t);
        }
    }
    editor.truncate(MAX_TABLES);

    let runs = ws.list_history(&HistoryQuery { connection_id: Some(profile.id.clone()), limit: Some(RECENT_RUNS), exclude_ai: true, ..Default::default() })?;
    let runs: Vec<_> = runs.into_iter().filter(|h| by_user(h.origin)).collect();
    let last_failure = runs.first().filter(|h| h.status == RunStatus::Error).map(|h| BriefFailure {
        sql: cut(h.sql.trim(), MAX_ERROR_CHARS),
        error: cut(h.error.as_deref().unwrap_or("").trim(), MAX_ERROR_CHARS),
        at: h.started_at,
    });
    let mut recent: Vec<BriefTable> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for h in runs.iter().filter(|h| h.status == RunStatus::Success) {
        if h.sql.len() > crate::learn::MAX_SQL_BYTES {
            continue;
        }
        for parts in table_refs(&h.sql, kind).reads {
            let t = table(&parts, false, Some(h.started_at));
            if seen.insert(t.name.to_lowercase()) {
                recent.push(t);
            }
        }
        if recent.len() >= MAX_TABLES {
            break;
        }
    }
    recent.truncate(MAX_TABLES);

    let mut most_used = ws.table_usage(&profile.id)?;
    most_used.truncate(MAX_MOST_USED);
    let indexed = ws.kn_state(&profile.id)?.is_some();

    Ok(SessionBrief { connection_name: profile.name.clone(), kind: kind.as_str().to_string(), editor, recent, most_used, last_failure, indexed })
}

#[cfg(test)]
mod tests {
    use super::*;
    use databrain_auth::AuthMethod;
    use databrain_connector_core::{ColumnInfo, ConnectionConfig, ConnectorKind, DbObject, ObjectKind};
    use databrain_workspace::{AiPolicy, EnvTag, KnNote, KnObject, NewHistory};

    fn setup() -> (Workspace, ConnectionProfile) {
        let ws = Workspace::open_in_memory().unwrap();
        let mut config = ConnectionConfig::new(ConnectorKind::Postgres, AuthMethod::Password { user: "me".into() });
        config.database = Some("app".into());
        let p = ws
            .save_connection(ConnectionProfile {
                id: String::new(),
                name: "shop".into(),
                config,
                color: None,
                env: EnvTag::Dev,
                folder_id: None,
                has_secret: false,
                ai_policy: AiPolicy::default(),
                created_at: 0,
                updated_at: 0,
            })
            .unwrap();
        let obj = |schema: &str, name: &str, comment: Option<&str>| KnObject {
            schema: schema.into(),
            name: name.into(),
            kind: "table".into(),
            comment: comment.map(str::to_string),
            row_estimate: Some(42),
            columns: vec![ColumnInfo { name: "id".into(), data_type: "int".into(), nullable: false, is_primary_key: true, default: None, comment: None }],
            foreign_keys: vec![],
        };
        ws.kn_upsert_objects(&p.id, &[obj("sales", "orders", Some("One row per order")), obj("sales", "customers", None), obj("public", "audit", None)])
            .unwrap();
        (ws, p)
    }

    fn run(ws: &Workspace, p: &ConnectionProfile, sql: &str, origin: Origin, at: i64, ok: bool) {
        ws.add_history(NewHistory {
            origin,
            connection_id: Some(p.id.clone()),
            sql: sql.into(),
            started_at: at,
            status: Some(if ok { RunStatus::Success } else { RunStatus::Error }),
            error: (!ok).then(|| "relation \"sales.ordrs\" does not exist".into()),
            ..Default::default()
        })
        .unwrap();
    }

    #[test]
    fn a_table_the_ai_may_not_read_shows_no_facts_or_notes() {
        let (ws, mut p) = setup();
        p.ai_policy.read_deny = vec!["sales.orders".into()];
        let p = ws.save_connection(p).unwrap();
        ws.kn_save_note(KnNote {
            id: String::new(),
            connection_id: p.id.clone(),
            target: Some("sales.orders".into()),
            body: "private".into(),
            author: "me".into(),
            status: NoteStatus::Approved,
            created_at: 0,
            replaces: None,
        })
        .unwrap();
        let b = session_brief(&ws, &p, "select * from sales.orders join sales.customers using (id)").unwrap();
        let (orders, customers) = (&b.editor[0], &b.editor[1]);
        assert_eq!(orders.name, "sales.orders");
        assert_eq!((orders.comment.as_deref(), orders.row_estimate, orders.notes, orders.kind.as_deref()), (None, None, 0, None), "denied: nothing of it");
        assert_eq!((customers.row_estimate, customers.kind.as_deref()), (Some(42), Some("table")), "allowed: as before");
    }

    #[test]
    fn editor_tables_are_placed_with_what_the_index_knows() {
        let (ws, p) = setup();
        ws.kn_save_note(KnNote {
            id: String::new(),
            connection_id: p.id.clone(),
            target: Some("sales.orders.status".into()),
            body: "status 'paid' means settled".into(),
            author: "me".into(),
            status: NoteStatus::Approved,
            created_at: 0,
            replaces: None,
        })
        .unwrap();
        let b = session_brief(&ws, &p, "insert into public.audit select * from sales.orders o join sales.customers c on c.id = o.id; select * from nowhere")
            .unwrap();
        let names: Vec<&str> = b.editor.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["public.audit", "sales.orders", "sales.customers", "nowhere"]);
        assert!(b.editor[0].written && !b.editor[1].written);
        let orders = &b.editor[1];
        assert!(orders.known);
        assert_eq!(orders.comment.as_deref(), Some("One row per order"));
        assert_eq!(orders.row_estimate, Some(42));
        assert_eq!(orders.notes, 1, "a note on one of its columns counts");
        assert!(!b.editor[3].known, "a name the index doesn't have stays as written");
        assert_eq!((b.connection_name.as_str(), b.kind.as_str()), ("shop", "postgres"));
    }

    #[test]
    fn a_name_is_missing_only_from_a_schema_listed_whole() {
        let (ws, p) = setup();
        let o = |name: &str, kind: ObjectKind| DbObject { schema: "sales".into(), name: name.into(), kind, comment: None, row_estimate: None };
        ws.meta_put_schema(&p.id, "sales", &[o("orders", ObjectKind::Table), o("totals", ObjectKind::Function)]).unwrap();
        let b = session_brief(&ws, &p, "select * from sales.ordrs, SALES.Totals(1), crm.leads, ordrs, generate_series(1, 3)").unwrap();
        let missing: Vec<(&str, bool)> = b.editor.iter().map(|t| (t.name.as_str(), t.missing)).collect();
        assert_eq!(
            missing,
            [
                // Listed, and not there.
                ("sales.ordrs", true),
                // In the listing (a function), whatever the case.
                ("SALES.Totals", false),
                // A schema never listed: can't tell.
                ("crm.leads", false),
                // No schema: it could be in any of them (or a function, a system view).
                ("ordrs", false),
                ("generate_series", false),
            ]
        );
        assert!(b.editor.iter().filter(|t| t.name.starts_with("sales.o")).all(|t| !t.known));

        // A name the AI's table rules hide: nothing said about it either way.
        let mut p = p;
        p.ai_policy.read_deny = vec!["sales.ordrs".into()];
        let p = ws.save_connection(p).unwrap();
        let b = session_brief(&ws, &p, "select * from sales.ordrs").unwrap();
        assert!(!b.editor[0].missing);
    }

    #[test]
    fn recent_tables_come_from_the_users_runs_only() {
        let (ws, p) = setup();
        run(&ws, &p, "select * from sales.customers", Origin::User, 1_000, true);
        run(&ws, &p, "select * from sales.orders", Origin::Job, 2_000, true);
        run(&ws, &p, "select * from public.audit", Origin::Ai, 3_000, true);
        run(&ws, &p, "select * from public.audit", Origin::Mcp, 3_500, true);
        run(&ws, &p, "select * from sales.customers where id = 1", Origin::User, 4_000, true);
        let b = session_brief(&ws, &p, "").unwrap();
        let recent: Vec<(&str, Option<i64>)> = b.recent.iter().map(|t| (t.name.as_str(), t.last_used)).collect();
        assert_eq!(recent, [("sales.customers", Some(4_000)), ("sales.orders", Some(2_000))], "latest first, once each; the assistant's runs left out");
        assert!(b.editor.is_empty());
        assert_eq!(b.last_failure, None);
    }

    #[test]
    fn the_last_failure_is_shown_only_while_it_is_the_latest_run() {
        let (ws, p) = setup();
        run(&ws, &p, "select * from sales.ordrs", Origin::User, 1_000, false);
        let f = session_brief(&ws, &p, "").unwrap().last_failure.unwrap();
        assert_eq!(f.sql, "select * from sales.ordrs");
        assert!(f.error.contains("does not exist"));
        assert!(session_brief(&ws, &p, "").unwrap().recent.is_empty(), "a failed run's tables are not recent");

        run(&ws, &p, "select 1 from sales.orders", Origin::Ai, 2_000, true);
        assert!(session_brief(&ws, &p, "").unwrap().last_failure.is_some(), "the assistant's run doesn't hide it");
        run(&ws, &p, "select 1 from sales.orders", Origin::User, 3_000, true);
        assert_eq!(session_brief(&ws, &p, "").unwrap().last_failure, None);
    }

    #[test]
    fn very_long_sql_is_not_parsed() {
        let (ws, p) = setup();
        let long = format!("select * from sales.orders /* {} */", "x".repeat(crate::learn::MAX_SQL_BYTES));
        assert!(session_brief(&ws, &p, &long).unwrap().editor.is_empty());
        assert_eq!(session_brief(&ws, &p, "select * from sales.orders").unwrap().editor.len(), 1);
    }

    #[test]
    fn long_text_is_cut() {
        assert_eq!(cut("abcdef", 3), "abc…");
        assert_eq!(cut("abc", 3), "abc");
        assert_eq!(cut("ééé", 2), "éé…");
    }
}
