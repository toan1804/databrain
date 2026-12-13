use super::*;
use crate::migrations::MIGRATIONS;
use databrain_auth::AuthMethod;
use databrain_connector_core::ConnectionConfig;
use databrain_connector_core::ConnectorKind;
use databrain_connector_core::{DbObject, ObjectKind};
use rusqlite::params;

fn profile(name: &str) -> ConnectionProfile {
    ConnectionProfile {
        id: String::new(),
        name: name.into(),
        config: {
            let mut c = ConnectionConfig::new(ConnectorKind::Postgres, AuthMethod::Password { user: "me".into() });
            c.host = Some("db.local".into());
            c.port = Some(5432);
            c.database = Some("app".into());
            c
        },
        color: Some("#ef4444".into()),
        env: EnvTag::Prod,
        folder_id: None,
        has_secret: true,
        ai_policy: AiPolicy::default(),
        created_at: 0,
        updated_at: 0,
    }
}

/// Password forms the SQL-only redaction kept in clear: what history and
/// job logs store now matches the AI audit log, and older rows are
/// cleaned once.
const SECRET_FORMS: [&str; 7] = [
    "ATTACH 'postgres://u:pw1@h/db' AS p (TYPE postgres)",
    "CHANGE MASTER TO MASTER_USER='r', MASTER_PASSWORD='pw2'",
    "db.createUser({user: \"app\", pwd: \"pw3\", roles: []})",
    "EXEC sp_addlinkedsrvlogin @rmtsrvname = 'S', @rmtuser = 'u', @rmtpassword = 'pw4'",
    "select dblink_connect('host=h user=u password=pw5')",
    "select * from openrowset('MSDASQL', 'Driver={SQL Server};UID=u;PWD=pw6;', 'select 1')",
    "load 'https://h/x?user=u&password=pw7'",
];

fn clear(text: &str) -> bool {
    (1..=7).any(|i| text.contains(&format!("pw{i}")))
}

#[test]
fn history_and_job_logs_redact_like_the_audit_log() {
    let ws = Workspace::open_in_memory().unwrap();
    for sql in SECRET_FORMS {
        ws.add_history(NewHistory { sql: sql.into(), error: Some(format!("failed: {sql}")), ..Default::default() }).unwrap();
        assert!(!clear(&crate::jobs::log_sql(sql)), "job log: {sql}");
    }
    let kept = ws.list_history(&HistoryQuery { limit: Some(50), ..Default::default() }).unwrap();
    assert_eq!(kept.len(), 7);
    for h in kept {
        assert!(!clear(&h.sql) && !h.error.as_deref().is_some_and(clear), "{} / {:?}", h.sql, h.error);
        assert!(h.sql.contains("***"), "{}", h.sql);
    }
}

#[test]
fn redacts_kept_history_again_with_the_full_redaction() {
    let dir = std::env::temp_dir().join(format!("databrain-ws-redact-sql-{}", crate::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("ws.db");
    {
        let ws = Workspace::open(&path).unwrap();
        let c = ws.conn.lock();
        // As the v1 pass left them.
        for sql in SECRET_FORMS {
            c.execute("INSERT INTO query_history (sql, started_at, duration_ms, status) VALUES (?1, 0, 0, 'success')", [sql]).unwrap();
        }
        c.execute("DELETE FROM maintenance WHERE name = 'secrets_redacted_v2'", []).unwrap();
    }
    let ws = Workspace::open(&path).unwrap();
    let kept: Vec<String> = ws.conn.lock().prepare("SELECT sql FROM query_history").unwrap().query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
    assert_eq!(kept.len(), 7);
    assert!(kept.iter().all(|s| !clear(s)), "{kept:?}");
    drop(ws);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn connections_crud() {
    let ws = Workspace::open_in_memory().unwrap();
    let saved = ws.save_connection(profile("Prod DB")).unwrap();
    assert!(!saved.id.is_empty());
    assert_eq!(saved.env, EnvTag::Prod);
    assert_eq!(saved.ai_policy, AiPolicy::default());
    assert_eq!(saved.config.host.as_deref(), Some("db.local"));
    let mut edited = saved.clone();
    edited.name = "Production".into();
    ws.save_connection(edited).unwrap();
    let all = ws.list_connections().unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].name, "Production");
    assert_eq!(all[0].created_at, saved.created_at);
    ws.delete_connection(&saved.id).unwrap();
    assert!(ws.list_connections().unwrap().is_empty());
    assert!(ws.save_connection(profile("  ")).is_err());
}

/// `dbr` reads the saved connections without writing to the workspace
/// (the app may have it open): this version's file is read (no WAL or
/// schema change made), another version's isn't.
#[test]
fn connections_are_read_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workspace.db");
    assert!(Workspace::read_connections(&path).is_none(), "no file");
    {
        let ws = Workspace::open(&path).unwrap();
        ws.save_connection(profile("Prod DB")).unwrap();
        ws.save_connection(profile("Archive")).unwrap();
    }
    let before = std::fs::read(&path).unwrap();
    let all = Workspace::read_connections(&path).unwrap();
    assert_eq!(all.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Archive", "Prod DB"]);
    assert_eq!(std::fs::read(&path).unwrap(), before, "nothing written");
    // A newer DataBrain's workspace: not read (nor changed) here.
    Connection::open(&path).unwrap().pragma_update(None, "user_version", (MIGRATIONS.len() + 1) as i64).unwrap();
    assert!(Workspace::read_connections(&path).is_none());
    let v: i64 = Connection::open(&path).unwrap().query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(v as usize, MIGRATIONS.len() + 1);
}

/// Deleting a connection leaves nothing of what only belonged to it: every
/// table with a `connection_id` but those kept on purpose (their
/// connection becomes unset), and its settings. A table added later is
/// checked too.
#[test]
fn deleting_a_connection_leaves_nothing_of_it() {
    let ws = Workspace::open_in_memory().unwrap();
    let mut p = profile("Prod DB");
    let saved = ws.save_connection(p.clone()).unwrap();
    let id = saved.id.clone();
    let other = ws.save_connection(profile("Other")).unwrap().id;
    let fill = |c: &str| {
        let col = |n: &str| databrain_connector_core::ColumnInfo {
            name: n.into(),
            data_type: "int".into(),
            nullable: true,
            is_primary_key: false,
            default: None,
            comment: None,
        };
        let k = KnObject {
            schema: "s".into(),
            name: "t".into(),
            kind: "table".into(),
            comment: None,
            row_estimate: None,
            columns: vec![col("id")],
            foreign_keys: vec![],
        };
        ws.meta_put_schemas(c, None, &[databrain_connector_core::SchemaInfo { name: "s".into(), is_default: true, catalog: None }]).unwrap();
        ws.meta_put_schema(c, "s", &[DbObject { schema: "s".into(), name: "v".into(), kind: ObjectKind::View, comment: None, row_estimate: None }]).unwrap();
        ws.meta_view_sql_put(c, "s", "v", "select 1").unwrap();
        ws.kn_replace_schema(c, "s", std::slice::from_ref(&k)).unwrap();
        ws.kn_set_state(&KnState { connection_id: c.into(), indexed_at: 1, objects: 1, schemas: vec!["s".into()], error: None }).unwrap();
        ws.kn_save_note(KnNote {
            id: String::new(),
            connection_id: c.into(),
            target: Some("s.t".into()),
            body: "rows of t".into(),
            author: "user".into(),
            status: NoteStatus::Approved,
            created_at: 0,
            replaces: None,
        })
        .unwrap();
        // A schema list without `s`: its tables are kept for the AI (ai_kept).
        ws.meta_put_schemas(c, None, &[]).unwrap();
        ws.kn_set_fingerprint(c, "s", Some("f")).unwrap();
        // And a schema still listed, with a view's definition.
        ws.meta_put_schema(c, "u", &[DbObject { schema: "u".into(), name: "v".into(), kind: ObjectKind::View, comment: None, row_estimate: None }]).unwrap();
        ws.meta_put_table(c, "u", "v", &[col("id")], Some(&[])).unwrap();
        ws.meta_view_sql_put(c, "u", "v", "select 1").unwrap();
    };
    fill(&id);
    fill(&other);
    // Pointed elsewhere: the next index asks (a setting of the connection).
    p.id = id.clone();
    p.created_at = saved.created_at;
    p.config.host = Some("elsewhere.local".into());
    ws.save_connection(p).unwrap();
    assert!(ws.ai_index_must_choose(&id));
    fill(&id);

    ws.delete_connection(&id).unwrap();
    // Kept on purpose, their connection unset: the user's queries, history,
    // notebooks, outputs, tabs and AI conversations and audit.
    const KEPT: [&str; 7] = ["saved_queries", "query_history", "tabs", "ai_sessions", "ai_audit", "notebooks", "outputs"];
    let c = ws.conn.lock();
    let tables: Vec<String> = c
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND sql LIKE '%connection_id%'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert!(tables.len() > 15, "{tables:?}");
    for t in tables.iter().filter(|t| !KEPT.contains(&t.as_str())) {
        let left: i64 = c.query_row(&format!("SELECT count(*) FROM \"{t}\" WHERE connection_id = ?1"), [&id], |r| r.get(0)).unwrap();
        assert_eq!(left, 0, "{t} keeps rows of the deleted connection");
    }
    let settings: i64 = c.query_row("SELECT count(*) FROM settings WHERE instr(key, ?1) > 0", [&id], |r| r.get(0)).unwrap();
    assert_eq!(settings, 0, "a setting of the deleted connection is left");
    // The other connection keeps everything.
    for t in ["meta_objects", "meta_columns", "meta_views", "kn_notes", "kn_state", "kn_schema_state", "ai_scope", "ai_kept"] {
        let n: i64 = c.query_row(&format!("SELECT count(*) FROM {t} WHERE connection_id = ?1"), [&other], |r| r.get(0)).unwrap();
        assert!(n > 0, "{t} of the other connection");
    }
}

/// A note and its search row are written together: an import that fails
/// halfway changes nothing, and a save that can't write the search row
/// leaves no note the AI can't find.
#[test]
fn note_writes_are_all_or_nothing() {
    let ws = Workspace::open_in_memory().unwrap();
    let note = |body: &str| KnNote {
        id: String::new(),
        connection_id: "c".into(),
        target: Some("s.t".into()),
        body: body.into(),
        author: "user".into(),
        status: NoteStatus::Approved,
        created_at: 0,
        replaces: None,
    };
    let old = ws.kn_save_note(note("t holds orders")).unwrap();
    let found = |q: &str| ws.ai_catalog("c").search(q, 10).unwrap().iter().filter(|h| h.source == "note").count();
    let entry = |body: &str| NoteEntry { target: Some("s.t".into()), body: body.into(), author: None };
    let replace = ImportAction { incoming: entry("t holds invoices"), action: "replace".into(), existing_ids: vec![old.id.clone()], body: None, target: None };
    // The replace, then an action it can't read: nothing applied.
    let bad = ImportAction { action: "rename".into(), ..replace.clone() };
    assert!(ws.kn_import_apply("c", &[replace.clone(), bad]).is_err());
    assert_eq!(ws.kn_notes("c").unwrap().iter().map(|n| n.body.as_str()).collect::<Vec<_>>(), vec!["t holds orders"]);
    assert_eq!((found("orders"), found("invoices")), (1, 0));
    // Alone it applies: the old note and its search row go, the new one is found.
    assert_eq!(ws.kn_import_apply("c", std::slice::from_ref(&replace)).unwrap(), 1);
    assert_eq!(ws.kn_notes("c").unwrap().iter().map(|n| n.body.as_str()).collect::<Vec<_>>(), vec!["t holds invoices"]);
    assert_eq!((found("orders"), found("invoices")), (0, 1));
    // An import can't remove another connection's note (nor its search row).
    let theirs = ws.kn_save_note(KnNote { connection_id: "d".into(), ..note("d's note on payroll") }).unwrap();
    let steal = ImportAction { existing_ids: vec![theirs.id.clone()], ..replace.clone() };
    ws.kn_import_apply("c", &[steal]).unwrap();
    assert_eq!(ws.kn_notes("d").unwrap().len(), 1);
    assert_eq!(ws.ai_catalog("d").search("payroll", 5).unwrap().len(), 1);
    // Nor can an approved update that names it.
    ws.kn_save_note(KnNote { replaces: Some(theirs.id.clone()), ..note("c's update") }).unwrap();
    assert_eq!(ws.ai_catalog("d").search("payroll", 5).unwrap().len(), 1);
    // The search row can't be written: no note either.
    ws.conn.lock().execute_batch("DROP TABLE kn_fts").unwrap();
    assert!(ws.kn_save_note(note("t is partitioned by day")).is_err());
    assert!(!ws.kn_notes("c").unwrap().iter().any(|n| n.body.contains("partitioned")));
    assert!(ws.kn_delete_note(&theirs.id).is_err());
    assert_eq!(ws.kn_notes("d").unwrap().len(), 1, "a delete that can't drop the search row keeps the note");
}

/// On a database that ignores the case of names (SQL Server), a scope
/// chosen as `SALES` covers the listed `sales`: the end of an index run
/// doesn't take the rule for a schema that went away.
#[test]
fn an_index_run_keeps_a_scope_rule_written_in_another_case() {
    let ws = Workspace::open_in_memory().unwrap();
    let mut p = profile("SQL Server");
    p.config.kind = ConnectorKind::Mssql;
    let id = ws.save_connection(p).unwrap().id;
    ws.ai_set_schema_rules(&id, &["SALES".into()]).unwrap();
    let col = databrain_connector_core::ColumnInfo {
        name: "id".into(),
        data_type: "int".into(),
        nullable: true,
        is_primary_key: false,
        default: None,
        comment: None,
    };
    let t = KnObject {
        schema: "sales".into(),
        name: "orders".into(),
        kind: "table".into(),
        comment: None,
        row_estimate: None,
        columns: vec![col],
        foreign_keys: vec![],
    };
    // A first run, then a second that reads the same schema.
    for _ in 0..2 {
        ws.kn_replace_schema(&id, "sales", std::slice::from_ref(&t)).unwrap();
        ws.kn_retain_schemas(&id, &["sales".into()]).unwrap();
        ws.kn_set_state(&KnState { connection_id: id.clone(), indexed_at: 1, objects: 1, schemas: vec!["sales".into()], error: None }).unwrap();
    }
    assert!(ws.ai_scope(&id).unwrap().iter().any(|r| r.schema == "SALES" && r.allow));
    assert_eq!(ws.ai_catalog(&id).count().unwrap(), 1);
    // Taken out of the index: its rule goes, in any case here.
    ws.kn_retain_schemas(&id, &[]).unwrap();
    assert_eq!(ws.ai_catalog(&id).count().unwrap(), 0);
    // Where case counts (Postgres), `SALES` is another schema's rule: kept.
    let pg = ws.save_connection(profile("Postgres")).unwrap().id;
    ws.ai_set_schema_rules(&pg, &["SALES".into(), "sales".into()]).unwrap();
    ws.ai_remove_schemas(&pg, &["sales".into()]).unwrap();
    assert_eq!(ws.ai_scope(&pg).unwrap().iter().map(|r| r.schema.as_str()).collect::<Vec<_>>(), vec!["SALES"]);
}

#[test]
fn saved_queries_and_folders() {
    let ws = Workspace::open_in_memory().unwrap();
    let f = ws.save_folder(Folder { id: String::new(), parent_id: None, name: "Reports".into(), kind: FolderKind::Queries }).unwrap();
    let q = ws
        .save_query(SavedQuery {
            id: String::new(),
            name: "Monthly revenue".into(),
            sql: "select sum(amount) from orders".into(),
            connection_id: None,
            folder_id: Some(f.id.clone()),
            description: None,
            tags: vec!["finance".into(), " ".into()],
            ai_example: true,
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    assert_eq!(q.tags, vec!["finance"]);
    assert_eq!(ws.list_saved_queries(Some("orders")).unwrap().len(), 1);
    assert_eq!(ws.list_saved_queries(Some("finance")).unwrap().len(), 1);
    assert_eq!(ws.list_saved_queries(Some("100%")).unwrap().len(), 0);
    assert!(ws.get_saved_query(&q.id).unwrap().ai_example);
    ws.move_to_folder(FolderKind::Queries, &q.id, None).unwrap();
    assert_eq!(ws.get_saved_query(&q.id).unwrap().folder_id, None);
    ws.move_to_folder(FolderKind::Queries, &q.id, Some(&f.id)).unwrap();
    ws.delete_folder(&f.id).unwrap();
    assert_eq!(ws.get_saved_query(&q.id).unwrap().folder_id, None);
    ws.delete_saved_query(&q.id).unwrap();
    assert!(ws.list_saved_queries(None).unwrap().is_empty());
}

/// History search: every word, in any order, in the SQL, the error or
/// the connection name; `"…"` is one phrase; filters by connection and
/// by how the run ended.
/// A workspace from a newer DataBrain is refused, untouched; one from an
/// older version is backed up before its schema changes.
#[test]
fn schema_version_guard_and_backup() {
    let dir = std::env::temp_dir().join(format!("dbtest-ws-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("workspace.db");
    drop(Workspace::open(&path).unwrap());
    // Newer: refused, version unchanged.
    {
        let c = Connection::open(&path).unwrap();
        c.pragma_update(None, "user_version", (MIGRATIONS.len() + 3) as i64).unwrap();
    }
    let e = Workspace::open(&path).err().expect("refused");
    assert!(e.to_string().contains("newer DataBrain"), "{e}");
    let v: i64 = Connection::open(&path).unwrap().query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(v as usize, MIGRATIONS.len() + 3);
    // Older (at v19: before v20's AI tables and v21's view
    // definitions): backed up as it was, then updated.
    {
        let c = Connection::open(&path).unwrap();
        c.pragma_update(None, "user_version", 19i64).unwrap();
        // Undo v32, v31, v30, v29, v28, v27, v26, v25 (its view goes with v20's below), v24, v23, v22 and v21.
        c.execute_batch("DROP INDEX query_history_ai_step; DROP TABLE ai_trace_steps; DROP TABLE ai_traces; ALTER TABLE query_history DROP COLUMN run_id; ALTER TABLE query_history DROP COLUMN stmt_index; ALTER TABLE query_history DROP COLUMN trace_json; ALTER TABLE query_history DROP COLUMN ai_step; DROP INDEX query_history_group; ALTER TABLE query_history DROP COLUMN group_id; ALTER TABLE query_history DROP COLUMN group_join; DROP TABLE running_queries; DROP TABLE conn_writes; DROP TABLE conn_writes_open; ALTER TABLE meta_columns DROP COLUMN described; DROP TABLE meta_tables_changed; CREATE TABLE kn_objects (connection_id TEXT NOT NULL, schema_name TEXT NOT NULL, name TEXT NOT NULL, kind TEXT NOT NULL, comment TEXT, row_estimate INTEGER, columns_json TEXT NOT NULL, fks_json TEXT NOT NULL, content_hash TEXT NOT NULL, indexed_at INTEGER NOT NULL, PRIMARY KEY (connection_id, schema_name, name)); DROP VIEW ai_objects; DROP TABLE ai_kept; ALTER TABLE ai_usage DROP COLUMN credits; DROP TABLE job_watermarks; DROP TABLE job_watermarks_pending; DROP TABLE job_after_pending; ALTER TABLE job_runs DROP COLUMN ai; DROP TABLE meta_views;").unwrap();
        // Undo v20, as an older version left it: schema `s`
        // indexed in full (index scope `*`), `hr.teams` indexed on its own,
        // and `hr.salaries` only seen in the explorer.
        let cols = r#"[{"name":"id","data_type":"int","nullable":false,"is_primary_key":true}]"#;
        c.execute_batch("DROP TABLE ai_scope; DROP TABLE ai_tables; DELETE FROM maintenance WHERE name = 'ai_tables_v20';").unwrap();
        for (s, n) in [("s", "orders"), ("hr", "teams")] {
            c.execute(
                "INSERT INTO kn_objects (connection_id, schema_name, name, kind, comment, row_estimate, columns_json, fks_json, content_hash, indexed_at) \
                 VALUES ('c', ?1, ?2, 'table', NULL, NULL, ?3, '[]', 'h', 1)",
                rusqlite::params![s, n, cols],
            )
            .unwrap();
        }
        // `bad`'s read failed in the last run (nothing kept); `empty` was read: no tables, its fingerprint.
        c.execute(
            "INSERT INTO kn_state (connection_id, indexed_at, objects, schemas_json, error) VALUES ('c', 1, 2, '[\"s\", \"bad\", \"empty\"]', 'bad: permission denied')",
            [],
        )
        .unwrap();
        c.execute("INSERT INTO kn_schema_state (connection_id, schema_name, fingerprint, indexed_at) VALUES ('c', 'empty', 'f', 1)", []).unwrap();
        c.execute("INSERT INTO meta_objects (connection_id, schema_name, name, kind, seen_at) VALUES ('c', 'hr', 'salaries', 'table', 1)", []).unwrap();
    }
    let ws = Workspace::open(&path).unwrap();
    // Migrated: the facts are in the explorer cache, and the AI sees exactly
    // what it saw: `s` in full and `hr.teams`, not `hr.salaries`, no `*`.
    assert_eq!(ws.meta_table("c", "s", "orders").unwrap().unwrap().columns.len(), 1);
    let ai = ws.ai_catalog("c");
    assert_eq!(ai.get("s.orders").unwrap().map(|o| o.columns.len()), Some(1));
    assert_eq!(ai.search("orders", 5).unwrap().len(), 1);
    assert_eq!(ai.objects().unwrap().into_iter().map(|o| o.full_name()).collect::<Vec<_>>(), vec!["hr.teams", "s.orders"]);
    assert!(ws.ai_scope("c").unwrap().iter().all(|r| r.schema != "*"));
    let rules: Vec<String> = ws.ai_scope("c").unwrap().into_iter().filter(|r| r.table.is_empty()).map(|r| r.schema).collect();
    assert!(rules.contains(&"s".to_string()) && rules.contains(&"empty".to_string()), "{rules:?}");
    assert!(!rules.contains(&"bad".to_string()), "a schema whose read failed gets no rule: {rules:?}");
    let backup = dir.join(format!("workspace.db.bak-before-v{}", MIGRATIONS.len()));
    let b = Connection::open(&backup).unwrap();
    let bv: i64 = b.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(bv, 19, "the backup is the workspace before the update");
    drop((ws, b));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn history_search_words_and_filters() {
    let ws = Workspace::open_in_memory().unwrap();
    let sales = ws.save_connection(profile("Sales warehouse")).unwrap();
    let crm = ws.save_connection(profile("CRM")).unwrap();
    let add = |conn: &str, sql: &str, error: Option<&str>| {
        ws.add_history(NewHistory {
            origin: Origin::User,
            connection_id: Some(conn.into()),
            sql: sql.into(),
            started_at: now_ms(),
            duration_ms: 1,
            rows: None,
            status: Some(if error.is_some() { RunStatus::Error } else { RunStatus::Success }),
            error: error.map(str::to_string),
            output_handle: None,
            result_id: None,
            group_id: None,
            group_join: false,
            ..Default::default()
        })
        .unwrap();
    };
    add(&sales.id, "select status, sum(amount) from orders where created_at >= '2026-01-01' group by status", None);
    add(&sales.id, "select * from order_items", Some("relation \"order_items\" does not exist"));
    add(&crm.id, "select name from customers where country = 'VN'", None);
    let find = |search: &str, f: &dyn Fn(&mut HistoryQuery)| {
        let mut q = HistoryQuery { search: Some(search.into()), ..Default::default() };
        f(&mut q);
        ws.list_history(&q).unwrap().into_iter().map(|h| h.sql.split_whitespace().last().unwrap().to_string()).collect::<Vec<_>>()
    };
    let none = |_: &mut HistoryQuery| {};
    assert_eq!(find("2026 SUM orders", &none), ["status"], "any order, any case");
    assert_eq!(find("orders customers", &none), Vec::<String>::new(), "every word must match");
    assert_eq!(find("does not exist", &none), ["order_items"], "the error text");
    assert_eq!(find("warehouse", &none).len(), 2, "the connection name");
    assert_eq!(find("\"from orders\"", &none), ["status"], "a phrase");
    assert_eq!(find("100%", &none), Vec::<String>::new(), "% is a character, not a wildcard");
    assert_eq!(find("select", &|q| q.connection_id = Some(crm.id.clone())), ["'VN'"]);
    assert_eq!(find("", &|q| q.status = Some(RunStatus::Error)), ["order_items"]);
    assert_eq!(history_terms(r#"  a "b c"  d "#), ["a", "b c", "d"]);
}

#[test]
fn history_tabs_settings() {
    let ws = Workspace::open_in_memory().unwrap();
    let conn = ws.save_connection(profile("A")).unwrap();
    for i in 0..3 {
        ws.add_history(NewHistory {
            origin: if i == 1 { Origin::Ai } else { Origin::User },
            connection_id: Some(conn.id.clone()),
            sql: format!("select {i}"),
            started_at: now_ms(),
            duration_ms: 5,
            rows: Some(1),
            status: Some(if i == 2 { RunStatus::Error } else { RunStatus::Success }),
            error: None,
            output_handle: (i == 0).then(|| "r1".to_string()),
            result_id: (i == 0).then(|| "job:0".to_string()),
            group_id: None,
            group_join: false,
            ..Default::default()
        })
        .unwrap();
    }
    let h = ws.list_history(&HistoryQuery::default()).unwrap();
    assert_eq!(h.last().unwrap().output_handle.as_deref(), Some("r1"));
    assert_eq!(h.len(), 3);
    assert_eq!(h[0].sql, "select 2");
    assert_eq!(h[0].status, RunStatus::Error);
    assert_eq!(h[0].connection_name.as_deref(), Some("A"));
    assert_eq!(h[1].origin, Origin::Ai);
    let mine = ws.list_history(&HistoryQuery { exclude_ai: true, ..Default::default() }).unwrap();
    assert_eq!(mine.iter().map(|e| e.sql.as_str()).collect::<Vec<_>>(), ["select 2", "select 0"]);
    let h = ws.list_history(&HistoryQuery { search: Some("1".into()), ..Default::default() }).unwrap();
    assert_eq!(h.len(), 1);
    let page = ws.list_history(&HistoryQuery { before: Some(h[0].id), ..Default::default() }).unwrap();
    assert_eq!(page.len(), 1);
    // Clearing: AI only, then by age (retention), keeping recent entries.
    {
        let old = now_ms() - 40 * 86_400_000;
        ws.conn.lock().execute("UPDATE query_history SET started_at = ?1 WHERE sql = 'select 0'", params![old]).unwrap();
    }
    assert_eq!(ws.history_retention_days(), Some(30), "default: one month");
    ws.set_setting(HISTORY_RETENTION_SETTING, &serde_json::json!(0)).unwrap();
    assert_eq!((ws.history_retention_days(), ws.prune_history().unwrap().0), (None, 0), "0 = keep everything");
    ws.set_setting(HISTORY_RETENTION_SETTING, &serde_json::json!(30)).unwrap();
    assert_eq!(ws.clear_history_by(HistoryClear::Ai).unwrap(), 1);
    assert_eq!(ws.prune_history().unwrap(), (1, vec!["job:0".to_string()]), "the 40-day-old entry, with its result");
    assert_eq!(ws.list_history(&HistoryQuery::default()).unwrap().iter().map(|e| e.sql.as_str()).collect::<Vec<_>>(), ["select 2"]);
    let last = ws.list_history(&HistoryQuery::default()).unwrap()[0].id;
    assert_eq!(ws.delete_history_entry(last).unwrap(), None);
    assert!(ws.list_history(&HistoryQuery::default()).unwrap().is_empty());
    ws.conn.lock().execute("DELETE FROM settings WHERE key = ?1", params![HISTORY_RETENTION_SETTING]).unwrap();

    let tabs = vec![
        TabState {
            id: "t1".into(),
            title: "Query 1".into(),
            sql: "select 1".into(),
            connection_id: None,
            saved_query_id: None,
            notebook_id: None,
            output_ref: None,
            auto_commit: None,
            file_path: None,
        },
        TabState {
            id: "t2".into(),
            title: "Query 2".into(),
            sql: "".into(),
            connection_id: Some(conn.id.clone()),
            saved_query_id: None,
            notebook_id: None,
            output_ref: None,
            auto_commit: Some(false),
            file_path: Some("/tmp/q.sql".into()),
        },
    ];
    ws.save_tabs(&tabs).unwrap();
    assert_eq!(ws.list_tabs().unwrap(), tabs);
    ws.save_tabs(&tabs[1..]).unwrap();
    assert_eq!(ws.list_tabs().unwrap().len(), 1);

    ws.set_setting("theme", &serde_json::json!("dark")).unwrap();
    assert_eq!(ws.get_setting("theme").unwrap(), Some(serde_json::json!("dark")));
    assert_eq!(ws.all_settings().unwrap().len(), 1);
}

/// The assistant's and MCP clients' query time limit: 10 minutes until
/// changed, kept as saved (in seconds, fractions too), 0 for none; what
/// can't be read as a number of seconds is the default, never no limit.
#[test]
fn the_assistants_query_time_limit_round_trips() {
    use std::time::Duration;
    let ws = Workspace::open_in_memory().unwrap();
    assert_eq!(ws.ai_query_time_limit(), Some(Duration::from_secs(600)), "default: 10 min");
    ws.set_setting(AI_QUERY_TIME_LIMIT_SETTING, &serde_json::json!(1800)).unwrap();
    assert_eq!(ws.get_setting(AI_QUERY_TIME_LIMIT_SETTING).unwrap(), Some(serde_json::json!(1800)));
    assert_eq!(ws.ai_query_time_limit(), Some(Duration::from_secs(1800)));
    ws.set_setting(AI_QUERY_TIME_LIMIT_SETTING, &serde_json::json!(0.2)).unwrap();
    assert_eq!(ws.ai_query_time_limit(), Some(Duration::from_millis(200)));
    ws.set_setting(AI_QUERY_TIME_LIMIT_SETTING, &serde_json::json!(0)).unwrap();
    assert_eq!(ws.ai_query_time_limit(), None, "0: no limit");
    ws.set_setting(AI_QUERY_TIME_LIMIT_SETTING, &serde_json::json!(-5)).unwrap();
    assert_eq!(ws.ai_query_time_limit(), None);
    for bad in [serde_json::json!("ten"), serde_json::json!(null), serde_json::json!(1e300)] {
        ws.set_setting(AI_QUERY_TIME_LIMIT_SETTING, &bad).unwrap();
        assert_eq!(ws.ai_query_time_limit(), Some(Duration::from_secs(AI_QUERY_TIME_LIMIT_DEFAULT_SECS)), "{bad}");
    }
}

#[test]
fn reopen_keeps_data() {
    let path = std::env::temp_dir().join(format!("databrain-ws-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    {
        let ws = Workspace::open(&path).unwrap();
        ws.save_connection(profile("keep")).unwrap();
    }
    let ws = Workspace::open(&path).unwrap();
    assert_eq!(ws.list_connections().unwrap()[0].name, "keep");
    drop(ws);
    for ext in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{ext}", path.display()));
    }
}

#[test]
fn notes_export_import_round_trip() {
    use crate::knowledge::{ImportAction, ImportKind};
    let ws = Workspace::open_in_memory().unwrap();
    let a = ws.save_connection(profile("A")).unwrap();
    let b = ws.save_connection(profile("B")).unwrap();
    let note = |conn: &str, target: Option<&str>, body: &str| KnNote {
        id: String::new(),
        connection_id: conn.into(),
        target: target.map(String::from),
        body: body.into(),
        author: "user".into(),
        status: NoteStatus::Approved,
        created_at: 0,
        replaces: None,
    };
    ws.kn_save_note(note(&a.id, Some("public.orders"), "Orders with status 9 are test orders.")).unwrap();
    ws.kn_save_note(note(&a.id, None, "Active customer: has an order in the last 90 days")).unwrap();
    ws.kn_save_note(note(&a.id, None, "MRR = monthly recurring revenue")).unwrap();
    ws.kn_save_note(KnNote { status: NoteStatus::Proposed, ..note(&a.id, None, "pending, not exported") }).unwrap();
    // B already knows some of it.
    ws.kn_save_note(note(&b.id, None, "MRR = monthly recurring revenue")).unwrap();
    let old = ws.kn_save_note(note(&b.id, None, "Active customer: logged in this month")).unwrap();

    let file = ws.kn_export_notes(&a.id).unwrap();
    assert_eq!(file.notes.len(), 3, "approved notes only");
    let text = serde_json::to_string(&file).unwrap();
    let file: NotesFile = serde_json::from_str(&text).unwrap();
    assert_eq!(file.source.as_ref().unwrap().connection, "A");

    let plan = ws.kn_import_plan(&b.id, &file).unwrap();
    let kind = |body: &str| plan.iter().find(|p| p.incoming.body.starts_with(body)).unwrap();
    assert_eq!(kind("Orders").kind, ImportKind::New);
    assert_eq!(kind("MRR").kind, ImportKind::Same);
    let conflict = kind("Active");
    assert_eq!(conflict.kind, ImportKind::Conflict, "same glossary term, different text");
    assert_eq!(conflict.existing[0].id, old.id);

    let acts = vec![
        ImportAction { incoming: kind("Orders").incoming.clone(), action: "add".into(), existing_ids: vec![], body: None, target: None },
        ImportAction {
            incoming: conflict.incoming.clone(),
            action: "merge".into(),
            existing_ids: vec![old.id.clone()],
            body: Some("Active customer: logged in this month and has an order in the last 90 days".into()),
            target: None,
        },
    ];
    assert_eq!(ws.kn_import_apply(&b.id, &acts).unwrap(), 2);
    let notes = ws.kn_notes(&b.id).unwrap();
    assert_eq!(notes.len(), 3);
    assert!(notes.iter().all(|n| n.id != old.id), "merged note replaced the old one");
    assert!(notes.iter().any(|n| n.target.as_deref() == Some("public.orders")));
    assert!(ws.kn_import_plan(&b.id, &NotesFile { format: "x".into(), ..file.clone() }).is_err());
    // Importing again: nothing new.
    assert!(ws.kn_import_plan(&b.id, &ws.kn_export_notes(&b.id).unwrap()).unwrap().iter().all(|p| p.kind == ImportKind::Same));
}

#[test]
fn approving_an_update_replaces_the_note() {
    let ws = Workspace::open_in_memory().unwrap();
    let a = ws.save_connection(profile("A")).unwrap();
    let base = KnNote {
        id: String::new(),
        connection_id: a.id.clone(),
        target: None,
        body: "status 2 = closed".into(),
        author: "user".into(),
        status: NoteStatus::Approved,
        created_at: 0,
        replaces: None,
    };
    let old = ws.kn_save_note(base.clone()).unwrap();
    let upd = ws
        .kn_save_note(KnNote {
            body: "status 2 = closed, 3 = archived".into(),
            author: "ai".into(),
            status: NoteStatus::Proposed,
            replaces: Some(old.id.clone()),
            ..base
        })
        .unwrap();
    assert_eq!(ws.kn_notes(&a.id).unwrap().len(), 2, "old note kept while the update is pending");
    assert_eq!(ws.kn_notes(&a.id).unwrap().iter().find(|n| n.id == upd.id).unwrap().replaces.as_deref(), Some(old.id.as_str()));
    ws.kn_save_note(KnNote { status: NoteStatus::Approved, ..upd }).unwrap();
    let notes = ws.kn_notes(&a.id).unwrap();
    assert_eq!(notes.len(), 1);
    assert!(notes[0].body.contains("archived") && notes[0].replaces.is_none());
}

/// Clearing the explorer cache or the index is all or nothing: a failure
/// halfway leaves everything as it was.
#[test]
fn clears_are_one_transaction_each() {
    let ws = Workspace::open_in_memory().unwrap();
    let obj = DbObject { schema: "s".into(), name: "orders".into(), kind: ObjectKind::Table, comment: None, row_estimate: None };
    ws.meta_put_schema("c", "s", std::slice::from_ref(&obj)).unwrap();
    // The last statement of each clear fails (its table is gone).
    ws.conn.lock().execute_batch("DROP TABLE meta_conn_state").unwrap();
    assert!(ws.meta_clear("c").is_err());
    assert_eq!(ws.meta_count("c").unwrap(), 1, "nothing was cleared");

    let kn =
        KnObject { schema: "s".into(), name: "orders".into(), kind: "table".into(), comment: None, row_estimate: None, columns: vec![], foreign_keys: vec![] };
    ws.kn_replace_schema("c", "s", &[kn]).unwrap();
    ws.kn_set_state(&KnState { connection_id: "c".into(), indexed_at: 1, objects: 1, schemas: vec!["s".into()], error: None }).unwrap();
    let count = |ws: &Workspace| ws.conn.lock().query_row("SELECT count(*) FROM kn_state WHERE connection_id = 'c'", [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(count(&ws), 1);
    ws.conn.lock().execute_batch("DROP TABLE kn_schema_state").unwrap();
    assert!(ws.kn_clear("c").is_err());
    assert_eq!(count(&ws), 1, "nothing was cleared");
}

/// Several processes opening (and so upgrading) one workspace at once
/// (the app and databrain-mcp) apply each migration once: every open
/// succeeds, none fails with "table already exists".
#[test]
fn concurrent_opens_migrate_once() {
    let dir = std::env::temp_dir().join(format!("dbtest-ws-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("workspace.db");
    let start = std::sync::Arc::new(std::sync::Barrier::new(8));
    let opens: Vec<_> = (0..8)
        .map(|_| {
            let (path, start) = (path.clone(), start.clone());
            std::thread::spawn(move || {
                start.wait();
                Workspace::open(&path).map(drop).map_err(|e| e.to_string())
            })
        })
        .collect();
    for o in opens {
        assert_eq!(o.join().unwrap(), Ok(()));
    }
    let v: i64 = Connection::open(&path).unwrap().query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(v as usize, MIGRATIONS.len());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Scope rules match names as the database does: on Postgres `sales` and
/// `"Sales"` are two schemas (allowing one doesn't allow the other); on
/// SQL Server they are one.
#[test]
fn scope_rules_match_names_as_the_database_does() {
    let ws = Workspace::open_in_memory().unwrap();
    let pg = ws.save_connection(profile("pg")).unwrap();
    let mut ms = profile("ms");
    ms.config.kind = ConnectorKind::Mssql;
    let ms = ws.save_connection(ms).unwrap();
    let t = |schema: &str, name: &str| DbObject { schema: schema.into(), name: name.into(), kind: ObjectKind::Table, comment: None, row_estimate: None };
    for c in [&pg.id, &ms.id] {
        ws.meta_put_schema(c, "sales", &[t("sales", "orders")]).unwrap();
        ws.meta_put_schema(c, "Sales", &[t("Sales", "secrets")]).unwrap();
        ws.ai_put_rule(c, &ScopeRule { schema: "sales".into(), table: String::new(), allow: true }).unwrap();
    }
    let names = |c: &str| ws.ai_catalog(c).objects().unwrap().into_iter().map(|o| o.full_name()).collect::<Vec<_>>();
    assert_eq!(names(&pg.id), vec!["sales.orders"], "Postgres: \"Sales\" is another schema");
    assert_eq!(names(&ms.id), vec!["Sales.secrets", "sales.orders"], "SQL Server: one schema");
    // Excluding works the same way.
    ws.ai_put_rule(&pg.id, &ScopeRule { schema: "Sales".into(), table: String::new(), allow: false }).unwrap();
    assert!(ws.ai_excluded(&pg.id, "Sales", "secrets").unwrap());
    assert!(!ws.ai_excluded(&pg.id, "sales", "orders").unwrap());
}

/// Pointing a connection at another server forgets the schemas chosen for
/// the AI index there, and the next index waits for the user to choose
/// again; saving it unchanged, or on the same server, asks nothing.
#[test]
fn a_server_move_forgets_the_index_scope_and_asks() {
    let ws = Workspace::open_in_memory().unwrap();
    let mut p = profile("db");
    p.ai_policy.index_schemas = vec!["hr".into(), "sales".into()];
    let p = ws.save_connection(p).unwrap();
    assert!(!ws.ai_index_must_choose(&p.id), "a new connection: nothing to ask");
    let mut same = ws.save_connection(p.clone()).unwrap();
    assert_eq!(same.ai_policy.index_schemas, ["hr", "sales"], "same server: kept");
    assert!(!ws.ai_index_must_choose(&p.id));
    same.config.host = Some("other.local".into());
    let moved = ws.save_connection(same).unwrap();
    assert!(moved.ai_policy.index_schemas.is_empty(), "chosen for the old server");
    assert!(ws.ai_index_must_choose(&p.id), "the next index asks");
    ws.ai_index_chosen(&p.id).unwrap();
    assert!(!ws.ai_index_must_choose(&p.id));
}

/// A workspace a development build upgraded to an earlier draft of v22
/// (the run-after queue keyed by job only, no `ai` columns, marks without
/// their value type) is brought to the final v22 and v23 when opened: its
/// queued starts are kept and queueing works again. One already at the
/// final version is left alone.
#[test]
fn an_earlier_draft_of_v22_is_repaired() {
    let dir = std::env::temp_dir().join(format!("dbtest-ws-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("workspace.db");
    drop(Workspace::open(&path).unwrap());
    {
        let c = Connection::open(&path).unwrap();
        // At v22, which then held v23's tables too: v23 runs over them.
        // Later migrations are taken back too, so they can run again.
        c.pragma_update(None, "user_version", 22i64).unwrap();
        c.execute_batch("DROP INDEX query_history_ai_step; DROP TABLE ai_trace_steps; DROP TABLE ai_traces; ALTER TABLE query_history DROP COLUMN run_id; ALTER TABLE query_history DROP COLUMN stmt_index; ALTER TABLE query_history DROP COLUMN trace_json; ALTER TABLE query_history DROP COLUMN ai_step; DROP INDEX query_history_group; ALTER TABLE query_history DROP COLUMN group_id; ALTER TABLE query_history DROP COLUMN group_join; DROP TABLE running_queries; DROP TABLE conn_writes; DROP TABLE conn_writes_open; ALTER TABLE meta_columns DROP COLUMN described; DROP TABLE meta_tables_changed; CREATE TABLE kn_objects (connection_id TEXT NOT NULL, schema_name TEXT NOT NULL, name TEXT NOT NULL, kind TEXT NOT NULL, comment TEXT, row_estimate INTEGER, columns_json TEXT NOT NULL, fks_json TEXT NOT NULL, content_hash TEXT NOT NULL, indexed_at INTEGER NOT NULL, PRIMARY KEY (connection_id, schema_name, name)); DROP VIEW ai_objects; DROP TABLE ai_kept; ALTER TABLE ai_usage DROP COLUMN credits;").unwrap();
        c.execute_batch(
            "DROP TABLE job_after_pending; \
             CREATE TABLE job_after_pending (job_id TEXT PRIMARY KEY, after TEXT NOT NULL, added_at INTEGER NOT NULL); \
             INSERT INTO job_after_pending VALUES ('j1', 'Extract', 5); \
             DROP TABLE job_watermarks_pending; \
             ALTER TABLE job_watermarks DROP COLUMN value_type; \
             ALTER TABLE job_runs DROP COLUMN ai;",
        )
        .unwrap();
    }
    let ws = Workspace::open(&path).unwrap();
    // The old queued start is kept, as the user's.
    assert_eq!(ws.take_job_after("j1").unwrap(), Some(("Extract".to_string(), false)));
    // Queueing works: a user's and an assistant's start of one job are kept apart.
    ws.queue_job_after("j2", "A", false).unwrap();
    ws.queue_job_after("j2", "A", true).unwrap();
    ws.queue_job_after("j2", "A", true).unwrap();
    let n: i64 = ws.conn.lock().query_row("SELECT count(*) FROM job_after_pending WHERE job_id = 'j2'", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 2);
    for (table, col) in [("job_runs", "ai"), ("job_watermarks", "value_type"), ("job_watermarks_pending", "taken_at")] {
        let has: i64 = ws.conn.lock().query_row(&format!("SELECT count(*) FROM pragma_table_info('{table}') WHERE name = '{col}'"), [], |r| r.get(0)).unwrap();
        assert_eq!(has, 1, "{table}.{col}");
    }
    drop(ws);
    // At the final v22: opening again changes nothing.
    let ws = Workspace::open(&path).unwrap();
    let n: i64 = ws.conn.lock().query_row("SELECT count(*) FROM job_after_pending", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 2);
}

/// Write counts ("Run the join only"): a write marked through one handle
/// on the workspace file (the jobs runner's) is seen through another (the
/// app's), so is a write going on; one left open by a process that stopped
/// in it stops counting after `OPEN_WRITE_TTL_MS`.
#[test]
fn write_counts_are_shared_through_the_workspace_file() {
    let dir = std::env::temp_dir().join(format!("databrain-ws-writes-{}", crate::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("ws.db");
    let app = Workspace::open(&path).unwrap();
    let runner = Workspace::open(&path).unwrap();
    let ids = ["a".to_string(), "b".to_string()];
    assert_eq!(app.write_state("a", 1_000).unwrap(), (0, false), "nothing written");
    runner.mark_written(&ids[..1]).unwrap();
    assert_eq!(app.write_state("a", 1_000).unwrap(), (1, false));
    assert_eq!(app.write_state("b", 1_000).unwrap(), (0, false));
    // A write going on: seen, and the count moves when it starts and ends.
    let open = runner.begin_write(&ids, 1_000).unwrap();
    assert_eq!(app.write_state("a", 1_000).unwrap(), (2, true));
    assert_eq!(app.write_state("b", 1_000).unwrap(), (1, true));
    runner.end_write(&ids, &open).unwrap();
    assert_eq!(app.write_state("a", 2_000).unwrap(), (3, false));
    // Left open (its process stopped): going on until the TTL, then not.
    let left = runner.begin_write(&ids[..1], 1_000).unwrap();
    assert!(app.write_state("a", 1_000 + crate::meta_cache::OPEN_WRITE_TTL_MS).unwrap().1);
    assert!(!app.write_state("a", 1_001 + crate::meta_cache::OPEN_WRITE_TTL_MS).unwrap().1);
    // Renewed (a long run's next statement): going on again for a TTL.
    runner.renew_write(&left, 1_500 + crate::meta_cache::OPEN_WRITE_TTL_MS).unwrap();
    assert!(app.write_state("a", 1_500 + 2 * crate::meta_cache::OPEN_WRITE_TTL_MS).unwrap().1);
    runner.end_write(&ids[..1], &left).unwrap();
    runner.begin_write(&ids[..1], 1_000).unwrap();
    // The next write drops it.
    let open = app.begin_write(&ids[..1], 2_000 + crate::meta_cache::OPEN_WRITE_TTL_MS).unwrap();
    let left: i64 = app.conn.lock().query_row("SELECT count(*) FROM conn_writes_open", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 1);
    app.end_write(&ids[..1], &open).unwrap();
    drop((app, runner));
    let _ = std::fs::remove_dir_all(&dir);
}

/// History's connection filter keeps a combined statement's whole group
/// when one of its entries is on that connection, together with the other
/// filters (status, AI, search, paging); a group with none there isn't kept.
#[test]
fn history_groups_and_the_connection_filter() {
    let ws = Workspace::open_in_memory().unwrap();
    let a = ws.save_connection(profile("A")).unwrap().id;
    let b = ws.save_connection(profile("B")).unwrap().id;
    let add = |conn: &str, sql: &str, group: Option<&str>, join: bool, origin: Origin, status: RunStatus| {
        ws.add_history(NewHistory {
            origin,
            connection_id: Some(conn.into()),
            sql: sql.into(),
            started_at: now_ms(),
            status: Some(status),
            group_id: group.map(str::to_string),
            group_join: join,
            ..Default::default()
        })
        .unwrap()
    };
    let p1 = add(&a, "select * from orders", Some("j1:0"), false, Origin::User, RunStatus::Success);
    let p2 = add(&b, "select * from customers", Some("j1:0"), false, Origin::User, RunStatus::Success);
    let j1 = add(&a, "with o as (@A …) select 1", Some("j1:0"), true, Origin::User, RunStatus::Error);
    let solo = add(&a, "select 2", None, false, Origin::User, RunStatus::Success);
    let only_a = add(&a, "select * from items", Some("j2:0"), false, Origin::Ai, RunStatus::Success);
    let j2 = add(&a, "with i as (@A …) select 3", Some("j2:0"), true, Origin::Ai, RunStatus::Success);
    let ids = |q: HistoryQuery| ws.list_history(&q).unwrap().into_iter().map(|h| h.id).collect::<Vec<_>>();
    let on_b = || HistoryQuery { connection_id: Some(b.clone()), ..Default::default() };

    // On B: the whole of j1 (one part is there), not j2 or the plain one.
    assert_eq!(ids(on_b()), vec![j1, p2, p1]);
    // With the other filters, which still apply to each entry.
    assert_eq!(ids(HistoryQuery { status: Some(RunStatus::Error), ..on_b() }), vec![j1]);
    assert_eq!(ids(HistoryQuery { search: Some("customers".into()), ..on_b() }), vec![p2]);
    assert_eq!(ids(HistoryQuery { before: Some(j1), ..on_b() }), vec![p2, p1]);
    assert_eq!(ids(HistoryQuery { exclude_ai: true, connection_id: Some(a.clone()), ..Default::default() }), vec![solo, j1, p2, p1]);
    // Unfiltered: as written; the join marked.
    assert_eq!(ids(HistoryQuery::default()), vec![j2, only_a, solo, j1, p2, p1]);
    let g = ws.history_groups(&["j1:0".into(), "j2:0".into(), "none".into()]).unwrap();
    assert_eq!(g.iter().map(|h| (h.id, h.group_join)).collect::<Vec<_>>(), vec![(p1, false), (p2, false), (j1, true), (only_a, false), (j2, true)]);
    assert!(ws.history_groups(&[]).unwrap().is_empty());
    // A join flag without a group isn't kept.
    let odd = add(&a, "select 4", None, true, Origin::User, RunStatus::Success);
    assert!(!ws.list_history(&HistoryQuery::default()).unwrap().iter().find(|h| h.id == odd).unwrap().group_join);
    // Deleting a group: its entries only.
    assert!(ws.delete_history_group("j1:0").unwrap().is_empty());
    assert_eq!(ids(HistoryQuery::default()), vec![odd, j2, only_a, solo]);
}

/// A statement's trace is kept with its history row and read on its own;
/// traces are on unless turned off.
#[test]
fn a_history_row_keeps_its_trace() {
    let ws = Workspace::open_in_memory().unwrap();
    assert!(ws.trace_enabled(), "on by default");
    let traced = ws
        .add_history(NewHistory {
            sql: "select 1".into(),
            trace_json: Some(r#"{"phases":[]}"#.into()),
            run_id: Some("job".into()),
            stmt_index: Some(0),
            ..Default::default()
        })
        .unwrap();
    let plain = ws.add_history(NewHistory { sql: "select 2".into(), ..Default::default() }).unwrap();
    assert_eq!(ws.history_trace(traced).unwrap().as_deref(), Some(r#"{"phases":[]}"#));
    assert_eq!(ws.history_trace(plain).unwrap(), None);
    assert_eq!(ws.history_trace(999).unwrap(), None, "no such row");
    ws.set_setting(crate::TRACE_SETTING, &serde_json::json!(false)).unwrap();
    assert!(!ws.trace_enabled());
    ws.set_setting(crate::TRACE_SETTING, &serde_json::json!("nonsense")).unwrap();
    assert!(ws.trace_enabled(), "unreadable: the default");
}

/// History's filters by where the run came from, how long it took, and
/// which part of it took longest (from its trace).
#[test]
fn history_filters_by_origin_time_and_the_slowest_part() {
    let ws = Workspace::open_in_memory().unwrap();
    let trace = |session: u64, server: u64, fetch: u64| {
        format!(
            r#"{{"phases":[{{"phase":"session","start_us":0,"us":{session}}},{{"phase":"server","start_us":1,"us":{server}}},{{"phase":"first_row","start_us":2,"us":{fetch}}},{{"phase":"fetch","start_us":3,"us":{fetch}}}]}}"#
        )
    };
    let add = |sql: &str, origin: Origin, ms: i64, t: Option<String>| {
        ws.add_history(NewHistory { sql: sql.into(), origin, duration_ms: ms, trace_json: t, ..Default::default() }).unwrap();
    };
    add("connecting", Origin::User, 9000, Some(trace(8_000_000, 100, 100)));
    add("on the server", Origin::Ai, 4000, Some(trace(10, 3_000_000, 100)));
    add("downloading", Origin::Mcp, 2000, Some(trace(10, 100, 600_000)));
    add("untraced", Origin::User, 7000, None);
    // A combined statement's join: its parts took the time, not DuckDB's few ms on the server.
    add(
        "combined",
        Origin::User,
        3000,
        Some(
            r#"{"phases":[{"phase":"parts","start_us":0,"us":2900000},{"phase":"join","start_us":1,"us":9000},{"phase":"server","start_us":2,"us":8000}]}"#
                .into(),
        ),
    );
    let found = |q: HistoryQuery| -> Vec<String> { ws.list_history(&q).unwrap().into_iter().map(|e| e.sql).collect() };
    assert_eq!(found(HistoryQuery { took_longest: Some(crate::SlowPart::Session), ..Default::default() }), ["connecting"]);
    assert_eq!(found(HistoryQuery { took_longest: Some(crate::SlowPart::Server), ..Default::default() }), ["on the server"]);
    assert_eq!(
        found(HistoryQuery { took_longest: Some(crate::SlowPart::Download), ..Default::default() }),
        ["downloading"],
        "first rows and fetching together"
    );
    assert_eq!(found(HistoryQuery { slower_than_ms: Some(5000), ..Default::default() }), ["untraced", "connecting"]);
    assert_eq!(found(HistoryQuery { origin: Some(Origin::Mcp), ..Default::default() }), ["downloading"]);
    assert_eq!(found(HistoryQuery { origin: Some(Origin::User), slower_than_ms: Some(8000), ..Default::default() }), ["connecting"]);
}
