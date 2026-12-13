//! Tests of the backend API, without a webview.

use super::*;
use databrain_auth::{AuthMethod, MemoryStore};
use databrain_export::ExportFormat;
use databrain_query_engine::{CollectingSink, JobEvent};
use databrain_result_store::{ColumnFilter, FilterOp, SortKey};
use databrain_workspace::EnvTag;
use std::time::Duration;

#[test]
fn parameter_spans_are_utf16_and_previews_typed() {
    // "é" and "😀" are 1 and 2 UTF-16 units (2 and 4 bytes).
    let text = "select 'é😀', :day";
    let p = sql_parameters(ConnectorKind::Postgres, text);
    assert_eq!((p[0].name.as_str(), p[0].from, p[0].to), ("day", 14, 18));
    let mut v = std::collections::HashMap::new();
    v.insert("day".to_string(), databrain_connector_core::sql::ParamValue { value: "2026-09-09".into(), raw: false, typed: None });
    v.insert("n".to_string(), databrain_connector_core::sql::ParamValue { value: "2000".into(), raw: false, typed: None });
    let out = preview_parameters(ConnectorKind::Postgres, v);
    assert_eq!(out["day"].as_deref(), Some("'2026-09-09'"));
    assert_eq!(out["n"].as_deref(), Some("2000"));
}

#[test]
fn utf16_offsets() {
    let t = "é😀a";
    assert_eq!(byte_to_utf16(t, 2), 1);
    assert_eq!(byte_to_utf16(t, 6), 3);
    assert_eq!(utf16_to_byte(t, 3), 6);
    assert_eq!(utf16_to_byte(t, 99), t.len());
    let (st, _sink, _dir) = state();
    let s = statement_at_cursor(&st, ConnectorKind::Sqlite, "select 'é';\nselect 2;", 13).unwrap();
    assert_eq!((s.start, s.end, s.sql.as_str()), (12, 20, "select 2"));
}

/// The editor splits a combined query as the run does: a MySQL part's
/// `\'` on a SQLite tab doesn't end the statement; a part on an unknown
/// connection reads as the tab does.
#[test]
fn the_editor_splits_parts_in_their_dialects() {
    let (st, _sink, _dir) = state();
    let mut c = ConnectionConfig::new(ConnectorKind::Mysql, AuthMethod::None);
    c.host = Some("db.invalid".into());
    save_profile(&st, "my", c, None);
    let text = "with a as (@my select 'a\\'; select 3; x' y) select * from a;\nselect 2";
    let spans = statement_spans(&st, ConnectorKind::Sqlite, text);
    assert_eq!(spans.len(), 2, "{spans:?}");
    assert_eq!(split_statements(text, ConnectorKind::Sqlite).len(), 3, "the tab's dialect alone splits it elsewhere");
    let s = statement_at_cursor(&st, ConnectorKind::Sqlite, text, 30).unwrap();
    assert!(s.sql.starts_with("with a as") && s.sql.ends_with("from a"), "{}", s.sql);
    let unknown = text.replace("@my", "@nope");
    assert_eq!(statement_spans(&st, ConnectorKind::Sqlite, &unknown).len(), split_statements(&unknown, ConnectorKind::Sqlite).len());
}

/// The editor's combined statements: each part's connection or why there
/// is none, where its body and its own text are (UTF-16), and statements
/// that hold a part but don't run as combined ones.
#[test]
fn combined_parts_for_the_editor() {
    let (st, _sink, _dir) = state();
    let mut c = ConnectionConfig::new(ConnectorKind::Mysql, AuthMethod::None);
    c.host = Some("db.invalid".into());
    c.read_only = true;
    let my = save_profile(&st, "Sales MY", c, None);
    let text = "select 'é';\nwith a as (@\"Sales MY\"  select 'é)' ), b as (@nope select 2) select * from a, b;\nselect 3;\nselect 'x as (@y'";
    let v = combined_parts(&st, ConnectorKind::Sqlite, text);
    assert_eq!(v.len(), 2, "{v:?}");
    let s = &v[0];
    let u = |s: &str| s.encode_utf16().count();
    assert_eq!(
        (s.start, s.end, s.error.is_none(), s.loose),
        (12, 12 + u("with a as (@\"Sales MY\"  select 'é)' ), b as (@nope select 2) select * from a, b"), true, false)
    );
    let a = &s.parts[0];
    let c = a.connection.as_ref().unwrap();
    assert_eq!((a.name.as_str(), a.reference.as_str(), c.id.as_str(), c.kind, c.read_only), ("a", "Sales MY", my.id.as_str(), ConnectorKind::Mysql, true));
    let slice = |from: usize, to: usize| String::from_utf16(&text.encode_utf16().collect::<Vec<_>>()[from..to]).unwrap();
    assert_eq!(slice(a.body_start, a.body_end), "(@\"Sales MY\"  select 'é)' )");
    assert_eq!(slice(a.inner_start, a.inner_end), "  select 'é)' ");
    assert_eq!(a.sql, "select 'é)'");
    let b = &s.parts[1];
    assert!(b.connection.is_none() && b.unknown.as_deref().is_some_and(|m| m.contains("no connection named \"nope\"")), "{b:?}");
    // A string holding `as (@` isn't combined: listed as loose (not sent to the AI).
    assert!(v[1].loose && v[1].parts.is_empty());
    // A part that isn't closed.
    let e = combined_parts(&st, ConnectorKind::Sqlite, "with a as (@\"Sales MY\" select 1");
    assert!(e[0].error.as_ref().is_some_and(|e| e.message.contains("closing parenthesis")), "{e:?}");
    assert!(combined_parts(&st, ConnectorKind::Sqlite, "select @x; with a as (select 1) select 2").is_empty());
}

/// Lineage leaves a combined statement out (read in the tab's dialect it
/// would draw the parts' tables as the tab's) and lists its parts, each to
/// be traced on its own connection.
#[tokio::test(flavor = "multi_thread")]
async fn lineage_leaves_combined_statements_to_their_parts() {
    let (st, _sink, _dir) = state();
    let mut c = ConnectionConfig::new(ConnectorKind::Mysql, AuthMethod::None);
    c.host = Some("db.invalid".into());
    save_profile(&st, "Sales MY", c, None);
    let sql = "select a from t;\nwith o as (@\"Sales MY\" select id from orders) select * from o;\nselect b from u";
    let v = lineage(&st, None, ConnectorKind::Sqlite, sql, Default::default(), false).await.unwrap();
    let names: Vec<&str> = v.graph.nodes.iter().filter(|n| n.kind == databrain_lineage::NodeKind::Table).map(|n| n.name.as_str()).collect();
    assert!(names.contains(&"t") && names.contains(&"u") && !names.iter().any(|n| n.contains("orders")), "{names:?}");
    assert_eq!(v.graph.statements.len(), 2);
    // Offsets stay the editor's: the last statement is where it is written.
    let last = v.graph.statements.last().unwrap();
    assert_eq!(&sql[last.range.start..last.range.end], "select b from u");
    assert_eq!(v.combined.len(), 1);
    let p = &v.combined[0].parts[0];
    assert_eq!((p.name.as_str(), p.sql.as_str(), p.connection.as_ref().map(|c| c.name.as_str())), ("o", "select id from orders", Some("Sales MY")));
}

#[derive(Default)]
pub(crate) struct TestUi(pub parking_lot::Mutex<Vec<(String, serde_json::Value)>>);
impl crate::ai_api::UiBridge for TestUi {
    fn emit(&self, channel: &str, payload: serde_json::Value) {
        self.0.lock().push((channel.into(), payload));
    }
    fn open_url(&self, _: &str) -> std::result::Result<(), String> {
        Ok(())
    }
}

fn state() -> (AppState, Arc<CollectingSink>, tempfile::TempDir) {
    let sink = Arc::new(CollectingSink::default());
    let ws = Arc::new(Workspace::open_in_memory().unwrap());
    let st = AppState::new(ws, Arc::new(MemoryStore::default()), sink.clone(), Arc::new(TestUi::default()));
    (st, sink, tempfile::tempdir().unwrap())
}

async fn finished_results(sink: &CollectingSink, job: &str) -> Vec<ResultInfo> {
    for _ in 0..500 {
        let evs = sink.0.lock().clone();
        if evs.iter().any(|e| matches!(e, JobEvent::JobFinished { job_id, .. } if job_id == job)) {
            return evs
                .into_iter()
                .filter_map(|e| match e {
                    JobEvent::StatementFinished { job_id, result: Some(r), .. } if job_id == job => Some(r),
                    _ => None,
                })
                .collect();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("job did not finish")
}

/// End-to-end: create a SQLite connection, run a script, page/filter/sort/
/// find/stats/copy/export the result, save a query and read history.
#[tokio::test]
async fn end_to_end_sqlite() {
    let (st, sink, dir) = state();
    let db = dir.path().join("demo.db");
    let profile = save_connection(
        &st,
        SaveConnectionArgs {
            profile: ConnectionProfile {
                id: String::new(),
                name: "Demo".into(),
                config: ConnectionConfig {
                    kind: ConnectorKind::Sqlite,
                    host: None,
                    port: None,
                    database: None,
                    file_path: Some(db.to_string_lossy().into()),
                    auth: AuthMethod::None,
                    ssl_mode: Default::default(),
                    read_only: false,
                    options: Default::default(),
                    ssh: None,
                },
                color: None,
                env: EnvTag::Dev,
                folder_id: None,
                has_secret: false,
                ai_policy: Default::default(),
                created_at: 0,
                updated_at: 0,
            },
            secret: None,
            clear_secret: false,
            extra_secrets: Default::default(),
        },
    )
    .unwrap();

    let t = test_connection(&st, profile.config.clone(), None, None, None, None).await.unwrap();
    assert!(t.server_version.starts_with("SQLite"));

    let script = "create table people(id integer primary key, name text, city text, age integer);\n\
        insert into people(name, city, age) values ('Ann','Hanoi',31),('Binh','Hue',25),('Chi','Hanoi',42),('Dung',null,19);\n\
        select * from people;";
    let resp = run_query(
        &st,
        RunRequest {
            connection_id: profile.id.clone(),
            tab_id: "t1".into(),
            sql: script.into(),
            base_offset: 5,
            row_limit: Some(1000),
            confirmed: false,
            origin: Default::default(),
            session_key: None,
            output_name: None,
            params: Default::default(),
            output_masks: None,
            part_rows: None,
            pushdown: None,
            only_part: None,
            reuse_parts: false,
            ai_parts: None,
            ai_step: None,
        },
    )
    .unwrap();
    let RunResponse::Started { job_id, statements } = resp else { panic!("expected start") };
    assert_eq!(statements.len(), 3);
    assert_eq!(statements[0].start, 5);
    let results = finished_results(&sink, &job_id).await;
    assert_eq!(results.len(), 1);
    let rid = results[0].id.clone();
    assert_eq!(results[0].total_rows, 4);

    let view = ViewSpec {
        filters: vec![ColumnFilter { column: 2, op: FilterOp::Equals, value: "Hanoi".into() }],
        quick_filter: None,
        sort: vec![SortKey { column: 3, descending: true }],
        first_rows: None,
    };
    let page = fetch_page(&st, rid.clone(), view.clone(), 0, 100).await.unwrap();
    assert_eq!(page.view_rows, 2);
    assert_eq!(page.rows[0][1].as_deref(), Some("Chi"));

    let f = find_in_result(&st, rid.clone(), ViewSpec::default(), "han".into(), None, 100, false).await.unwrap();
    assert_eq!(f.matches.len(), 2);

    let stats = column_stats(&st, rid.clone(), ViewSpec::default(), 2).await.unwrap();
    assert_eq!((stats.nulls, stats.distinct), (1, 2));

    let tsv = copy_rows(&st, rid.clone(), view.clone(), 0, 1, ExportOptions::new(ExportFormat::Tsv)).await.unwrap();
    assert_eq!(tsv, "id\tname\tcity\tage\n3\tChi\tHanoi\t42\n");

    let out = dir.path().join("hanoi.csv");
    let n = export_result(&st, rid.clone(), view, ExportOptions::new(ExportFormat::Csv), out.to_string_lossy().into()).await.unwrap();
    assert_eq!(n, 2);
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "id,name,city,age\n3,Chi,Hanoi,42\n1,Ann,Hanoi,31\n");
    assert!(export_result(&st, rid.clone(), ViewSpec::default(), ExportOptions::new(ExportFormat::Csv), "rel.csv".into()).await.is_err());

    // Explorer
    let objs = list_objects(&st, &profile.id, "main").await.unwrap();
    assert_eq!(objs[0].name, "people");
    assert!(list_connections(&st).unwrap()[0].connected);

    // Saved queries + history
    save_query(
        &st,
        SavedQuery {
            id: String::new(),
            name: "Hanoi people".into(),
            sql: "select * from people where city = 'Hanoi'".into(),
            connection_id: Some(profile.id.clone()),
            folder_id: None,
            description: None,
            tags: vec![],
            ai_example: false,
            created_at: 0,
            updated_at: 0,
        },
    )
    .unwrap();
    assert_eq!(list_saved_queries(&st, Some("hanoi".into())).unwrap().len(), 1);
    assert_eq!(list_history(&st, HistoryQuery::default()).unwrap().len(), 3);

    // Clearing history drops the results it produced, except what a tab still shows.
    let again = |sql: &str| RunRequest {
        connection_id: profile.id.clone(),
        tab_id: "t1".into(),
        sql: sql.into(),
        base_offset: 0,
        row_limit: Some(1000),
        confirmed: true,
        origin: Default::default(),
        session_key: None,
        output_name: None,
        params: Default::default(),
        output_masks: None,
        part_rows: None,
        pushdown: None,
        only_part: None,
        reuse_parts: false,
        ai_parts: None,
        ai_step: None,
    };
    let RunResponse::Started { job_id, .. } = run_query(&st, again("select count(*) from people")).unwrap() else { panic!() };
    let latest = finished_results(&sink, &job_id).await[0].id.clone();
    assert!(result_info(&st, &rid).is_ok());
    assert_eq!(clear_history(&st, Some(databrain_workspace::HistoryClear::All), false).unwrap(), 4);
    assert!(result_info(&st, &rid).is_err(), "the older result went with its history entry");
    assert!(result_info(&st, &latest).is_ok(), "the tab's current result stays");

    close_tab(&st, "t1");
    assert!(result_info(&st, &rid).is_err());
    delete_connection(&st, &profile.id).unwrap();
    assert!(list_connections(&st).unwrap().is_empty());
}

/// Switching to the local vault moves saved passwords; the connection
/// keeps working and a restart (new store instance) reads the vault.
#[tokio::test]
async fn credential_store_switch_moves_secrets() {
    use databrain_auth::{StoreKind, SwitchableStore, VaultStore};
    use secrecy::ExposeSecret;
    let dir = tempfile::tempdir().unwrap();
    let ws = Arc::new(Workspace::open_in_memory().unwrap());
    let keychain = Arc::new(MemoryStore::default());
    struct Shared(Arc<MemoryStore>);
    impl SecretStore for Shared {
        fn get(&self, r: &SecretRef) -> std::result::Result<Option<secrecy::SecretString>, databrain_auth::AuthError> {
            self.0.get(r)
        }
        fn set(&self, r: &SecretRef, v: &secrecy::SecretString) -> std::result::Result<(), databrain_auth::AuthError> {
            self.0.set(r, v)
        }
        fn delete(&self, r: &SecretRef) -> std::result::Result<(), databrain_auth::AuthError> {
            self.0.delete(r)
        }
    }
    let store = Arc::new(SwitchableStore::with_stores(StoreKind::Keychain, Box::new(Shared(keychain.clone())), Box::new(VaultStore::new(dir.path()))));
    let st = AppState::new(ws.clone(), store.clone(), Arc::new(CollectingSink::default()), Arc::new(TestUi::default()));
    st.set_credential_store(store.clone(), dir.path().to_path_buf());
    assert_eq!(credential_store(&st).kind, StoreKind::Keychain);
    let mut cfg = ConnectionConfig::new(ConnectorKind::Postgres, databrain_auth::AuthMethod::Password { user: "me".into() });
    cfg.host = Some("localhost".into());
    let saved = save_connection(
        &st,
        SaveConnectionArgs {
            profile: ConnectionProfile {
                id: String::new(),
                name: "PG".into(),
                config: cfg,
                color: None,
                env: EnvTag::None,
                folder_id: None,
                has_secret: false,
                ai_policy: Default::default(),
                created_at: 0,
                updated_at: 0,
            },
            secret: Some("hunter2".into()),
            clear_secret: false,
            extra_secrets: [("ssh".to_string(), "sshpw".to_string())].into_iter().collect(),
        },
    )
    .unwrap();

    let rep = set_credential_store(&st, StoreKind::Vault).await.unwrap();
    assert_eq!((rep.moved, rep.failed.len()), (2, 0));
    assert_eq!(credential_store(&st).kind, StoreKind::Vault);
    assert_eq!(saved_store_kind(&ws), StoreKind::Vault);
    assert!(keychain.get(&SecretRef::for_connection(&saved.id)).unwrap().is_none(), "removed from the keychain");
    assert_eq!(st.secrets.get(&SecretRef::for_connection(&saved.id)).unwrap().unwrap().expose_secret(), "hunter2");
    // "Restart": a new vault store reads the same files.
    let again = SwitchableStore::with_stores(saved_store_kind(&ws), Box::new(MemoryStore::default()), Box::new(VaultStore::new(dir.path())));
    assert_eq!(again.get(&SecretRef::slot(&saved.id, "ssh")).unwrap().unwrap().expose_secret(), "sshpw");
}

#[test]
fn seeds_bundled_duckdb_extensions() {
    let src = tempfile::tempdir().unwrap();
    let dst = tempfile::tempdir().unwrap();
    let plat = src.path().join("v1.5.6/osx_arm64");
    std::fs::create_dir_all(&plat).unwrap();
    std::fs::write(plat.join("excel.duckdb_extension"), b"bin").unwrap();
    std::fs::write(src.path().join("README.md"), b"x").unwrap();
    assert_eq!(seed_duckdb_extensions(src.path(), dst.path()), 1);
    assert!(dst.path().join("v1.5.6/osx_arm64/excel.duckdb_extension").is_file());
    assert!(!dst.path().join("README.md").exists());
    assert_eq!(seed_duckdb_extensions(src.path(), dst.path()), 0, "unchanged files are not copied again");
    #[cfg(feature = "duckdb")]
    assert_eq!(databrain_connector_duckdb::extension_dir().as_deref(), Some(&*dst.path().to_string_lossy()));
}

/// Deleting removes the connection, all its secrets and AI knowledge;
/// saved queries survive with no connection.
#[test]
fn delete_connection_cleans_up() {
    let (st, _sink, _dir) = state();
    let mut cfg = ConnectionConfig::new(ConnectorKind::Postgres, AuthMethod::Password { user: "me".into() });
    cfg.host = Some("db".into());
    let saved = save_connection(
        &st,
        SaveConnectionArgs {
            profile: ConnectionProfile {
                id: String::new(),
                name: "PG".into(),
                config: cfg,
                color: None,
                env: EnvTag::None,
                folder_id: None,
                has_secret: false,
                ai_policy: Default::default(),
                created_at: 0,
                updated_at: 0,
            },
            secret: Some("pw".into()),
            clear_secret: false,
            extra_secrets: [("ssh".to_string(), "sshpw".to_string()), ("client_secret".to_string(), "cs".to_string())].into_iter().collect(),
        },
    )
    .unwrap();
    let id = saved.id.clone();
    st.secrets.set(&SecretRef::slot(&id, "oauth"), &"tokens".to_string().into()).unwrap();
    st.workspace
        .kn_save_note(databrain_workspace::KnNote {
            id: String::new(),
            connection_id: id.clone(),
            target: None,
            body: "rule".into(),
            author: "user".into(),
            status: databrain_workspace::NoteStatus::Approved,
            created_at: 0,
            replaces: None,
        })
        .unwrap();
    let q = save_query(
        &st,
        SavedQuery {
            id: String::new(),
            name: "q".into(),
            sql: "select 1".into(),
            connection_id: Some(id.clone()),
            folder_id: None,
            description: None,
            tags: vec![],
            ai_example: false,
            created_at: 0,
            updated_at: 0,
        },
    )
    .unwrap();

    delete_connection(&st, &id).unwrap();
    assert!(list_connections(&st).unwrap().is_empty());
    for r in [SecretRef::for_connection(&id), SecretRef::slot(&id, "ssh"), SecretRef::slot(&id, "client_secret"), SecretRef::slot(&id, "oauth")] {
        assert!(st.secrets.get(&r).unwrap().is_none(), "{r:?} left behind");
    }
    assert!(st.workspace.kn_notes(&id).unwrap().is_empty());
    let kept = list_saved_queries(&st, None).unwrap();
    assert_eq!(kept.iter().find(|x| x.id == q.id).unwrap().connection_id, None);
    assert!(delete_connection(&st, &id).is_err(), "unknown id");
}

#[test]
fn secrets_are_stored_in_secret_store_only() {
    let (st, _sink, _dir) = state();
    let saved = save_connection(
        &st,
        SaveConnectionArgs {
            profile: ConnectionProfile {
                id: String::new(),
                name: "PG".into(),
                config: ConnectionConfig {
                    kind: ConnectorKind::Postgres,
                    host: Some("localhost".into()),
                    port: Some(5432),
                    database: Some("postgres".into()),
                    file_path: None,
                    auth: AuthMethod::Password { user: "me".into() },
                    ssl_mode: Default::default(),
                    read_only: false,
                    options: Default::default(),
                    ssh: None,
                },
                color: None,
                env: EnvTag::None,
                folder_id: None,
                has_secret: false,
                ai_policy: Default::default(),
                created_at: 0,
                updated_at: 0,
            },
            secret: Some("hunter2".into()),
            clear_secret: false,
            extra_secrets: [("ssh".to_string(), "sshpw".to_string()), ("bogus".to_string(), "x".to_string())].into_iter().collect(),
        },
    )
    .unwrap();
    assert!(saved.has_secret);
    let json = serde_json::to_string(&st.workspace.get_connection(&saved.id).unwrap()).unwrap();
    assert!(!json.contains("hunter2"));
    let r = SecretRef::for_connection(&saved.id);
    use secrecy::ExposeSecret;
    assert_eq!(st.secrets.get(&r).unwrap().unwrap().expose_secret(), "hunter2");
    assert_eq!(st.secrets.get(&SecretRef::slot(&saved.id, "ssh")).unwrap().unwrap().expose_secret(), "sshpw");
    // Folder move
    let f = save_folder(&st, Folder { id: String::new(), parent_id: None, name: "Prod".into(), kind: FolderKind::Connections }).unwrap();
    move_to_folder(&st, FolderKind::Connections, &saved.id, Some(f.id.clone())).unwrap();
    assert_eq!(st.workspace.get_connection(&saved.id).unwrap().folder_id, Some(f.id));
    #[cfg(feature = "duckdb-engine")]
    {
        assert_eq!(file_scan_sql("/d/x.csv", false).unwrap(), "SELECT *\nFROM read_csv('/d/x.csv')\nLIMIT 1000;");
        assert!(file_scan_sql("/d/x.exe", false).is_err());
    }

    // Editing without a secret keeps it; clearing removes it.
    let mut p = saved.clone();
    p.has_secret = false;
    let kept = save_connection(&st, SaveConnectionArgs { profile: p.clone(), secret: None, clear_secret: false, extra_secrets: Default::default() }).unwrap();
    assert!(kept.has_secret);
    let cleared = save_connection(
        &st,
        SaveConnectionArgs { profile: p, secret: None, clear_secret: true, extra_secrets: [("ssh".to_string(), String::new())].into_iter().collect() },
    )
    .unwrap();
    assert!(!cleared.has_secret);
    assert!(st.secrets.get(&r).unwrap().is_none());
    assert!(st.secrets.get(&SecretRef::slot(&saved.id, "ssh")).unwrap().is_none());
    assert!(st.secrets.get(&SecretRef::slot(&saved.id, "bogus")).unwrap().is_none());
}

/// No secret reaches workspace.db or its WAL as bytes: the password, an SSH
/// password, an SSH key's passphrase, a key-pair passphrase, an option
/// whose name says it holds a secret (`token`, `api_secret`) and a password
/// in a connection string (moved to the keychain for MongoDB, cut out of
/// any other option's URL). The keychain has the ones it should.
#[test]
fn secrets_never_reach_the_workspace_files() {
    use databrain_connector_core::{SshAuth, SshConfig};
    use secrecy::ExposeSecret;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("workspace.db");
    let ws = Arc::new(Workspace::open(&db).unwrap());
    let st = AppState::new(ws, Arc::new(MemoryStore::default()), Arc::new(CollectingSink::default()), Arc::new(TestUi::default()));
    let profile = |name: &str, config: ConnectionConfig| ConnectionProfile {
        id: String::new(),
        name: name.into(),
        config,
        color: None,
        env: EnvTag::None,
        folder_id: None,
        has_secret: false,
        ai_policy: Default::default(),
        created_at: 0,
        updated_at: 0,
    };
    let save = |p: ConnectionProfile, secret: Option<&str>, extra: &[(&str, &str)]| {
        save_connection(
            &st,
            SaveConnectionArgs {
                profile: p,
                secret: secret.map(str::to_string),
                clear_secret: false,
                extra_secrets: extra.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            },
        )
        .unwrap()
    };
    // Postgres through an SSH bastion signed in with a password, with secret options.
    let mut pg = ConnectionConfig::new(ConnectorKind::Postgres, AuthMethod::Password { user: "me".into() });
    pg.host = Some("db.internal".into());
    pg.ssh = Some(SshConfig { host: "bastion".into(), port: 22, user: "jump".into(), auth: SshAuth::Password, host_key_fingerprint: None });
    pg.options.insert("token".into(), "tok-SECRET-55".into());
    pg.options.insert("api_secret".into(), "api-SECRET-56".into());
    pg.options.insert("proxy_url".into(), "http://px:url-SECRET-57@proxy:3128".into());
    pg.options.insert("mirror_url".into(), "http://px:pa/ss-SECRET-63@mirror/x".into());
    pg.options.insert("application_name".into(), "kept".into());
    let pg = save(profile("PG", pg), Some("hunter2"), &[("ssh", "ssh-SECRET-58")]);
    // An SSH key with a passphrase (the `ssh` slot).
    let mut keyed = ConnectionConfig::new(ConnectorKind::Mysql, AuthMethod::Password { user: "me".into() });
    keyed.host = Some("db.internal".into());
    keyed.ssh = Some(SshConfig {
        host: "bastion".into(),
        port: 22,
        user: "jump".into(),
        auth: SshAuth::Key { path: "~/.ssh/id_ed25519".into() },
        host_key_fingerprint: None,
    });
    let keyed = save(profile("MySQL", keyed), Some("hunter2"), &[("ssh", "keypass-SECRET-59")]);
    // A Snowflake key pair with a passphrase (the `passphrase` slot).
    let mut sf = ConnectionConfig::new(ConnectorKind::Snowflake, AuthMethod::KeyPair { user: "me".into() });
    sf.options.insert("account".into(), "xy12345".into());
    let sf = save(profile("SF", sf), Some("-----BEGIN ENCRYPTED PRIVATE KEY-----key-SECRET-60"), &[("passphrase", "kp-SECRET-61")]);
    // A password in a MongoDB connection string.
    let mut mongo = ConnectionConfig::new(ConnectorKind::Mongodb, AuthMethod::Password { user: "ann".into() });
    mongo.options.insert("uri".into(), "mongodb://ann:uri-SECRET-62@mongo.internal/db".into());
    let mongo = save(profile("Mongo", mongo), None, &[]);

    // What the app keeps of them, on disk, as bytes.
    let mut bytes = std::fs::read(&db).unwrap();
    for ext in ["-wal", "-shm", "-journal"] {
        if let Ok(b) = std::fs::read(dir.path().join(format!("workspace.db{ext}"))) {
            bytes.extend(b);
        }
    }
    assert!(bytes.windows(4).any(|w| w == b"kept"), "the files hold the settings");
    let found = |s: &str| bytes.windows(s.len()).any(|w| w == s.as_bytes());
    for secret in ["hunter2", "SECRET"] {
        assert!(!found(secret), "{secret} is in workspace.db");
    }
    let rec = st.workspace.get_connection(&pg.id).unwrap();
    assert_eq!(rec.config.options.get("application_name").map(String::as_str), Some("kept"));
    assert_eq!(rec.config.options.get("proxy_url").map(String::as_str), Some("http://px@proxy:3128"));
    // A password with `/` in it goes as other URL passwords do (it kept `***` before).
    assert_eq!(rec.config.options.get("mirror_url").map(String::as_str), Some("http://px@mirror/x"));
    let m = st.workspace.get_connection(&mongo.id).unwrap();
    assert_eq!(m.config.options.get("uri").map(String::as_str), Some("mongodb://mongo.internal/db"));
    assert_eq!(m.config.auth, AuthMethod::Password { user: "ann".into() });

    // The keychain has them.
    let get = |r: SecretRef| st.secrets.get(&r).unwrap().map(|s| s.expose_secret().to_string());
    assert_eq!(get(SecretRef::for_connection(&pg.id)).as_deref(), Some("hunter2"));
    assert_eq!(get(SecretRef::slot(&pg.id, "ssh")).as_deref(), Some("ssh-SECRET-58"));
    assert_eq!(get(SecretRef::slot(&keyed.id, "ssh")).as_deref(), Some("keypass-SECRET-59"));
    assert_eq!(get(SecretRef::slot(&sf.id, "passphrase")).as_deref(), Some("kp-SECRET-61"));
    assert_eq!(get(SecretRef::for_connection(&mongo.id)).as_deref(), Some("uri-SECRET-62"));
}

/// A connection that fails (nothing listening, a malformed connection
/// string, an SSH server that refuses) never says the password it was
/// given: not the sign-in's, not one in a MongoDB or Neo4j string, not
/// the SSH password. Each connector's error and the tunnel's.
#[tokio::test(flavor = "multi_thread")]
async fn failed_connections_never_say_the_password() {
    use databrain_connector_core::{SshAuth, SshConfig};
    let (st, _sink, _dir) = state();
    st.engine.workspace().set_setting("connect_timeout_secs", &serde_json::json!(5)).unwrap();
    // Takes the connection and closes it: past the reachability check, the
    // driver's own error.
    let closer = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed = closer.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((s, _)) = closer.accept().await {
            drop(s);
        }
    });
    let server = |kind: ConnectorKind| {
        let mut c = ConnectionConfig::new(kind, AuthMethod::Password { user: "ann".into() });
        c.host = Some("127.0.0.1".into());
        c.port = Some(closed);
        c.ssl_mode = databrain_connector_core::SslMode::Disable;
        c
    };
    let with_uri = |kind: ConnectorKind, uri: String| {
        let mut c = ConnectionConfig::new(kind, AuthMethod::Password { user: "ann".into() });
        c.options.insert("uri".into(), uri);
        c
    };
    let mut cases = vec![];
    for kind in [ConnectorKind::Postgres, ConnectorKind::Mysql, ConnectorKind::Mssql, ConnectorKind::Clickhouse, ConnectorKind::Neo4j] {
        cases.push((format!("{kind:?}"), server(kind), Some("Pw-SECRET-1"), None));
    }
    for uri in [
        format!("mongodb://ann:Uri-SECRET-2@127.0.0.1:{closed}/?serverSelectionTimeoutMS=300&connectTimeoutMS=300"),
        "mongodb://ann:Uri-SECRET-2@".to_string(),
        format!("mongodb://ann:Uri-SECRET-2@127.0.0.1:{closed}/?authMechanism=NOPE"),
        format!("mongodb://ann:Uri%ZZ-SECRET-2@127.0.0.1:{closed}/"),
        format!("mongodb://ann:a@b/c-SECRET-2@127.0.0.1:{closed}/"),
        "mongodb://ann:Uri-SECRET-2@127.0.0.1:notaport/".to_string(),
        "mongodb+srv://ann:Uri-SECRET-2@db.invalid:27017/".to_string(),
    ] {
        cases.push((uri.clone(), with_uri(ConnectorKind::Mongodb, uri), None, None));
    }
    for uri in [
        format!("neo4j://neo4j:Uri-SECRET-3@127.0.0.1:{closed}"),
        format!("bogus://neo4j:Uri-SECRET-3@127.0.0.1:{closed}"),
        "neo4j://neo4j:Uri-SECRET-3@[bad".to_string(),
    ] {
        cases.push((uri.clone(), with_uri(ConnectorKind::Neo4j, uri), Some("Pw-SECRET-1"), None));
    }
    // An SSH server that isn't there, with an SSH password.
    let mut ssh = server(ConnectorKind::Postgres);
    ssh.ssh =
        Some(SshConfig { host: "127.0.0.1".into(), port: closed, user: "jump".into(), auth: SshAuth::Password, host_key_fingerprint: Some("SHA256:x".into()) });
    cases.push(("ssh".into(), ssh, Some("Pw-SECRET-1"), Some("Ssh-SECRET-4")));
    for (what, cfg, secret, ssh_secret) in cases {
        let r =
            tokio::time::timeout(Duration::from_secs(30), test_connection(&st, cfg, secret.map(str::to_string), None, ssh_secret.map(str::to_string), None))
                .await
                .unwrap_or_else(|_| panic!("{what}: no answer"));
        let e = r.err().unwrap_or_else(|| panic!("{what}: connected"));
        let text = format!("{} {:?}", e.message, e.code);
        assert!(!text.contains("SECRET"), "{what}: {text}");
    }
}

/// A server that accepts TCP but never answers (what makes drivers hang):
/// Test gives up after the connect timeout, and Cancel stops it at once.
/// A closed port fails right away.
#[tokio::test(flavor = "multi_thread")]
async fn test_connection_times_out_and_cancels() {
    let (st, _sink, _dir) = state();
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();
    let hold = tokio::spawn(async move {
        let mut keep = vec![];
        while let Ok((c, _)) = silent.accept().await {
            keep.push(c);
        }
    });
    let cfg = ConnectionConfig {
        kind: ConnectorKind::Postgres,
        host: Some("127.0.0.1".into()),
        port: Some(port),
        database: Some("x".into()),
        file_path: None,
        auth: AuthMethod::Password { user: "u".into() },
        ssl_mode: databrain_connector_core::SslMode::Disable,
        read_only: false,
        options: Default::default(),
        ssh: None,
    };
    st.engine.workspace().set_setting("connect_timeout_secs", &serde_json::json!(3)).unwrap();
    let t = std::time::Instant::now();
    let e = test_connection(&st, cfg.clone(), Some("p".into()), None, None, Some("a".into())).await.unwrap_err();
    assert!(e.message.contains("No connection after 3 s"), "{}", e.message);
    assert!(t.elapsed() < Duration::from_secs(6), "{:?}", t.elapsed());

    st.engine.workspace().set_setting("connect_timeout_secs", &serde_json::json!(60)).unwrap();
    let st = Arc::new(st);
    let st2 = st.clone();
    let c2 = cfg.clone();
    let run = tokio::spawn(async move { test_connection(&st2, c2, Some("p".into()), None, None, Some("b".into())).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let t = std::time::Instant::now();
    assert!(cancel_test_connection(&st, "b"));
    let e = run.await.unwrap().unwrap_err();
    assert_eq!(e.kind, "cancelled");
    assert!(t.elapsed() < Duration::from_secs(1));
    assert!(!cancel_test_connection(&st, "b"), "finished tests are forgotten");
    hold.abort();

    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let t = std::time::Instant::now();
    let e = test_connection(&st, ConnectionConfig { port: Some(closed), ..cfg }, Some("p".into()), None, None, None).await.unwrap_err();
    assert!(e.message.contains("refused"), "{}", e.message);
    // Well before the 60 s timeout. Windows retries a refused connect
    // (about 2 s in all), other systems fail at once.
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
}

/// Live Postgres (DATABRAIN_PG_*): a good Test connects, a wrong password
/// fails at once, and a host that drops packets fails within the probe time.
#[ignore = "live: needs DATABRAIN_PG_HOST (cargo test -- --ignored)"]
#[tokio::test(flavor = "multi_thread")]
async fn test_connection_live_postgres() {
    let host = std::env::var("DATABRAIN_PG_HOST").expect("live test: DATABRAIN_PG_HOST not set (run with --ignored)");
    let (st, _sink, _dir) = state();
    let cfg = ConnectionConfig {
        kind: ConnectorKind::Postgres,
        host: Some(host),
        port: std::env::var("DATABRAIN_PG_PORT").ok().and_then(|p| p.parse().ok()),
        database: Some("postgres".into()),
        file_path: None,
        auth: AuthMethod::Password { user: std::env::var("DATABRAIN_PG_USER").unwrap_or_else(|_| "postgres".into()) },
        ssl_mode: databrain_connector_core::SslMode::Disable,
        read_only: false,
        options: Default::default(),
        ssh: None,
    };
    let pw = std::env::var("DATABRAIN_PG_PASSWORD").ok();
    let ok = test_connection(&st, cfg.clone(), pw, None, None, None).await.unwrap();
    assert!(ok.server_version.contains("PostgreSQL"), "{}", ok.server_version);
    let t = std::time::Instant::now();
    let e = test_connection(&st, cfg.clone(), Some("wrong".into()), None, None, None).await.unwrap_err();
    assert!(e.message.contains("password"), "{e:?}");
    assert!(t.elapsed() < Duration::from_secs(3));
    // TEST-NET-1 (RFC 5737): never routed, packets are dropped.
    let t = std::time::Instant::now();
    let e = test_connection(&st, ConnectionConfig { host: Some("192.0.2.1".into()), ..cfg }, Some("x".into()), None, None, None).await.unwrap_err();
    assert!(e.message.contains("No answer") || e.message.contains("Cannot reach"), "{}", e.message);
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
}

fn save_profile(st: &AppState, name: &str, config: ConnectionConfig, secret: Option<&str>) -> ConnectionProfile {
    save_connection(
        st,
        SaveConnectionArgs {
            profile: ConnectionProfile {
                id: String::new(),
                name: name.into(),
                config,
                color: None,
                env: EnvTag::Dev,
                folder_id: None,
                has_secret: false,
                ai_policy: Default::default(),
                created_at: 0,
                updated_at: 0,
            },
            secret: secret.map(str::to_string),
            clear_secret: false,
            extra_secrets: Default::default(),
        },
    )
    .unwrap()
}

async fn exec(st: &AppState, id: &str, sql: &str) {
    let s = st.engine.session_for_tests(id).await.unwrap();
    for stmt in sql.split(';').map(str::trim).filter(|x| !x.is_empty()) {
        s.execute(databrain_connector_core::Statement::internal(stmt), Default::default()).await.unwrap().collect().await.unwrap();
    }
}

/// SQLite (fingerprints, no object versions): the explorer is served from
/// the cache without a connection, unchanged schemas are not listed again,
/// a changed one is listed again and its columns go stale.
#[tokio::test]
async fn explorer_cache_sqlite() {
    let (st, _sink, dir) = state();
    let db = dir.path().join("x.db");
    let cfg = ConnectionConfig {
        kind: ConnectorKind::Sqlite,
        host: None,
        port: None,
        database: None,
        file_path: Some(db.to_string_lossy().into()),
        auth: AuthMethod::None,
        ssl_mode: Default::default(),
        read_only: false,
        options: Default::default(),
        ssh: None,
    };
    let p = save_profile(&st, "x", cfg.clone(), None);
    assert!(cached_explorer(&st, &p.id).unwrap().schemas.is_none(), "nothing cached yet");
    exec(&st, &p.id, "create table a (id int); create table b (id int)").await;
    let schemas = list_schemas(&st, &p.id).await.unwrap();
    let main = schemas[0].name.clone();
    list_objects(&st, &p.id, &main).await.unwrap();
    describe(&st, &p.id, &main, "a").await.unwrap();
    flush_explorer_cache(&st).await;

    // Restart: a new engine over the same workspace, nothing connected.
    st.engine.disconnect(&p.id);
    let c = cached_explorer(&st, &p.id).unwrap();
    assert_eq!(c.schemas.unwrap().len(), schemas.len());
    assert_eq!(cached_objects(&st, &p.id, &main).unwrap().unwrap().objects.len(), 2);
    assert!(!cached_columns(&st, &p.id, &main, "a").unwrap().unwrap().stale);
    assert!(st.engine.connected_ids().is_empty(), "cache reads never connect");

    let r = revalidate_explorer(&st, &p.id, std::slice::from_ref(&main), true).await.unwrap();
    assert!(r.fingerprints);
    // First check records the fingerprint (one listing), then nothing.
    let r = revalidate_explorer(&st, &p.id, std::slice::from_ref(&main), true).await.unwrap();
    assert_eq!((r.refreshed.len(), r.unchanged), (0, 1), "{r:?}");
    assert!(revalidate_explorer(&st, &p.id, &[], false).await.unwrap().skipped, "checked moments ago");

    exec(&st, &p.id, "create table c (id int)").await;
    let r = revalidate_explorer(&st, &p.id, &[], true).await.unwrap();
    assert_eq!(r.refreshed.len(), 1);
    assert_eq!(r.refreshed[0].mode, RefreshMode::Full);
    assert_eq!(cached_objects(&st, &p.id, &main).unwrap().unwrap().objects.len(), 3);
    assert!(cached_columns(&st, &p.id, &main, "a").unwrap().unwrap().stale, "no versions: columns are checked again");

    // Pointing the connection elsewhere clears the cache.
    let mut moved = p.clone();
    moved.config.file_path = Some(dir.path().join("y.db").to_string_lossy().into());
    save_profile_update(&st, moved);
    assert!(cached_explorer(&st, &p.id).unwrap().schemas.is_none());
}

/// The ER diagram reads live and keeps what it read; when the database
/// can't be read, it shows the cached tables and says why.
#[tokio::test]
async fn er_diagram_works_offline_from_the_cache() {
    let (st, _sink, dir) = state();
    let db = dir.path().join("er.db");
    let cfg = ConnectionConfig {
        kind: ConnectorKind::Sqlite,
        host: None,
        port: None,
        database: None,
        file_path: Some(db.to_string_lossy().into()),
        auth: AuthMethod::None,
        ssl_mode: Default::default(),
        read_only: false,
        options: Default::default(),
        ssh: None,
    };
    let p = save_profile(&st, "er", cfg, None);
    exec(
        &st,
        &p.id,
        "create table customers (id integer primary key); create table orders (id integer primary key, customer_id integer references customers(id))",
    )
    .await;
    let main = list_schemas(&st, &p.id).await.unwrap()[0].name.clone();
    let live = schema_tables(&st, &p.id, &main).await.unwrap();
    assert_eq!((live.offline.as_deref(), live.tables.len()), (None, 2));
    assert_eq!(live.tables[1].foreign_keys.len(), 1);
    st.meta.flush().await;

    // The database can't be opened any more (a folder where the file was).
    st.engine.disconnect(&p.id);
    std::fs::remove_file(&db).unwrap();
    std::fs::create_dir(&db).unwrap();
    let off = schema_tables(&st, &p.id, &main).await.unwrap();
    assert!(off.offline.is_some(), "says why");
    assert_eq!(off.tables, live.tables, "what was read last, keys included");
    // Nothing cached for a schema: the error, as before.
    assert!(schema_tables(&st, &p.id, "other").await.is_err());
}

/// The table tab opens from the explorer cache's description: once a
/// table was described, opening it again asks the server nothing (a
/// change made outside DataBrain shows after Refresh, as the explorer's
/// own check would find it). DDL run in DataBrain, a cache filled by a
/// schema-wide read (no defaults on some engines), and Refresh ask the
/// server.
#[tokio::test]
async fn table_tab_opens_from_the_cached_description() {
    let (st, _sink, dir) = state();
    let db = dir.path().join("t.db");
    let mut cfg = ConnectionConfig::new(ConnectorKind::Sqlite, AuthMethod::None);
    cfg.file_path = Some(db.to_string_lossy().into());
    let p = save_profile(&st, "t", cfg.clone(), None);
    // Another connection to the same file: DDL run on one is a change for both.
    let twin = save_profile(&st, "t twin", cfg, None);
    exec(
        &st,
        &p.id,
        "create table parent (id integer primary key); create table t (id integer primary key, name text default 'x', pid integer references parent (id))",
    )
    .await;
    let main = list_schemas(&st, &p.id).await.unwrap()[0].name.clone();
    list_objects(&st, &p.id, &main).await.unwrap();
    list_objects(&st, &twin.id, &main).await.unwrap();
    let names = |d: &ObjectDetail| d.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
    let first = describe_with(&st, &p.id, &main, "t", false).await.unwrap();
    assert_eq!(names(&first), ["id", "name", "pid"]);
    flush_explorer_cache(&st).await;

    // Changed behind the run loop's back (as by another program): the cached description.
    exec(&st, &p.id, "alter table t add column outside text").await;
    st.engine.forget_descriptions(&p.id);
    let cached = describe_with(&st, &p.id, &main, "t", false).await.unwrap();
    assert_eq!(names(&cached), ["id", "name", "pid"], "from the cache");
    assert_eq!(cached.columns[1].default.as_deref(), first.columns[1].default.as_deref(), "with what describe read");
    assert_eq!(cached.foreign_keys.len(), 1);
    assert_eq!((cached.object.name.as_str(), cached.object.kind), ("t", databrain_connector_core::ObjectKind::Table));
    // Refresh asks the server.
    let fresh = describe_with(&st, &p.id, &main, "t", true).await.unwrap();
    assert_eq!(names(&fresh), ["id", "name", "pid", "outside"]);
    flush_explorer_cache(&st).await;

    // DDL run in DataBrain: its tables count as changed; the next open asks the server.
    let ddl = RunRequest {
        connection_id: p.id.clone(),
        tab_id: "t1".into(),
        sql: "alter table t add column inside text".into(),
        base_offset: 0,
        row_limit: None,
        confirmed: true,
        origin: Default::default(),
        session_key: None,
        output_name: None,
        params: Default::default(),
        output_masks: None,
        part_rows: None,
        pushdown: None,
        only_part: None,
        reuse_parts: false,
        ai_parts: None,
        ai_step: None,
    };
    describe_with(&st, &twin.id, &main, "t", false).await.unwrap();
    flush_explorer_cache(&st).await;
    assert!(st.workspace.meta_described(&twin.id, &main, "t").unwrap().is_some());
    st.engine.run_and_wait(&st.hub, ddl, None).await.unwrap();
    assert!(st.workspace.meta_described(&p.id, &main, "t").unwrap().is_none(), "marked stale");
    assert!(st.workspace.meta_described(&twin.id, &main, "t").unwrap().is_none(), "the same file's other connection too");
    // A read in the same millisecond as the change counts as before it.
    tokio::time::sleep(Duration::from_millis(3)).await;
    let after = describe_with(&st, &p.id, &main, "t", false).await.unwrap();
    assert_eq!(names(&after), ["id", "name", "pid", "outside", "inside"]);
    flush_explorer_cache(&st).await;
    assert!(st.workspace.meta_described(&p.id, &main, "t").unwrap().is_some(), "described again: current");

    // A schema-wide read (the ER diagram) replaces it with less: not a description.
    schema_tables(&st, &p.id, &main).await.unwrap();
    flush_explorer_cache(&st).await;
    assert!(st.workspace.meta_described(&p.id, &main, "t").unwrap().is_none(), "a schema-wide read isn't a description");
    exec(&st, &p.id, "alter table t add column late text").await;
    st.engine.forget_descriptions(&p.id);
    assert_eq!(names(&describe_with(&st, &p.id, &main, "t", false).await.unwrap()).last().map(String::as_str), Some("late"), "asked the server");
}

fn save_profile_update(st: &AppState, p: ConnectionProfile) {
    save_connection(st, SaveConnectionArgs { profile: p, secret: None, clear_secret: false, extra_secrets: Default::default() }).unwrap();
}

/// Test data: generated from the column types, foreign keys take the
/// parent's keys, keys count past the table's maximum, and the rows go in
/// through the load path. A read-only connection refuses the load.
#[tokio::test]
async fn test_data_generates_and_loads_sqlite() {
    let (st, _sink, dir) = state();
    let db = dir.path().join("t.db");
    let cfg = ConnectionConfig {
        kind: ConnectorKind::Sqlite,
        host: None,
        port: None,
        database: None,
        file_path: Some(db.to_string_lossy().into()),
        auth: AuthMethod::None,
        ssl_mode: Default::default(),
        read_only: false,
        options: Default::default(),
        ssh: None,
    };
    let p = save_profile(&st, "t", cfg.clone(), None);
    exec(
        &st,
        &p.id,
        "create table customers (id integer primary key, email varchar(60) not null); \
         insert into customers values (10, 'a@x'); insert into customers values (20, 'b@x'); \
         create table orders (id integer primary key, customer_id integer not null references customers(id), \
           amount numeric(8,2), placed date, note text, shape integer[]); \
         insert into orders (id, customer_id) values (5, 10)",
    )
    .await;
    let main = list_schemas(&st, &p.id).await.unwrap()[0].name.clone();
    // Nothing known yet: the dialog waits for the database.
    assert!(cached_test_data_plan(&st, &p.id, &main, "orders").unwrap().is_none());
    let plan = test_data_plan(&st, &p.id, &main, "orders").await.unwrap();
    assert_eq!(plan.foreign_keys.len(), 1);
    assert!(plan.warnings[0].contains("foreign key"), "{:?}", plan.warnings);
    let cid = plan.columns.iter().find(|c| c.name == "customer_id").unwrap();
    assert!(cid.parent.as_deref().is_some_and(|x| x.contains("customers")), "{cid:?}");

    // A table the explorer has described: shown at once, foreign keys included.
    let d = describe(&st, &p.id, &main, "orders").await.unwrap();
    st.meta.flush().await;
    assert_eq!(cached_test_data_plan(&st, &p.id, &main, "orders").unwrap(), Some(plan.clone()));
    // Columns cached without foreign keys (before they were kept): the columns, no keys.
    st.engine.workspace().meta_put_columns(&p.id, &main, "orders", &d.columns).unwrap();
    let seen = cached_test_data_plan(&st, &p.id, &main, "orders").unwrap().expect("explorer cache");
    let names = |p: &databrain_query_engine::testdata::TestDataPlan| p.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&seen), names(&plan));
    assert!(seen.foreign_keys.is_empty());
    // The AI index, read later, has the foreign keys too: the same plan as the database's.
    let indexed = |kind: &str| databrain_workspace::KnObject {
        schema: main.clone(),
        name: "orders".into(),
        kind: kind.into(),
        comment: None,
        row_estimate: None,
        columns: d.columns.clone(),
        foreign_keys: d.foreign_keys.clone(),
    };
    st.engine.workspace().kn_upsert_objects(&p.id, &[indexed("table")]).unwrap();
    assert_eq!(cached_test_data_plan(&st, &p.id, &main, "orders").unwrap(), Some(plan.clone()));
    // Indexed as a view: the database is asked (and says why not).
    st.engine.workspace().kn_upsert_objects(&p.id, &[indexed("view")]).unwrap();
    assert!(cached_test_data_plan(&st, &p.id, &main, "orders").unwrap().is_none());

    let spec = |rows| databrain_query_engine::testdata::TestDataSpec {
        rows,
        null_percent: 20,
        seed: Some(3),
        skip: vec![],
        fill: vec![],
        parent_keys: true,
        patterns: Default::default(),
    };
    let made = generate_test_data(&st, &p.id, &main, "orders", spec(50), None, None).await.unwrap();
    assert_eq!(made.output.rows, 50);
    assert!(made.notes.iter().any(|n| n.contains("2 existing keys")), "{:?}", made.notes);
    let args = LoadResultArgs {
        target_connection_id: p.id.clone(),
        table: made.table.clone(),
        mode: Default::default(),
        key_columns: vec![],
        create_table: false,
        confirmed: false,
        every_row: None,
        empty_clears: None,
    };
    let dry = dry_run_result_load(&st, &made.output.result_id, args.clone()).await.unwrap();
    assert!(dry.ok, "{dry:?}");
    let r = load_result(&st, &made.output.result_id, args, "l1").await.unwrap();
    assert_eq!(r.rows, 50);
    let s = st.engine.session_for_tests(&p.id).await.unwrap();
    let (_, rows) = databrain_connector_core::query_table(
        &*s,
        databrain_connector_core::Statement::internal(
            "select count(*), min(id), sum(customer_id not in (10, 20)), sum(shape is not null) from orders where id <> 5",
        ),
    )
    .await
    .unwrap();
    assert_eq!(rows[0], vec![Some("50".into()), Some("6".into()), Some("0".into()), Some("0".into())], "keys after the max, parents' keys, geometry left out");

    // Same seed, same rows; the previous generation is freed.
    let again = generate_test_data(&st, &p.id, &main, "orders", spec(50), None, None).await.unwrap();
    assert!(st.results().get(&made.output.result_id).is_err(), "previous rows freed");
    assert_eq!(again.seed, 3);
    assert!(generate_test_data(&st, &p.id, &main, "orders", spec(0), None, None).await.is_err());

    // Read-only: rows can be made and previewed, not loaded.
    let mut ro = cfg.clone();
    ro.read_only = true;
    let q = save_profile(&st, "ro", ro, None);
    let made = generate_test_data(&st, &q.id, &main, "customers", spec(5), None, None).await.unwrap();
    let args = LoadResultArgs {
        target_connection_id: q.id.clone(),
        table: made.table.clone(),
        mode: Default::default(),
        key_columns: vec![],
        create_table: false,
        confirmed: false,
        every_row: None,
        empty_clears: None,
    };
    let e = load_result(&st, &made.output.result_id, args, "l2").await.unwrap_err();
    assert!(e.message.contains("read-only"), "{}", e.message);
}

/// "Generate with AI": the AI is asked only for free-text columns (not the
/// key or foreign keys), its values go in where they fit the column, and the
/// rows load. Without a provider the request fails before anything is made.
#[tokio::test(flavor = "multi_thread")]
async fn test_data_takes_ai_rows_for_text_columns() {
    use databrain_query_engine::testdata::{AiSample, TestDataSpec};
    let (st, _sink, dir) = state();
    let db = dir.path().join("ai.db");
    let cfg = ConnectionConfig {
        kind: ConnectorKind::Sqlite,
        host: None,
        port: None,
        database: None,
        file_path: Some(db.to_string_lossy().into()),
        auth: AuthMethod::None,
        ssl_mode: Default::default(),
        read_only: false,
        options: Default::default(),
        ssh: None,
    };
    let p = save_profile(&st, "ai", cfg, None);
    exec(
        &st,
        &p.id,
        "create table teams (id integer primary key); insert into teams values (1); insert into teams values (2); \
         create table people (id integer primary key, team_id integer not null references teams(id), \
           full_name varchar(20) not null, email varchar(40), age integer); \
         create unique index ux_people_email on people (email); \
         create unique index ux_people_name on people (full_name, team_id)",
    )
    .await;
    let main = list_schemas(&st, &p.id).await.unwrap()[0].name.clone();
    let spec = TestDataSpec { rows: 8, null_percent: 0, seed: Some(5), skip: vec![], fill: vec![], parent_keys: true, patterns: Default::default() };

    let ask = st.engine.test_data_ai_ask(&p.id, &main, "people", &spec, false, 100).await.unwrap().expect("text columns");
    let names: Vec<&str> = ask.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["full_name", "email"], "text only: not the key, the foreign key or numbers");
    assert_eq!(ask.rows, 8, "never more AI rows than rows");
    assert!(ask.columns[1].unique, "a unique index outside the CREATE TABLE");
    assert_eq!(ask.columns[0].max_chars, Some(20));
    assert!(ask.others.iter().any(|o| o.contains("team_id") && o.contains("existing keys of a parent table")), "{:?}", ask.others);
    assert!(!ask.others.iter().any(|o| o.contains("teams")), "other tables aren't named: {:?}", ask.others);
    let all = st.engine.test_data_ai_ask(&p.id, &main, "people", &spec, true, 100).await.unwrap().unwrap();
    let names: Vec<&str> = all.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["full_name", "email", "age"], "every column: still not keys");

    let sample = AiSample {
        columns: vec!["full_name".into(), "email".into()],
        rows: vec![
            vec![Some("Linh Tran".into()), Some("linh@example.com".into())],
            vec![Some("Name longer than twenty".into()), Some("minh@example.com".into())],
        ],
    };
    let data = st.engine.generate_test_data_with(&p.id, &main, "people", &spec, Some(&sample)).await.unwrap();
    assert!(data.notes.iter().any(|n| n.starts_with("AI wrote 2 rows for full_name, email")), "{:?}", data.notes);
    assert!(data.notes.iter().any(|n| n.contains("didn't fit")), "{:?}", data.notes);
    let made = super::results::store_test_data(&st, &p.id, &main, "people", spec.rows, data).unwrap();
    let args = LoadResultArgs {
        target_connection_id: p.id.clone(),
        table: made.table.clone(),
        mode: Default::default(),
        key_columns: vec![],
        create_table: false,
        confirmed: false,
        every_row: None,
        empty_clears: None,
    };
    load_result(&st, &made.output.result_id, args, "ai-load").await.unwrap();
    let s = st.engine.session_for_tests(&p.id).await.unwrap();
    let rows = databrain_connector_core::query_text(
        &*s,
        "select count(*), sum(full_name like 'Linh Tran%'), count(distinct email), sum(team_id not in (1, 2)), max(length(full_name)), \
         count(distinct full_name || '|' || team_id) from people",
    )
    .await
    .unwrap();
    assert_eq!(rows[0][0].as_deref(), Some("8"));
    assert_eq!(rows[0][1].as_deref(), Some("4"), "every other row (numbered where (full_name, team_id) would repeat)");
    assert_eq!(rows[0][2].as_deref(), Some("8"), "unique emails, AI repeats included");
    assert_eq!(rows[0][3].as_deref(), Some("0"), "foreign keys from the parent");
    assert!(rows[0][4].as_deref().unwrap().parse::<u32>().unwrap() <= 20);
    assert_eq!(rows[0][5].as_deref(), Some("8"), "UNIQUE (full_name, team_id) holds with 2 parents and reused AI rows");

    // Patterns: a default from the column's name, the user's own, and AI
    // suggestions kept only where they work for the column.
    let plan = test_data_plan(&st, &p.id, &main, "people").await.unwrap();
    let col = |n: &str| plan.columns.iter().find(|c| c.name == n).unwrap().clone();
    assert_eq!(col("age").pattern.as_deref(), Some("18..90"));
    assert!(col("id").pattern_hint.is_none() && col("team_id").pattern_hint.is_none(), "keys and foreign keys follow their own rule");
    assert!(col("email").pattern_hint.is_some());
    let mut patterned = spec.clone();
    patterned.rows = 30;
    patterned.patterns = [("email".to_string(), "%@gmail.com".to_string()), ("full_name".to_string(), "Mr. %".to_string())].into();
    let ask = st.engine.test_data_ai_ask(&p.id, &main, "people", &patterned, true, 10).await.unwrap().unwrap();
    assert_eq!(ask.columns.iter().find(|c| c.name == "email").unwrap().pattern.as_deref(), Some("%@gmail.com"));
    assert_eq!(ask.columns.iter().find(|c| c.name == "age").unwrap().pattern.as_deref(), Some("18..90"), "the default");
    let data = st.engine.generate_test_data(&p.id, &main, "people", &patterned).await.unwrap();
    let made = super::results::store_test_data(&st, &p.id, &main, "people", patterned.rows, data).unwrap();
    exec(&st, &p.id, "delete from people").await;
    let args = LoadResultArgs {
        target_connection_id: p.id.clone(),
        table: made.table.clone(),
        mode: Default::default(),
        key_columns: vec![],
        create_table: false,
        confirmed: false,
        every_row: None,
        empty_clears: None,
    };
    load_result(&st, &made.output.result_id, args, "pattern-load").await.unwrap();
    let rows = databrain_connector_core::query_text(
        &*s,
        "select count(*), sum(email like '%@gmail.com'), sum(full_name like 'Mr. %'), min(age), max(age) from people",
    )
    .await
    .unwrap();
    assert_eq!(rows[0][..3], [Some("30".into()), Some("30".into()), Some("30".into())], "{rows:?}");
    let (lo, hi): (i64, i64) = (rows[0][3].as_deref().unwrap().parse().unwrap(), rows[0][4].as_deref().unwrap().parse().unwrap());
    assert!(lo >= 18 && hi <= 90, "age {lo}..{hi}");
    let mut bad = spec.clone();
    bad.patterns = [("age".to_string(), "90..18".to_string())].into();
    let e = st.engine.generate_test_data(&p.id, &main, "people", &bad).await.err().unwrap();
    assert!(e.message.contains("Pattern for age (90..18)"), "{}", e.message);
    bad.patterns = [("id".to_string(), "1..5".to_string())].into();
    let e = st.engine.generate_test_data(&p.id, &main, "people", &bad).await.err().unwrap();
    assert!(e.message.contains("don't take a pattern"), "{}", e.message);
    bad.patterns = [("age".to_string(), "".to_string())].into();
    st.engine.generate_test_data(&p.id, &main, "people", &bad).await.unwrap();
    let kept = st
        .engine
        .test_data_valid_patterns(
            &p.id,
            &main,
            "people",
            [("age", "20..60"), ("email", "%@corp.vn"), ("id", "1..9"), ("age2", "1..2"), ("full_name", "1950..2000x{")]
                .into_iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
        )
        .await
        .unwrap();
    let mut kept: Vec<_> = kept.into_iter().collect();
    kept.sort();
    assert_eq!(kept, [("age".to_string(), "20..60".to_string()), ("email".to_string(), "%@corp.vn".to_string())]);

    // Refused before anything is sent: no AI provider, AI off for the
    // connection, or table structure not shared with the AI.
    let ai = databrain_ai::testdata::TestDataAi { provider_id: None, model: None, all_columns: false, rows: 50 };
    let e = generate_test_data(&st, &p.id, &main, "people", spec.clone(), Some(ai.clone()), None).await.unwrap_err();
    assert!(e.message.contains("add an AI provider"), "{}", e.message);
    let mut off = st.workspace.get_connection(&p.id).unwrap();
    off.ai_policy.share_metadata = false;
    save_profile_update(&st, off.clone());
    let e = generate_test_data(&st, &p.id, &main, "people", spec.clone(), Some(ai.clone()), None).await.unwrap_err();
    assert!(e.message.contains("Share schema metadata"), "{}", e.message);
    off.ai_policy.ai_enabled = false;
    save_profile_update(&st, off);
    let e = generate_test_data(&st, &p.id, &main, "people", spec.clone(), Some(ai), None).await.unwrap_err();
    assert!(e.message.contains("AI is disabled"), "{}", e.message);
}

/// Live Postgres (object versions): after a change only the changed and
/// new tables are fetched; untouched tables keep fresh columns.
#[ignore = "live: needs DATABRAIN_PG_HOST (cargo test -- --ignored)"]
#[tokio::test(flavor = "multi_thread")]
async fn explorer_incremental_live_postgres() {
    let host = std::env::var("DATABRAIN_PG_HOST").expect("live test: DATABRAIN_PG_HOST not set (run with --ignored)");
    let (st, _sink, _dir) = state();
    let cfg = ConnectionConfig {
        kind: ConnectorKind::Postgres,
        host: Some(host),
        port: std::env::var("DATABRAIN_PG_PORT").ok().and_then(|p| p.parse().ok()),
        database: Some("postgres".into()),
        file_path: None,
        auth: AuthMethod::Password { user: std::env::var("DATABRAIN_PG_USER").unwrap_or_else(|_| "postgres".into()) },
        ssl_mode: databrain_connector_core::SslMode::Disable,
        read_only: false,
        options: Default::default(),
        ssh: None,
    };
    let p = save_profile(&st, "pg", cfg, std::env::var("DATABRAIN_PG_PASSWORD").ok().as_deref());
    exec(&st, &p.id, "drop schema if exists inc_a cascade; drop schema if exists inc_b cascade").await;
    let mut ddl = String::from("create schema inc_a; create schema inc_b; create table inc_b.z (x int);");
    for i in 0..50 {
        ddl.push_str(&format!("create table inc_a.t{i} (id int primary key);"));
    }
    exec(&st, &p.id, &ddl).await;
    assert!(list_schemas(&st, &p.id).await.unwrap().iter().any(|s| s.name == "inc_a"));
    assert_eq!(list_objects(&st, &p.id, "inc_a").await.unwrap().len(), 50);
    list_objects(&st, &p.id, "inc_b").await.unwrap();
    describe(&st, &p.id, "inc_a", "t1").await.unwrap();
    describe(&st, &p.id, "inc_a", "t2").await.unwrap();

    let r = refresh_schema(&st, &p.id, "inc_a").await.unwrap();
    assert_eq!(r.mode, RefreshMode::Unchanged);
    revalidate_explorer(&st, &p.id, &[], true).await.unwrap();

    exec(&st, &p.id, "alter table inc_a.t1 add column note text; drop table inc_a.t3; create table inc_a.t_new (y int); create function inc_a.f() returns int language sql as 'select 1'").await;
    let r = revalidate_explorer(&st, &p.id, &["inc_a".into()], true).await.unwrap();
    let a = r.refreshed.iter().find(|x| x.schema == "inc_a").expect("inc_a changed");
    assert_eq!((a.mode.clone(), a.added, a.changed, a.removed), (RefreshMode::Incremental, 2, 1, 1), "{a:?}");
    assert!(r.refreshed.iter().all(|x| x.schema != "inc_b"), "unchanged schema not read: {r:?}");
    let names: Vec<String> = cached_objects(&st, &p.id, "inc_a").unwrap().unwrap().objects.iter().map(|o| o.name.clone()).collect();
    assert!(names.contains(&"t_new".to_string()) && names.contains(&"f".to_string()) && !names.contains(&"t3".to_string()));
    assert_eq!(names.len(), 51);
    assert!(cached_columns(&st, &p.id, "inc_a", "t1").unwrap().unwrap().stale);
    assert!(!cached_columns(&st, &p.id, "inc_a", "t2").unwrap().unwrap().stale, "untouched table keeps fresh columns");
    assert_eq!(refresh_schema(&st, &p.id, "inc_a").await.unwrap().mode, RefreshMode::Unchanged);

    // Rows only (no definition changed): the estimate doubling moves the
    // fingerprint; one listing reads the new estimates, columns stay fresh.
    describe(&st, &p.id, "inc_b", "z").await.unwrap();
    flush_explorer_cache(&st).await;
    exec(&st, &p.id, "insert into inc_b.z select generate_series(1, 1000); analyze inc_b.z").await;
    let r = revalidate_explorer(&st, &p.id, &[], true).await.unwrap();
    let b = r.refreshed.iter().find(|x| x.schema == "inc_b").expect("inc_b's estimates moved");
    assert_eq!((b.mode.clone(), b.changed), (RefreshMode::Full, 0), "{b:?}");
    let z = cached_objects(&st, &p.id, "inc_b").unwrap().unwrap().objects.into_iter().find(|o| o.name == "z").unwrap();
    assert_eq!(z.row_estimate, Some(1000), "{z:?}");
    assert!(!cached_columns(&st, &p.id, "inc_b", "z").unwrap().unwrap().stale, "a row change isn't a definition change");
    exec(&st, &p.id, "drop schema inc_a cascade; drop schema inc_b cascade").await;
}

/// Lineage on SQLite: columns of uncached tables are described for `*`,
/// every query is checked with EXPLAIN (bad column = error, nothing runs),
/// parameters don't break parsing, offsets are UTF-16.
#[tokio::test]
async fn lineage_describes_and_checks_sqlite() {
    let (st, _sink, dir) = state();
    let cfg = ConnectionConfig {
        kind: ConnectorKind::Sqlite,
        host: None,
        port: None,
        database: None,
        file_path: Some(dir.path().join("l.db").to_string_lossy().into()),
        auth: AuthMethod::None,
        ssl_mode: Default::default(),
        read_only: false,
        options: Default::default(),
        ssh: None,
    };
    let p = save_profile(&st, "l", cfg, None);
    exec(&st, &p.id, "create table orders (id int, amount real, d text); insert into orders values (1, 2.5, '2026-09-09')").await;
    let sql = "-- é😀\nselect * from orders where d = :day;\nselect nope from orders;\ndelete from orders";
    let v = lineage(&st, Some(&p.id), ConnectorKind::Sqlite, sql, Default::default(), true).await.unwrap();
    assert_eq!(v.described, vec!["main.orders"], "uncached table described");
    let res = v.graph.nodes.iter().find(|n| n.name == "Result 1").unwrap();
    assert_eq!(res.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["id", "amount", "d"]);
    let st_: Vec<&str> = v.checks.iter().map(|c| c.status.as_str()).collect();
    assert_eq!(st_, vec!["ok", "error", "skipped"], "{:?}", v.checks);
    assert!(v.checks[1].message.as_deref().unwrap_or("").contains("nope"));
    // The DELETE was only checked as "not a query": the row is still there.
    let s = st.engine.session_for_tests(&p.id).await.unwrap();
    let rows = databrain_connector_core::query_text(&*s, "select count(*) from orders").await.unwrap();
    assert_eq!(rows[0][0].as_deref(), Some("1"));
    // UTF-16 range of statement 1 (after the comment line with 1 + 2 units).
    let r = v.graph.statements[0].range;
    let units: Vec<u16> = sql.encode_utf16().collect();
    assert_eq!(String::from_utf16(&units[r.start..r.end]).unwrap(), "-- é😀\nselect * from orders where d = :day");
    // A column added since: the schema's refresh marks the cached columns
    // stale, and the check reads the table again before tracing.
    exec(&st, &p.id, "alter table orders add column note text").await;
    let main = list_schemas(&st, &p.id).await.unwrap()[0].name.clone();
    refresh_schema(&st, &p.id, &main).await.unwrap();
    flush_explorer_cache(&st).await;
    assert!(cached_columns(&st, &p.id, &main, "orders").unwrap().unwrap().stale);
    let v = lineage(&st, Some(&p.id), ConnectorKind::Sqlite, "select * from orders", Default::default(), true).await.unwrap();
    assert_eq!(v.described, vec!["main.orders"], "stale table described again");
    let res = v
        .graph
        .nodes
        .iter()
        .find(|n| n.name.starts_with("Result"))
        .unwrap_or_else(|| panic!("{:?}", v.graph.nodes.iter().map(|n| &n.name).collect::<Vec<_>>()));
    assert_eq!(res.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["id", "amount", "d", "note"]);
    // Without the check: the cached (now fresh) columns, nothing described.
    let v = lineage(&st, Some(&p.id), ConnectorKind::Sqlite, "select * from orders", Default::default(), false).await.unwrap();
    assert!(v.described.is_empty());
    // A raw parameter value that adds a statement: what would be sent isn't
    // a read, so it isn't checked (EXPLAIN never sees it); a plain value is.
    let raw = |v: &str| {
        std::iter::once(("day".to_string(), databrain_connector_core::sql::ParamValue { value: v.into(), raw: true, typed: None }))
            .collect::<std::collections::HashMap<_, _>>()
    };
    let v = lineage(&st, Some(&p.id), ConnectorKind::Sqlite, "select * from orders where id = :day", raw("1; drop table orders"), true).await.unwrap();
    assert_eq!(v.checks[0].status, "skipped", "{:?}", v.checks);
    let v = lineage(&st, Some(&p.id), ConnectorKind::Sqlite, "select * from orders where id = :day", raw("1"), true).await.unwrap();
    assert_eq!(v.checks[0].status, "ok", "{:?}", v.checks);
    let s = st.engine.session_for_tests(&p.id).await.unwrap();
    assert_eq!(databrain_connector_core::query_text(&*s, "select count(*) from orders").await.unwrap()[0][0].as_deref(), Some("1"));
    // Offline / no connection: lineage still works, nothing checked.
    let v = lineage(&st, None, ConnectorKind::Sqlite, "select a from t", Default::default(), true).await.unwrap();
    assert_eq!(v.checks[0].status, "skipped");
    assert_eq!(v.graph.edges.len(), 1);
}

/// A bare name that several schemas have is the default schema's table
/// (SQLite: `main`), not the one with the shortest schema name.
#[tokio::test]
async fn lineage_reads_bare_names_from_the_default_schema() {
    let (st, _sink, dir) = state();
    let cfg = ConnectionConfig {
        kind: ConnectorKind::Sqlite,
        host: None,
        port: None,
        database: None,
        file_path: Some(dir.path().join("d.db").to_string_lossy().into()),
        auth: AuthMethod::None,
        ssl_mode: Default::default(),
        read_only: false,
        options: Default::default(),
        ssh: None,
    };
    let p = save_profile(&st, "d", cfg, None);
    let ws = st.engine.workspace();
    let col = |c: &str| databrain_connector_core::ColumnInfo {
        name: c.into(),
        data_type: "int".into(),
        nullable: true,
        is_primary_key: false,
        default: None,
        comment: None,
    };
    let table = |schema: &str| DbObject {
        schema: schema.into(),
        name: "orders".into(),
        kind: databrain_connector_core::ObjectKind::Table,
        comment: None,
        row_estimate: None,
    };
    for (schema, cols) in [("aa", ["x", "y"]), ("main", ["id", "amount"])] {
        ws.meta_put_schema(&p.id, schema, &[table(schema)]).unwrap();
        ws.meta_put_columns(&p.id, schema, "orders", &cols.map(col)).unwrap();
    }
    let v = lineage(&st, Some(&p.id), ConnectorKind::Sqlite, "select * from orders", Default::default(), false).await.unwrap();
    let res = v.graph.nodes.iter().find(|n| n.kind == databrain_lineage::NodeKind::Result).unwrap();
    assert_eq!(res.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["id", "amount"]);
    // Named with its schema: that one.
    let v = lineage(&st, Some(&p.id), ConnectorKind::Sqlite, "select * from aa.orders", Default::default(), false).await.unwrap();
    let res = v.graph.nodes.iter().find(|n| n.kind == databrain_lineage::NodeKind::Result).unwrap();
    assert_eq!(res.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["x", "y"]);
}

#[ignore = "live: needs DATABRAIN_PG_HOST (cargo test -- --ignored)"]
#[tokio::test(flavor = "multi_thread")]
async fn lineage_check_live_postgres_position() {
    let host = std::env::var("DATABRAIN_PG_HOST").expect("live test: DATABRAIN_PG_HOST not set (run with --ignored)");
    let (st, _sink, _dir) = state();
    let cfg = ConnectionConfig {
        kind: ConnectorKind::Postgres,
        host: Some(host),
        port: std::env::var("DATABRAIN_PG_PORT").ok().and_then(|p| p.parse().ok()),
        database: Some("postgres".into()),
        file_path: None,
        auth: AuthMethod::Password { user: std::env::var("DATABRAIN_PG_USER").unwrap_or_else(|_| "postgres".into()) },
        ssl_mode: databrain_connector_core::SslMode::Disable,
        read_only: false,
        options: Default::default(),
        ssh: None,
    };
    let p = save_profile(&st, "pg", cfg, std::env::var("DATABRAIN_PG_PASSWORD").ok().as_deref());
    exec(&st, &p.id, "drop table if exists lin_t; create table lin_t (id int, amount numeric)").await;
    let sql = "select 1;\nselect id, amout from lin_t";
    let v = lineage(&st, Some(&p.id), ConnectorKind::Postgres, sql, Default::default(), true).await.unwrap();
    assert_eq!(v.checks[0].status, "ok");
    assert_eq!(v.checks[1].status, "error");
    let pos = v.checks[1].position.expect("postgres gives a position");
    assert_eq!(&sql[pos..pos + 5], "amout", "{:?}", v.checks[1]);
    exec(&st, &p.id, "drop table lin_t").await;
}

/// A run the AI assistant starts runs the steps' own SQL in the DuckDB
/// sandbox, as its queries do; DataBrain's export (`COPY … TO`) still
/// writes its file. The same job run by hand reads files.
#[tokio::test]
async fn ai_job_runs_are_sandboxed() {
    let (st, _sink, dir) = state();
    let csv = dir.path().join("secret.csv");
    std::fs::write(&csv, "a\n1\n").unwrap();
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let job: databrain_workspace::Job = serde_json::from_value(serde_json::json!({
        "name": "Files",
        "nodes": [
            {"id": "s1", "name": "nums", "kind": "query", "sql": "select range as n from range(3)"},
            {"id": "s2", "name": "nums_file", "kind": "export", "export_format": "csv", "export_folder": out.to_string_lossy(), "export_file": "nums"},
            {"id": "s3", "name": "secret", "kind": "query", "sql": format!("select * from read_csv('{}')", csv.display())}
        ],
        "edges": [{"from": "s1", "to": "s2"}]
    }))
    .unwrap();
    let job = save_job(&st, job).unwrap();
    let ctx = st.job_ctx();
    let run = |trigger: &'static str| {
        let (ctx, id) = (ctx.clone(), job.id.clone());
        async move {
            let started = crate::jobs::start(&ctx, &id, trigger, None).unwrap();
            for _ in 0..1000 {
                let r = ctx.workspace.job_runs(&id, 5).unwrap().into_iter().find(|r| r.id == started.id).unwrap();
                if r.status != "running" && !ctx.jobs.is_running(&id) {
                    return r;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("run did not finish")
        }
    };
    let step = |r: &databrain_workspace::JobRun, name: &str| r.nodes.iter().find(|n| n.name == name).unwrap().summary.clone();

    let by_ai = run("ai").await;
    assert_eq!(step(&by_ai, "nums").status, "success", "{by_ai:?}");
    assert_eq!(step(&by_ai, "nums_file").status, "success", "DataBrain's own COPY still writes the export: {by_ai:?}");
    let secret = step(&by_ai, "secret");
    assert_eq!(secret.status, "error");
    assert!(secret.error.as_deref().is_some_and(|e| e.contains("sandbox")), "{secret:?}");
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1);

    let by_hand = run("manual").await;
    assert_eq!(by_hand.status, "success", "{by_hand:?}");
    assert_eq!(step(&by_hand, "secret").rows, Some(1));

    // SQL the AI wrote stays sandboxed whoever starts the run: on the
    // schedule, by hand, from the background runner.
    let mut ai_wrote = st.workspace.get_job(&job.id).unwrap();
    ai_wrote.nodes.iter_mut().find(|n| n.id == "s3").unwrap().ai_sql = true;
    st.workspace.save_job(ai_wrote).unwrap();
    for trigger in ["schedule", "manual", "background"] {
        let r = run(trigger).await;
        assert_eq!(step(&r, "nums").status, "success", "{trigger}: the user's step runs as before: {r:?}");
        let secret = step(&r, "secret");
        assert!(secret.status == "error" && secret.error.as_deref().is_some_and(|e| e.contains("sandbox")), "{trigger}: {secret:?}");
    }
    // A user save keeps the mark while the SQL is as the AI left it, and
    // can't set it on a step of its own.
    let mut edited: databrain_workspace::Job = st.workspace.get_job(&job.id).unwrap();
    edited.nodes.iter_mut().find(|n| n.id == "s1").unwrap().ai_sql = true;
    let saved = save_job(&st, edited).unwrap();
    assert!(saved.nodes.iter().find(|n| n.id == "s3").unwrap().ai_sql, "unchanged: still the AI's");
    assert!(!saved.nodes.iter().find(|n| n.id == "s1").unwrap().ai_sql, "a user save can't mark a step as the AI's");
    // "Trust this SQL": the user clears the mark on purpose.
    let mut trusted = saved.clone();
    trusted.nodes.iter_mut().find(|n| n.id == "s3").unwrap().ai_sql = false;
    let after = save_job(&st, trusted).unwrap();
    assert!(!after.nodes.iter().find(|n| n.id == "s3").unwrap().ai_sql);
    let saved = st.workspace.save_job(saved.clone()).unwrap();
    // The user changes the SQL: the step is theirs, and reads files again.
    let mut edited = saved;
    edited.nodes.iter_mut().find(|n| n.id == "s3").unwrap().sql = format!("select a from read_csv('{}')", csv.display());
    let saved = save_job(&st, edited).unwrap();
    assert!(!saved.nodes.iter().find(|n| n.id == "s3").unwrap().ai_sql);
    let by_hand = run("schedule").await;
    assert_eq!(step(&by_hand, "secret").rows, Some(1), "{by_hand:?}");
}

/// The editor's saves are based on the version it loaded: one made on an
/// older version (the assistant changed the job since) is refused, so SQL
/// the assistant wrote before can't come back as the user's; a save on the
/// current version goes through. A copy of the assistant's step
/// ("Duplicate") stays the assistant's; a new step of the user's is theirs.
/// A user's save judges the assistant's mark by its SQL and connections
/// only: pointing the assistant's load at another table, mode or keys keeps
/// it the assistant's (so its SQL stays under the AI rules).
#[test]
fn a_users_new_target_keeps_the_assistants_load_the_assistants() {
    let (st, _sink, _dir) = state();
    let job: databrain_workspace::Job = serde_json::from_value(serde_json::json!({
        "name": "Targets",
        "nodes": [
            {"id": "l", "name": "ai_load", "kind": "load", "sql": "select 1 as id", "target_connection_id": "pg", "target_table": "t", "ai_sql": true}
        ]
    }))
    .unwrap();
    let opened = st.workspace.save_job(job).unwrap();
    let mut edit = opened.clone();
    let n = edit.nodes.iter_mut().find(|n| n.id == "l").unwrap();
    n.target_table = Some("other".into());
    n.load_mode = databrain_workspace::LoadMode::Replace;
    n.key_columns = vec!["id".into()];
    let saved = save_job(&st, edit).unwrap();
    assert!(saved.nodes[0].ai_sql, "still the assistant's SQL");
    // Its SQL changed by the user: the user's.
    let mut edit = saved.clone();
    edit.nodes[0].sql = "select 2 as id".into();
    assert!(!save_job(&st, edit).unwrap().nodes[0].ai_sql);
}

#[test]
fn job_saves_follow_the_version_and_copies_keep_the_ai_mark() {
    let (st, _sink, _dir) = state();
    let job: databrain_workspace::Job = serde_json::from_value(serde_json::json!({
        "name": "Versions",
        "nodes": [
            {"id": "u", "name": "users_step", "kind": "query", "sql": "select 1 as x"},
            {"id": "a", "name": "ai_step", "kind": "query", "sql": "select 2 as y", "ai_sql": true}
        ]
    }))
    .unwrap();
    // As the assistant's tools save it (through the workspace).
    let opened = st.workspace.save_job(job).unwrap();
    assert!(opened.nodes.iter().find(|n| n.id == "a").unwrap().ai_sql);

    // The assistant changes its step while the editor has the job open.
    let mut by_ai = opened.clone();
    by_ai.nodes.iter_mut().find(|n| n.id == "a").unwrap().sql = "select 3 as y".into();
    let current = st.workspace.save_job(by_ai).unwrap();
    assert!(current.updated_at > opened.updated_at);

    // Refused: the editor's version (the step's older SQL, still marked as
    // the AI's) would come back as the user's.
    let mut stale = opened.clone();
    stale.nodes.iter_mut().find(|n| n.id == "u").unwrap().x = 300.0;
    let e = save_job(&st, stale).unwrap_err();
    assert_eq!(e.kind, "conflict", "{e:?}");
    let kept = st.workspace.get_job(&opened.id).unwrap();
    assert_eq!(kept.nodes.iter().find(|n| n.id == "a").unwrap().sql, "select 3 as y");
    assert!(kept.nodes.iter().find(|n| n.id == "a").unwrap().ai_sql);

    // Allowed: the same edit on the current version.
    let mut fresh = current.clone();
    fresh.nodes.iter_mut().find(|n| n.id == "u").unwrap().x = 300.0;
    let saved = save_job(&st, fresh).unwrap();
    assert_eq!(saved.nodes.iter().find(|n| n.id == "u").unwrap().x, 300.0);
    assert!(saved.nodes.iter().find(|n| n.id == "a").unwrap().ai_sql, "still the AI's");
    assert!(saved.updated_at > current.updated_at);

    // Duplicate: a copy of the AI's step (new id, same SQL) stays the AI's;
    // a new step of the user's can't take the mark.
    let mut dup = saved.clone();
    let mut copy = dup.nodes.iter().find(|n| n.id == "a").unwrap().clone();
    copy.id = "a_copy".into();
    copy.name = "ai_step_2".into();
    let mut mine = dup.nodes.iter().find(|n| n.id == "u").unwrap().clone();
    mine.id = "u_new".into();
    mine.name = "users_step_2".into();
    mine.sql = "select 4 as z".into();
    mine.ai_sql = true;
    dup.nodes.push(copy);
    dup.nodes.push(mine);
    let saved = save_job(&st, dup).unwrap();
    assert!(saved.nodes.iter().find(|n| n.id == "a_copy").unwrap().ai_sql, "a copy of the AI's SQL is the AI's");
    assert!(!saved.nodes.iter().find(|n| n.id == "u_new").unwrap().ai_sql, "a user save can't mark the user's SQL as the AI's");

    // A copy whose SQL the user then changed is theirs.
    let mut edited = saved.clone();
    edited.nodes.iter_mut().find(|n| n.id == "a_copy").unwrap().sql = "select 5 as y".into();
    let saved = save_job(&st, edited).unwrap();
    assert!(!saved.nodes.iter().find(|n| n.id == "a_copy").unwrap().ai_sql);
}

/// An editor's save of a job deleted since it was opened (by the assistant,
/// another window or process) is refused, not created again; a new job
/// (no id) is created.
#[test]
fn a_deleted_jobs_save_doesnt_bring_it_back() {
    let (st, _sink, _dir) = state();
    let job: databrain_workspace::Job = serde_json::from_value(serde_json::json!({
        "name": "Gone",
        "nodes": [{"id": "s", "name": "gone_step", "kind": "query", "sql": "select 1 as x"}]
    }))
    .unwrap();
    let opened = save_job(&st, job.clone()).unwrap();
    assert!(!opened.id.is_empty(), "a job without an id is created");

    // Deleted while its tab still had a save to make.
    delete_job(&st, &opened.id).unwrap();
    let mut edit = opened.clone();
    edit.nodes[0].x = 120.0;
    let e = save_job(&st, edit).unwrap_err();
    assert_eq!(e.kind, "not_found", "{e:?}");
    assert!(e.message.contains("deleted"), "{e:?}");
    assert!(st.workspace.get_job(&opened.id).is_err(), "not created again");
    assert!(st.workspace.list_jobs().unwrap().iter().all(|j| j.name != "Gone"));
    // The step's output name is free again.
    let again = save_job(&st, job).unwrap();
    assert_ne!(again.id, opened.id);
}

/// Tests that set the Oracle driver's process-wide folder and manifest.
#[cfg(feature = "oracle")]
static ORACLE_GLOBALS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The saved Instant Client folder is checked at launch like the thin
/// driver's helper: a folder saved before manifests were kept is hashed
/// once, then its libraries must stay the same to be loaded.
#[cfg(feature = "oracle")]
#[tokio::test]
async fn oracle_client_folder_is_checked_at_launch() {
    use databrain_connector_oracle::client;
    let _g = ORACLE_GLOBALS.lock().await;
    let (st, _sink, dir) = state();
    let ic = dir.path().join("instantclient_23_26");
    std::fs::create_dir_all(&ic).unwrap();
    std::fs::write(ic.join(client::library_name()), b"oci").unwrap();
    let d = ic.to_string_lossy().into_owned();
    st.workspace.set_setting(ORACLE_CLIENT_SETTING, &serde_json::json!(d)).unwrap();

    apply_oracle_client_setting(&st);
    let mut saved = None;
    for _ in 0..500 {
        saved = st.workspace.get_setting(ORACLE_CLIENT_MANIFEST_SETTING).unwrap();
        if saved.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let saved = saved.expect("hashed in the background");
    assert_eq!(saved["dir"], d.as_str());
    assert_eq!(saved["files"][client::library_name()].as_str().map(str::len), Some(64));
    assert_eq!(client::default_dir().as_deref(), Some(d.as_str()));

    // Next launch: the saved manifest is used; a changed library is refused.
    std::fs::write(ic.join(client::library_name()), b"replaced").unwrap();
    apply_oracle_client_setting(&st);
    match client::init_client(None, &[]) {
        Err(client::InitError::Changed(e)) => assert!(e.contains(client::library_name()), "{e}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(st.workspace.get_setting(ORACLE_CLIENT_MANIFEST_SETTING).unwrap(), Some(saved), "not re-hashed over");
    client::set_trusted(None);
    client::set_default_dir(None);
}

/// The MCP server outlives changes made in the app: the Instant Client
/// folder installed or chosen there after it started is used on its next
/// connect, checked against the app's saved manifest, or hashed in memory
/// when the app saved none (never written over the app's). A folder changed
/// since it was hashed is refused; with nothing saved, nothing is loaded.
#[cfg(feature = "oracle")]
#[tokio::test]
async fn the_mcp_server_follows_the_instant_client_folder_saved_by_the_app() {
    use databrain_connector_oracle::client;
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            client::set_reload(None);
            client::set_trusted(None);
            client::set_default_dir(None);
        }
    }
    let _g = ORACLE_GLOBALS.lock().await;
    let _reset = Reset;
    if client::loaded() {
        return; // a real Instant Client is loaded: nothing is tried again
    }
    let (st, _sink, dir) = state();
    follow_oracle_client_setting(&st.workspace);
    match client::init_client(None, &[]) {
        Err(client::InitError::Load(e)) => assert!(e.contains("choose its folder or install it"), "{e}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(client::default_dir(), None);

    // The app installs Instant Client meanwhile, its hash saved.
    let ic = dir.path().join("instantclient_23_26");
    std::fs::create_dir_all(&ic).unwrap();
    std::fs::write(ic.join(client::library_name()), b"oci").unwrap();
    let d = ic.to_string_lossy().into_owned();
    trust_oracle_client(&st.workspace, &d).unwrap();
    st.workspace.set_setting(ORACLE_CLIENT_SETTING, &serde_json::json!(d)).unwrap();
    let saved = st.workspace.get_setting(ORACLE_CLIENT_MANIFEST_SETTING).unwrap();
    client::set_trusted(None);
    match client::init_client(None, &[]) {
        Err(client::InitError::Broken(e)) => assert!(e.contains(&d), "tried from the saved folder: {e}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(client::default_dir().as_deref(), Some(d.as_str()), "read before the load");

    // Its libraries changed since the app hashed them: refused before anything loads.
    std::fs::write(ic.join(client::library_name()), b"replaced").unwrap();
    match client::init_client(None, &[]) {
        Err(client::InitError::Changed(e)) => assert!(e.contains(client::library_name()), "{e}"),
        other => panic!("{other:?}"),
    }

    // A folder the app saved without a hash: hashed here, in memory only.
    let other = dir.path().join("instantclient_19_8");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join(client::library_name()), b"oci 19").unwrap();
    let o = other.to_string_lossy().into_owned();
    st.workspace.set_setting(ORACLE_CLIENT_SETTING, &serde_json::json!(o)).unwrap();
    assert!(matches!(client::init_client(None, &[]), Err(client::InitError::Broken(e)) if e.contains(&o)));
    assert_eq!(st.workspace.get_setting(ORACLE_CLIENT_MANIFEST_SETTING).unwrap(), saved, "the app's saved hash is kept");

    // The folder removed in the app: back to nothing chosen.
    st.workspace.set_setting(ORACLE_CLIENT_SETTING, &serde_json::json!("")).unwrap();
    assert!(matches!(client::init_client(None, &[]), Err(client::InitError::Load(e)) if e.contains("choose its folder")));
    assert_eq!(client::default_dir(), None);
}

/// `dbr` and the job runner (`headless_state`) and the MCP server set up
/// their drivers from the settings saved in the app, as the app does
/// (`setup_drivers`): the results' memory budget chosen, and the Instant
/// Client folder (read at start, or followed before each load).
#[cfg(feature = "oracle")]
#[tokio::test]
async fn every_process_sets_up_drivers_from_the_saved_settings() {
    use databrain_connector_oracle::client;
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            client::set_reload(None);
            client::set_trusted(None);
            client::set_default_dir(None);
        }
    }
    let _g = ORACLE_GLOBALS.lock().await;
    let _reset = Reset;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workspace.db");
    let ic = dir.path().join("instantclient_23_26");
    std::fs::create_dir_all(&ic).unwrap();
    std::fs::write(ic.join(client::library_name()), b"oci").unwrap();
    let d = ic.to_string_lossy().into_owned();
    {
        // Saved in the app.
        let ws = Workspace::open(&path).unwrap();
        ws.set_setting(RESULTS_MEMORY_SETTING, &serde_json::json!(300)).unwrap();
        trust_oracle_client(&ws, &d).unwrap();
        ws.set_setting(ORACLE_CLIENT_SETTING, &serde_json::json!(d)).unwrap();
        client::set_trusted(None);
    }

    let st = crate::background::headless_state(dir.path()).unwrap();
    assert_eq!(st.engine.outputs().budget(), 300 << 20, "dbr and the job runner: the chosen results memory");
    assert_eq!(client::default_dir().as_deref(), Some(d.as_str()), "dbr and the job runner: the Instant Client folder");
    remove_spill_folders(&st.engine);
    client::set_default_dir(None);

    let (engine, _hub) = crate::cli::mcp::engine(&path, Arc::new(Workspace::open(&path).unwrap()));
    assert_eq!(engine.outputs().budget(), 300 << 20, "MCP: the chosen results memory");
    if !client::loaded() {
        // Read before the load, from the setting.
        assert_eq!(client::default_dir(), None);
        assert!(matches!(client::init_client(None, &[]), Err(client::InitError::Broken(e)) if e.contains(&d)));
        assert_eq!(client::default_dir().as_deref(), Some(d.as_str()), "MCP: the Instant Client folder followed");
    }
    remove_spill_folders(&engine);
}

/// A password in a MongoDB/Neo4j connection string goes to the secret store
/// on save, and ones kept in workspace.db before are moved at launch.
#[test]
fn uri_passwords_go_to_the_secret_store() {
    use secrecy::ExposeSecret;
    let (st, _sink, _dir) = state();
    let profile = |name: &str, uri: &str| {
        let mut config = ConnectionConfig::new(ConnectorKind::Mongodb, AuthMethod::None);
        config.options.insert(crate::conn_io::URI_OPTION.into(), uri.into());
        ConnectionProfile {
            id: String::new(),
            name: name.into(),
            config,
            color: None,
            env: EnvTag::Dev,
            folder_id: None,
            has_secret: false,
            ai_policy: Default::default(),
            created_at: 0,
            updated_at: 0,
        }
    };
    let args = |p: ConnectionProfile, secret: Option<&str>| SaveConnectionArgs {
        profile: p,
        secret: secret.map(Into::into),
        clear_secret: false,
        extra_secrets: Default::default(),
    };
    let stored = |id: &str| st.secrets.get(&SecretRef::for_connection(id)).unwrap().map(|s| s.expose_secret().to_string());

    let saved = save_connection(&st, args(profile("m", "mongodb://ann:p%40ss@h/db"), None)).unwrap();
    let kept = st.workspace.get_connection(&saved.id).unwrap();
    assert_eq!(kept.config.options[crate::conn_io::URI_OPTION], "mongodb://h/db");
    assert_eq!(kept.config.auth, AuthMethod::Password { user: "ann".into() });
    assert!(kept.has_secret);
    assert_eq!(stored(&saved.id).as_deref(), Some("p@ss"));
    // A password with `/`, `?` or `#` not percent-encoded: moved whole, not kept as `***`.
    for (n, (uri, pw)) in [("mongodb://ann:pa/ss@h/db", "pa/ss"), ("mongodb://ann:pa?s#s@h/db?w=1", "pa?s#s")].into_iter().enumerate() {
        let saved = save_connection(&st, args(profile(&format!("d{n}"), uri), None)).unwrap();
        let kept = st.workspace.get_connection(&saved.id).unwrap();
        let left = &kept.config.options[crate::conn_io::URI_OPTION];
        assert!(!left.contains("***") && !left.contains(pw), "{uri}: {left}");
        assert_eq!(stored(&saved.id).as_deref(), Some(pw), "{uri}");
        assert_eq!(kept.config.auth, AuthMethod::Password { user: "ann".into() });
    }
    // A password typed in its field wins over the one in the string, and so does one already stored.
    let typed = save_connection(&st, args(profile("t", "mongodb://ann:in-uri@h/db"), Some("typed"))).unwrap();
    assert_eq!(stored(&typed.id).as_deref(), Some("typed"));
    let mut again = kept.clone();
    again.config.options.insert(crate::conn_io::URI_OPTION.into(), "mongodb://ann:other@h/db".into());
    save_connection(&st, args(again, None)).unwrap();
    assert_eq!(stored(&saved.id).as_deref(), Some("p@ss"));
    assert_eq!(st.workspace.get_connection(&saved.id).unwrap().config.options[crate::conn_io::URI_OPTION], "mongodb://h/db", "still not kept in the string");

    // Saved by an older version, password in the string: moved at launch, once.
    let old = st.workspace.save_connection(profile("old", "mongodb://bob:legacy@h/db")).unwrap();
    assert_eq!(st.move_uri_passwords(), 1);
    let moved = st.workspace.get_connection(&old.id).unwrap();
    assert_eq!(moved.config.options[crate::conn_io::URI_OPTION], "mongodb://h/db");
    assert!(moved.has_secret);
    assert_eq!(stored(&old.id).as_deref(), Some("legacy"));
    assert_eq!(st.move_uri_passwords(), 0);
}

/// MCP over a pipe with two shared SQLite connections: one runs reads on its
/// own, the other asks. The client declares elicitation: the question goes
/// to it and its answer decides; a plain read on the first connection never
/// waits. Every exchange is bounded, so a hang fails the test.
#[tokio::test(flavor = "multi_thread")]
async fn mcp_two_connections_ask_through_elicitation() {
    use databrain_ai::mcp::McpServer;
    use databrain_workspace::RunQueryPolicy;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (st, _sink, dir) = state();
    let cfg = |file: &str| ConnectionConfig {
        kind: ConnectorKind::Sqlite,
        host: None,
        port: None,
        database: None,
        file_path: Some(dir.path().join(file).to_string_lossy().into()),
        auth: AuthMethod::None,
        ssl_mode: Default::default(),
        read_only: false,
        options: Default::default(),
        ssh: None,
    };
    let mut a = save_profile(&st, "alpha", cfg("a.db"), None);
    a.ai_policy.mcp_enabled = true;
    a.ai_policy.run_query = RunQueryPolicy::AutoRead;
    save_profile_update(&st, a);
    let mut b = save_profile(&st, "beta", cfg("b.db"), None);
    b.ai_policy.mcp_enabled = true;
    save_profile_update(&st, b);

    let server = Arc::new(McpServer::new(st.engine.clone(), st.hub.clone()));
    let (client_rx, server_tx) = tokio::io::duplex(1 << 16);
    let (server_rx, mut client_tx) = tokio::io::duplex(1 << 16);
    let srv = tokio::spawn(async move { server.serve(BufReader::new(server_rx), server_tx).await });
    let mut lines = BufReader::new(client_rx).lines();
    async fn next(lines: &mut tokio::io::Lines<BufReader<tokio::io::DuplexStream>>) -> serde_json::Value {
        let l = tokio::time::timeout(Duration::from_secs(10), lines.next_line()).await.expect("server answered in time").unwrap().expect("server still open");
        serde_json::from_str::<serde_json::Value>(&l).unwrap()
    }
    async fn write(w: &mut tokio::io::DuplexStream, v: serde_json::Value) {
        w.write_all(format!("{v}\n").as_bytes()).await.unwrap();
    }
    let call = |name: &str, conn: &str, sql: &str, id: u64| serde_json::json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": {"connection": conn, "sql": sql, "purpose": "test"}}});
    write(&mut client_tx, serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {"elicitation": {}}, "clientInfo": {"name": "t", "version": "0"}}})).await;
    let init = next(&mut lines).await;
    assert_eq!(init["id"], 1, "{init}");
    write(&mut client_tx, serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;

    // Auto-read connection: answers without asking anyone.
    write(&mut client_tx, call("run_query", "alpha", "select 1 as x", 2)).await;
    let r = next(&mut lines).await;
    assert_eq!(r["id"], 2, "{r}");
    assert_eq!(r["result"]["isError"], false, "{r}");

    // Asking connection: the question reaches the client; accept runs it.
    write(&mut client_tx, call("run_query", "beta", "select 2 as y", 3)).await;
    let q = next(&mut lines).await;
    assert_eq!(q["method"], "elicitation/create", "{q}");
    assert!(q["params"]["message"].as_str().unwrap().contains("select 2 as y"), "{q}");
    let qid = q["id"].clone();
    write(&mut client_tx, serde_json::json!({"jsonrpc": "2.0", "id": qid, "result": {"action": "accept", "content": {"approve": true}}})).await;
    let r = next(&mut lines).await;
    assert_eq!(r["id"], 3, "{r}");
    assert_eq!(r["result"]["isError"], false, "{r}");

    // Decline: refused, not hung.
    write(&mut client_tx, call("run_query", "beta", "select 3", 4)).await;
    let q = next(&mut lines).await;
    assert_eq!(q["method"], "elicitation/create", "{q}");
    let qid = q["id"].clone();
    write(&mut client_tx, serde_json::json!({"jsonrpc": "2.0", "id": qid, "result": {"action": "decline"}})).await;
    let r = next(&mut lines).await;
    assert_eq!(r["id"], 4, "{r}");
    assert_eq!(r["result"]["isError"], true, "{r}");
    assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("declined"), "{r}");

    // While one question waits, the other connection still answers.
    write(&mut client_tx, call("run_query", "beta", "select 4", 5)).await;
    let q = next(&mut lines).await;
    assert_eq!(q["method"], "elicitation/create", "{q}");
    write(&mut client_tx, call("run_query", "alpha", "select 5", 6)).await;
    let r = next(&mut lines).await;
    assert_eq!(r["id"], 6, "answered while beta's question waits: {r}");
    write(&mut client_tx, serde_json::json!({"jsonrpc": "2.0", "id": q["id"].clone(), "result": {"action": "cancel"}})).await;
    let r = next(&mut lines).await;
    assert_eq!((r["id"].as_u64(), r["result"]["isError"].as_bool()), (Some(5), Some(true)), "{r}");

    drop(client_tx);
    tokio::time::timeout(Duration::from_secs(10), srv).await.expect("server stops at EOF").unwrap().unwrap();
}

/// A combined query over MCP (phase 4 §3), one part on a connection that
/// accepts the client's approval and one on a connection that doesn't: the
/// question goes to the client once, for the whole statement, naming each
/// part's connection; accepted, the join comes back; declined, nothing
/// runs. A client without elicitation is told which connection would have
/// to accept its approval (not the one that does).
#[tokio::test(flavor = "multi_thread")]
async fn mcp_combined_query_is_asked_once_through_the_client() {
    use databrain_ai::mcp::McpServer;
    use databrain_workspace::RunQueryPolicy;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (st, _sink, dir) = state();
    let cfg = |file: &str| ConnectionConfig {
        kind: ConnectorKind::Sqlite,
        host: None,
        port: None,
        database: None,
        file_path: Some(dir.path().join(file).to_string_lossy().into()),
        auth: AuthMethod::None,
        ssl_mode: Default::default(),
        read_only: false,
        options: Default::default(),
        ssh: None,
    };
    let mut a = save_profile(&st, "alpha", cfg("a.db"), None);
    exec(&st, &a.id, "create table t(id int); insert into t values (1), (2)").await;
    a.ai_policy.mcp_enabled = true;
    a.ai_policy.run_query = RunQueryPolicy::AutoRead;
    a.ai_policy.share_result_rows = true;
    a.ai_policy.mcp_client_approves = true;
    save_profile_update(&st, a);
    let mut b = save_profile(&st, "beta", cfg("b.db"), None);
    exec(&st, &b.id, "create table u(id int, v text); insert into u values (2, 'two')").await;
    b.ai_policy.mcp_enabled = true;
    b.ai_policy.share_result_rows = true;
    save_profile_update(&st, b);
    let sql = "with a as (@alpha select id from t), b as (@beta select id, v from u) select b.v from a join b on a.id = b.id";

    let server = Arc::new(McpServer::new(st.engine.clone(), st.hub.clone()));
    // The client learns how to write one from the tool's description.
    let tools = server.handle(&serde_json::json!({"jsonrpc": "2.0", "id": 0, "method": "tools/list"})).await.unwrap();
    let run_query = tools["result"]["tools"].as_array().unwrap().iter().find(|t| t["name"] == "run_query").unwrap();
    assert!(run_query["description"].as_str().unwrap().contains("parts start with @\"Connection name\""), "{run_query}");
    // No way to ask (a client without elicitation): refused, with the guide.
    let r = server
        .handle(&serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "run_query", "arguments": {"connection": "alpha", "sql": sql}}}))
        .await
        .unwrap();
    let text = r["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(r["result"]["isError"], true, "{r}");
    assert!(text.contains("Run a query over several connections") && text.contains("the connection \"beta\" →"), "{text}");
    assert!(!text.contains("\"alpha\" →"), "{text}");

    let (client_rx, server_tx) = tokio::io::duplex(1 << 16);
    let (server_rx, mut client_tx) = tokio::io::duplex(1 << 16);
    let srv = tokio::spawn(async move { server.serve(BufReader::new(server_rx), server_tx).await });
    let mut lines = BufReader::new(client_rx).lines();
    async fn next(lines: &mut tokio::io::Lines<BufReader<tokio::io::DuplexStream>>) -> serde_json::Value {
        let l = tokio::time::timeout(Duration::from_secs(10), lines.next_line()).await.expect("server answered in time").unwrap().expect("server still open");
        serde_json::from_str::<serde_json::Value>(&l).unwrap()
    }
    async fn write(w: &mut tokio::io::DuplexStream, v: serde_json::Value) {
        w.write_all(format!("{v}\n").as_bytes()).await.unwrap();
    }
    let call = |id: u64| serde_json::json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "run_query", "arguments": {"connection": "alpha", "sql": sql, "purpose": "join"}}});
    write(&mut client_tx, serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {"elicitation": {}}, "clientInfo": {"name": "t", "version": "0"}}})).await;
    assert_eq!(next(&mut lines).await["id"], 1);

    // Declined: refused, nothing run.
    write(&mut client_tx, call(2)).await;
    let q = next(&mut lines).await;
    assert_eq!(q["method"], "elicitation/create", "{q}");
    write(&mut client_tx, serde_json::json!({"jsonrpc": "2.0", "id": q["id"].clone(), "result": {"action": "decline"}})).await;
    let r = next(&mut lines).await;
    assert_eq!((r["id"].as_u64(), r["result"]["isError"].as_bool()), (Some(2), Some(true)), "{r}");
    assert!(st.engine.outputs().list().is_empty(), "nothing ran");

    // Accepted: one question for the whole statement, naming each part's connection.
    write(&mut client_tx, call(3)).await;
    let q = next(&mut lines).await;
    assert_eq!(q["method"], "elicitation/create", "{q}");
    let message = q["params"]["message"].as_str().unwrap();
    assert!(
        message.contains("Parts: part a on \"alpha\" (dev), part b on \"beta\" (dev); each read whole. Purpose (from the agent): join")
            && message.contains("\n\nSQL (runs as written):\nwith a as (@id:"),
        "{message}"
    );
    write(&mut client_tx, serde_json::json!({"jsonrpc": "2.0", "id": q["id"].clone(), "result": {"action": "accept", "content": {"approve": true}}})).await;
    let r = next(&mut lines).await;
    assert_eq!((r["id"].as_u64(), r["result"]["isError"].as_bool()), (Some(3), Some(false)), "{r}");
    let text = r["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("returned 1 rows") && text.contains("two"), "{text}");

    // Another tool's SQL isn't said to run: saving a query only saves it.
    write(&mut client_tx, serde_json::json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "save_query", "arguments": {"connection": "beta", "name": "v", "sql": "select v from u"}}})).await;
    let q = next(&mut lines).await;
    assert_eq!(q["method"], "elicitation/create", "{q}");
    let message = q["params"]["message"].as_str().unwrap();
    assert!(message.contains("\n\nSQL:\nselect v from u") && !message.contains("runs as written"), "{message}");
    write(&mut client_tx, serde_json::json!({"jsonrpc": "2.0", "id": q["id"].clone(), "result": {"action": "decline"}})).await;
    assert_eq!(next(&mut lines).await["id"], 4);

    drop(client_tx);
    tokio::time::timeout(Duration::from_secs(10), srv).await.expect("server stops at EOF").unwrap().unwrap();
}

/// A client that declares elicitation but never answers (it doesn't show
/// prompts in its mode): the call ends with the wait's message instead of
/// hanging, the client was told it was waiting (progress), and the next
/// question is refused at once.
#[tokio::test(flavor = "multi_thread")]
async fn mcp_unanswered_question_ends_the_call_and_is_not_asked_again() {
    use databrain_ai::mcp::McpServer;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    // Process-wide; the other MCP test answers at once, so a short wait is fine for it too.
    databrain_ai::mcp::set_elicit_secs(5);
    let (st, _sink, dir) = state();
    let cfg = ConnectionConfig {
        kind: ConnectorKind::Sqlite,
        host: None,
        port: None,
        database: None,
        file_path: Some(dir.path().join("q.db").to_string_lossy().into()),
        auth: AuthMethod::None,
        ssl_mode: Default::default(),
        read_only: false,
        options: Default::default(),
        ssh: None,
    };
    let mut p = save_profile(&st, "quiet", cfg, None);
    p.ai_policy.mcp_enabled = true;
    save_profile_update(&st, p);
    let server = Arc::new(McpServer::new(st.engine.clone(), st.hub.clone()));
    let (client_rx, server_tx) = tokio::io::duplex(1 << 16);
    let (server_rx, mut client_tx) = tokio::io::duplex(1 << 16);
    let srv = tokio::spawn(async move { server.serve(BufReader::new(server_rx), server_tx).await });
    let mut lines = BufReader::new(client_rx).lines();
    async fn next(lines: &mut tokio::io::Lines<BufReader<tokio::io::DuplexStream>>) -> serde_json::Value {
        let l = tokio::time::timeout(Duration::from_secs(20), lines.next_line()).await.expect("server answered in time").unwrap().expect("server still open");
        serde_json::from_str::<serde_json::Value>(&l).unwrap()
    }
    async fn write(w: &mut tokio::io::DuplexStream, v: serde_json::Value) {
        w.write_all(format!("{v}\n").as_bytes()).await.unwrap();
    }
    write(&mut client_tx, serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {"elicitation": {}}, "clientInfo": {"name": "t", "version": "0"}}})).await;
    assert_eq!(next(&mut lines).await["id"], 1);
    let call = |id: u64| serde_json::json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"_meta": {"progressToken": "p1"}, "name": "run_query", "arguments": {"connection": "quiet", "sql": "select 1", "purpose": "t"}}});
    let started = std::time::Instant::now();
    write(&mut client_tx, call(2)).await;
    let progress = next(&mut lines).await;
    assert_eq!(progress["method"], "notifications/progress", "{progress}");
    assert_eq!(progress["params"]["progressToken"], "p1");
    assert!(progress["params"]["message"].as_str().unwrap().contains("Waiting"), "{progress}");
    let ask = next(&mut lines).await;
    assert_eq!(ask["method"], "elicitation/create", "{ask}");
    // Nobody answers.
    let r = next(&mut lines).await;
    assert_eq!(r["id"], 2, "{r}");
    assert_eq!(r["result"]["isError"], true, "{r}");
    let text = r["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("didn't answer") && text.contains("Accept the MCP client's approval") && text.contains("Edit connection"), "{text}");
    assert!(!text.contains("declined"), "{text}");
    let waited = started.elapsed();
    assert!(waited >= Duration::from_secs(5) && waited < Duration::from_secs(15), "{waited:?}");
    // Asked again: refused at once, no new question.
    let started = std::time::Instant::now();
    write(&mut client_tx, call(3)).await;
    let r = next(&mut lines).await;
    assert_eq!(r["id"], 3, "refused without asking: {r}");
    assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("didn't answer"), "{r}");
    assert!(started.elapsed() < Duration::from_secs(2));
    // The late answer to the first question is ignored.
    write(&mut client_tx, serde_json::json!({"jsonrpc": "2.0", "id": ask["id"].clone(), "result": {"action": "accept", "content": {"approve": true}}})).await;
    write(&mut client_tx, serde_json::json!({"jsonrpc": "2.0", "id": 4, "method": "ping"})).await;
    assert_eq!(next(&mut lines).await["id"], 4);
    drop(client_tx);
    tokio::time::timeout(Duration::from_secs(10), srv).await.expect("server stops at EOF").unwrap().unwrap();
    let audit = st.workspace.list_audit(50).unwrap();
    // One "no answer"; nothing approved. (Each refused call is also audited as blocked by the tool wrapper.)
    assert_eq!(
        audit.iter().filter(|a| a.tool == "run_query" && a.decision == "denied").map(|a| a.summary.as_deref()).collect::<Vec<_>>(),
        vec![Some("no answer")],
        "{audit:?}"
    );
    assert!(audit.iter().all(|a| a.decision != "approved"), "{audit:?}");
}

/// A server that accepts the socket and never answers: opening a session
/// (explorer, a tab) fails within the connect time limit with a message,
/// as "Test connection" does, instead of waiting for ever.
#[tokio::test(flavor = "multi_thread")]
async fn silent_server_fails_within_the_connect_limit() {
    let (st, _sink, _dir) = state();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((s, _)) = listener.accept().await {
            held.push(s);
        }
    });
    st.workspace.set_setting("connect_timeout_secs", &serde_json::json!(3)).unwrap();
    let cfg = ConnectionConfig {
        kind: ConnectorKind::Postgres,
        host: Some("127.0.0.1".into()),
        port: Some(port),
        database: Some("db".into()),
        file_path: None,
        auth: AuthMethod::Password { user: "u".into() },
        ssl_mode: Default::default(),
        read_only: false,
        options: Default::default(),
        ssh: None,
    };
    let p = save_profile(&st, "silent", cfg, Some("pw"));
    let started = std::time::Instant::now();
    let e = list_schemas(&st, &p.id).await.unwrap_err();
    assert!(e.message.contains("No connection to \"silent\" after 3 s"), "{}", e.message);
    assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());
    assert!(st.engine.connected_ids().is_empty());
}

/// The client cancels a tool call (`notifications/cancelled`) while
/// DataBrain's question waits: the call ends at once with no response
/// (the client ignores one), and the server keeps serving.
#[tokio::test(flavor = "multi_thread")]
async fn mcp_cancelled_call_stops_waiting() {
    use databrain_ai::mcp::McpServer;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (st, _sink, dir) = state();
    let cfg = ConnectionConfig {
        kind: ConnectorKind::Sqlite,
        host: None,
        port: None,
        database: None,
        file_path: Some(dir.path().join("c.db").to_string_lossy().into()),
        auth: AuthMethod::None,
        ssl_mode: Default::default(),
        read_only: false,
        options: Default::default(),
        ssh: None,
    };
    let mut p = save_profile(&st, "asks", cfg, None);
    p.ai_policy.mcp_enabled = true;
    save_profile_update(&st, p);
    let server = Arc::new(McpServer::new(st.engine.clone(), st.hub.clone()));
    let (client_rx, server_tx) = tokio::io::duplex(1 << 16);
    let (server_rx, mut client_tx) = tokio::io::duplex(1 << 16);
    let srv = tokio::spawn(async move { server.serve(BufReader::new(server_rx), server_tx).await });
    let mut lines = BufReader::new(client_rx).lines();
    async fn next(lines: &mut tokio::io::Lines<BufReader<tokio::io::DuplexStream>>) -> serde_json::Value {
        let l = tokio::time::timeout(Duration::from_secs(10), lines.next_line()).await.expect("server answered in time").unwrap().expect("server still open");
        serde_json::from_str::<serde_json::Value>(&l).unwrap()
    }
    async fn write(w: &mut tokio::io::DuplexStream, v: serde_json::Value) {
        w.write_all(format!("{v}\n").as_bytes()).await.unwrap();
    }
    write(&mut client_tx, serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {"elicitation": {}}, "clientInfo": {"name": "t", "version": "0"}}})).await;
    assert_eq!(next(&mut lines).await["id"], 1);
    write(&mut client_tx, serde_json::json!({"jsonrpc": "2.0", "id": "call-2", "method": "tools/call", "params": {"name": "run_query", "arguments": {"connection": "asks", "sql": "select 1", "purpose": "t"}}})).await;
    let ask = next(&mut lines).await;
    assert_eq!(ask["method"], "elicitation/create", "{ask}");
    write(
        &mut client_tx,
        serde_json::json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": "call-2", "reason": "user stopped"}}),
    )
    .await;
    // The next line is the ping's answer: the cancelled call sent nothing.
    write(&mut client_tx, serde_json::json!({"jsonrpc": "2.0", "id": 3, "method": "ping"})).await;
    let r = next(&mut lines).await;
    assert_eq!(r["id"], 3, "{r}");
    // The call ended now, not when the question would have timed out.
    let mut ended = false;
    for _ in 0..100 {
        if st.workspace.list_audit(20).unwrap().iter().any(|a| a.tool == "run_query" && a.decision == "denied") {
            ended = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(ended, "the cancelled call stopped waiting");
    // Questions still work afterwards (a cancel is not "no answer").
    write(&mut client_tx, serde_json::json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "run_query", "arguments": {"connection": "asks", "sql": "select 2", "purpose": "t"}}})).await;
    let ask = next(&mut lines).await;
    assert_eq!(ask["method"], "elicitation/create", "{ask}");
    write(&mut client_tx, serde_json::json!({"jsonrpc": "2.0", "id": ask["id"].clone(), "result": {"action": "accept", "content": {"approve": true}}})).await;
    let r = next(&mut lines).await;
    assert_eq!((r["id"].as_u64(), r["result"]["isError"].as_bool()), (Some(4), Some(false)), "{r}");
    drop(client_tx);
    tokio::time::timeout(Duration::from_secs(10), srv).await.expect("server stops at EOF").unwrap().unwrap();
    while let Ok(Some(l)) = lines.next_line().await {
        assert!(!l.contains("call-2"), "no answer for the cancelled call: {l}");
    }
}

/// "Check with database" reads the definitions of the views the SQL reads
/// (and of the views those read) and traces them into their tables.
#[tokio::test]
async fn lineage_expands_views_with_the_database() {
    let (st, _sink, dir) = state();
    let cfg = ConnectionConfig {
        kind: ConnectorKind::Sqlite,
        host: None,
        port: None,
        database: None,
        file_path: Some(dir.path().join("v.db").to_string_lossy().into()),
        auth: AuthMethod::None,
        ssl_mode: Default::default(),
        read_only: false,
        options: Default::default(),
        ssh: None,
    };
    let p = save_profile(&st, "views", cfg, None);
    exec(&st, &p.id, "create table orders (id int, amount int); create view big as select id, amount * 2 as doubled from orders; create view top as select doubled as d from big where doubled > 10").await;
    let v = lineage(&st, Some(&p.id), ConnectorKind::Sqlite, "select d from top", Default::default(), true).await.unwrap();
    let g = &v.graph;
    let by_id = |id: &str| g.nodes.iter().find(|n| n.id == id).unwrap().name.clone();
    let flows: Vec<String> = g.flows.iter().map(|f| format!("{} -> {}", by_id(&f.from), by_id(&f.to))).collect();
    assert!(flows.contains(&"main.orders -> main.big".to_string()), "{flows:?} {:?}", g.warnings);
    assert!(flows.contains(&"main.big -> main.top".to_string()), "{flows:?}");
    assert_eq!(g.nodes.iter().filter(|n| n.view).count(), 2, "{:?}", g.nodes.iter().map(|n| &n.name).collect::<Vec<_>>());
    let amount = g.edges.iter().find(|e| by_id(&e.from) == "main.orders" && e.from_column.as_deref() == Some("amount")).expect("orders.amount is traced");
    assert_eq!(amount.to_column.as_deref(), Some("doubled"));
    // Without the check: nothing is read from the server; the definitions
    // read above are kept, so the views are still traced.
    let v = lineage(&st, Some(&p.id), ConnectorKind::Sqlite, "select d from top", Default::default(), false).await.unwrap();
    assert_eq!(v.graph.nodes.iter().filter(|n| n.view).count(), 2);
    assert!(v.described.is_empty());
    // A new connection's views, never read: boxes.
    let fresh = lineage(&st, None, ConnectorKind::Sqlite, "select d from top", Default::default(), false).await.unwrap();
    assert!(fresh.graph.nodes.iter().all(|n| !n.view));
}

/// MongoDB commands are classified by the parser that runs them: a `$out`
/// stage written with spaces is a write, refused on a read-only connection
/// and asked about where the AI may write.
#[test]
fn mongo_writing_stage_is_a_write_for_the_ai() {
    use databrain_ai::policy::{Decision, review_sql};
    use databrain_workspace::{AiPolicy, RunQueryPolicy};
    let (st, _sink, _dir) = state();
    let _ = &st; // the app's registry registers the MongoDB parser
    let mut cfg = ConnectionConfig::new(ConnectorKind::Mongodb, AuthMethod::None);
    cfg.host = Some("localhost".into());
    let mut p = ConnectionProfile {
        id: "m".into(),
        name: "mongo".into(),
        config: cfg,
        color: None,
        env: EnvTag::Dev,
        folder_id: None,
        has_secret: false,
        ai_policy: AiPolicy { run_query: RunQueryPolicy::AutoRead, ..Default::default() },
        created_at: 0,
        updated_at: 0,
    };
    for cmd in ["db.orders.aggregate([{ $out : 'copy' }])", "db.orders.aggregate([{$merge: {into: 'copy'}}])"] {
        assert!(matches!(review_sql(&p, cmd).decision, Decision::Deny(_)), "writes not allowed: {cmd}");
        p.config.read_only = true;
        p.ai_policy.allow_write = true;
        assert!(matches!(review_sql(&p, cmd).decision, Decision::Deny(_)), "read-only: {cmd}");
        p.config.read_only = false;
        assert!(matches!(review_sql(&p, cmd).decision, Decision::Ask(_)), "asks: {cmd}");
        p.ai_policy.allow_write = false;
    }
    assert_eq!(review_sql(&p, "db.orders.aggregate([{$match: {}}])").decision, Decision::Allow);
    let refs = databrain_connector_core::tables::table_refs("db.orders.aggregate([{ $out : {db: 'x', coll: 'copy'} }])", ConnectorKind::Mongodb);
    assert_eq!(refs.writes, vec![vec!["x".to_string(), "copy".to_string()]]);
}

/// run_query on a DuckDB target (the Results connection too) reads outputs
/// as results.<name>: the same per-source checks as query_outputs apply,
/// so an output from a connection with AI off stays unreadable.
#[tokio::test(flavor = "multi_thread")]
async fn run_query_on_duckdb_checks_output_sources() {
    use databrain_ai::{Caller, ToolContext, ToolHost};
    struct Yes;
    #[async_trait::async_trait]
    impl ToolHost for Yes {
        async fn approve(&self, _: &str, _: &str, detail: &serde_json::Value) -> Option<serde_json::Value> {
            Some(detail.clone())
        }
    }
    let (st, _sink, dir) = state();
    let cfg = |file: &str| ConnectionConfig {
        kind: ConnectorKind::Sqlite,
        host: None,
        port: None,
        database: None,
        file_path: Some(dir.path().join(file).to_string_lossy().into()),
        auth: AuthMethod::None,
        ssl_mode: Default::default(),
        read_only: false,
        options: Default::default(),
        ssh: None,
    };
    let mut secret = save_profile(&st, "secret", cfg("s.db"), None);
    secret.ai_policy.ai_enabled = false;
    secret.ai_policy.share_result_rows = true;
    save_profile_update(&st, secret.clone());
    let mut shared = save_profile(&st, "shared", cfg("o.db"), None);
    shared.ai_policy.share_result_rows = true;
    save_profile_update(&st, shared.clone());
    // The user's own queries make named outputs.
    for (conn, name) in [(&secret.id, "salaries"), (&shared.id, "open")] {
        let out = st
            .engine
            .run_and_wait(
                &st.hub,
                databrain_query_engine::RunRequest {
                    connection_id: conn.clone(),
                    tab_id: format!("t-{name}"),
                    sql: "select 1 as id, 99000 as amount".into(),
                    base_offset: 0,
                    row_limit: None,
                    confirmed: true,
                    origin: Default::default(),
                    session_key: None,
                    output_name: Some(name.into()),
                    params: Default::default(),
                    output_masks: None,
                    part_rows: None,
                    pushdown: None,
                    only_part: None,
                    reuse_parts: false,
                    ai_parts: None,
                    ai_step: None,
                },
                None,
            )
            .await
            .unwrap();
        assert!(out[0].error.is_none(), "{:?}", out[0].error);
    }
    let mut results = st.engine.results_connection().unwrap();
    results.ai_policy.run_query = databrain_workspace::RunQueryPolicy::AutoRead;
    let ctx = ToolContext {
        engine: st.engine.clone(),
        hub: st.hub.clone(),
        profile: results,
        session_id: Some("s".into()),
        caller: Caller::Agent,
        host: std::sync::Arc::new(Yes),
        cancel: Default::default(),
        results: parking_lot::Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    let o = ctx.call("run_query", &serde_json::json!({"sql": "select * from results.salaries"})).await;
    assert!(o.content.starts_with("ERROR") && o.content.contains("AI is disabled"), "{}", o.content);
    let o = ctx.call("run_query", &serde_json::json!({"sql": "select * from results.open o join results.salaries s using (id)"})).await;
    assert!(o.content.starts_with("ERROR") && o.content.contains("AI is disabled"), "every output is checked: {}", o.content);
    let o = ctx.call("run_query", &serde_json::json!({"sql": "select * from results.open"})).await;
    assert!(!o.content.starts_with("ERROR"), "{}", o.content);
}

/// Stop ends the wait for an approval at once (it waited up to ten
/// minutes), for a question the user never answers.
#[tokio::test(flavor = "multi_thread")]
async fn stop_ends_the_approval_wait() {
    use databrain_ai::{Caller, ToolContext, ToolHost};
    struct Never;
    #[async_trait::async_trait]
    impl ToolHost for Never {
        async fn approve(&self, _: &str, _: &str, _: &serde_json::Value) -> Option<serde_json::Value> {
            std::future::pending().await
        }
        async fn propose_edit(&self, _: &serde_json::Value) -> bool {
            std::future::pending().await
        }
    }
    let (st, _sink, dir) = state();
    let cfg = ConnectionConfig {
        kind: ConnectorKind::Sqlite,
        host: None,
        port: None,
        database: None,
        file_path: Some(dir.path().join("w.db").to_string_lossy().into()),
        auth: AuthMethod::None,
        ssl_mode: Default::default(),
        read_only: false,
        options: Default::default(),
        ssh: None,
    };
    let p = save_profile(&st, "asks", cfg, None);
    let cancel = tokio_util::sync::CancellationToken::new();
    let ctx = ToolContext {
        engine: st.engine.clone(),
        hub: st.hub.clone(),
        profile: st.workspace.get_connection(&p.id).unwrap(),
        session_id: Some("s".into()),
        caller: Caller::Agent,
        host: std::sync::Arc::new(Never),
        cancel: cancel.clone(),
        results: parking_lot::Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    let stop = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        stop.cancel();
    });
    let started = std::time::Instant::now();
    let o = tokio::time::timeout(Duration::from_secs(5), ctx.call("run_query", &serde_json::json!({"sql": "select 1"}))).await.expect("Stop ends the wait");
    assert!(o.content.starts_with("ERROR"), "{}", o.content);
    assert!(started.elapsed() < Duration::from_secs(2));
    let o = tokio::time::timeout(Duration::from_secs(5), ctx.call("write_editor", &serde_json::json!({"sql": "select 2"}))).await.expect("already stopped");
    assert!(o.content.starts_with("ERROR"), "{}", o.content);
}

/// After the connection points at another server, an index run without a
/// scope is refused until the user chooses one (the old one was cleared);
/// with a scope it runs.
#[tokio::test(flavor = "multi_thread")]
async fn index_after_a_server_move_asks_first() {
    use databrain_workspace::{AiPolicy, ConnectionProfile};
    let (st, _, _dir) = state();
    let mut cfg = databrain_connector_core::ConnectionConfig::new(ConnectorKind::Postgres, AuthMethod::Password { user: "me".into() });
    cfg.host = Some("db1".into());
    let p = st
        .workspace
        .save_connection(ConnectionProfile {
            id: String::new(),
            name: "pg".into(),
            config: cfg,
            color: None,
            env: EnvTag::Dev,
            folder_id: None,
            has_secret: false,
            ai_policy: AiPolicy { index_schemas: vec!["hr".into()], ..Default::default() },
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    let mut moved = p.clone();
    moved.config.host = Some("db2".into());
    st.workspace.save_connection(moved).unwrap();
    let e = crate::ai_api::index_knowledge(&st, &p.id, None, None, false).unwrap_err();
    assert!(e.message.contains("another server"), "{}", e.message);
    // Choosing a scope is the answer (the run itself fails later: no server here).
    assert!(crate::ai_api::index_knowledge(&st, &p.id, Some(vec!["public".into()]), None, false).is_ok());
    assert!(!st.workspace.ai_index_must_choose(&p.id));
    assert_eq!(st.workspace.get_connection(&p.id).unwrap().ai_policy.index_schemas, ["public"]);
}

/// The background learner, the Learned view's reasons, and clearing
/// history with and without forgetting what was learned.
#[test]
fn learned_view_reasons_and_forgetting() {
    use databrain_workspace::{AiPolicy, ConnectionProfile, JoinStatus, KnObject, NewHistory, Origin};
    let (st, _, _dir) = state();
    let ws = &st.workspace;
    let p = ws
        .save_connection(ConnectionProfile {
            id: String::new(),
            name: "pg".into(),
            config: databrain_connector_core::ConnectionConfig::new(ConnectorKind::Postgres, AuthMethod::Password { user: "me".into() }),
            color: None,
            env: EnvTag::Dev,
            folder_id: None,
            has_secret: false,
            ai_policy: AiPolicy { read_deny: vec!["hr.%".into()], ..Default::default() },
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    let obj = |schema: &str, name: &str, cols: &[&str]| KnObject {
        schema: schema.into(),
        name: name.into(),
        kind: "table".into(),
        comment: None,
        row_estimate: None,
        columns: cols
            .iter()
            .map(|c| databrain_connector_core::ColumnInfo {
                name: c.to_string(),
                data_type: "int".into(),
                nullable: true,
                is_primary_key: false,
                default: None,
                comment: None,
            })
            .collect(),
        foreign_keys: vec![],
    };
    ws.kn_upsert_objects(&p.id, &[obj("sales", "orders", &["id", "cust"]), obj("sales", "customers", &["id"]), obj("hr", "staff", &["id", "cust"])]).unwrap();
    let run = |sql: &str, origin: Origin| {
        ws.add_history(NewHistory {
            origin,
            connection_id: Some(p.id.clone()),
            sql: sql.into(),
            started_at: databrain_workspace::now_ms(),
            ..Default::default()
        })
        .unwrap()
    };
    run("select * from sales.orders o join sales.customers c on c.id = o.cust", Origin::User);
    run("select count(*) from sales.orders o join sales.customers c on o.cust = c.id where o.id > 3", Origin::User);
    run("select * from sales.orders o join hr.staff s on s.cust = o.cust", Origin::User);
    run("select * from sales.orders o join hr.staff s on s.cust = o.cust where s.id = 1", Origin::User);
    run("select * from sales.customers c join hr.staff s on s.id = c.id", Origin::Ai);

    let learned_now = crate::ai_api::learn_new_history(ws);
    assert_eq!(learned_now.len(), 1);
    assert!(ws.connections_to_learn().unwrap().is_empty(), "the check caught up");
    let v = crate::ai_api::learned(&st, &p.id).unwrap();
    assert!(v.supported && v.enabled);
    let find = |a: &str, b: &str| v.joins.iter().find(|j| [&j.join.left_table, &j.join.right_table] == [a, b]).unwrap();
    let shown = find("sales.customers", "sales.orders");
    assert!(shown.shown && shown.hidden_reason.is_none());
    assert!(find("hr.staff", "sales.orders").hidden_reason.as_deref().unwrap().contains("may not read"));
    assert!(find("hr.staff", "sales.customers").hidden_reason.as_deref().unwrap().contains("Only the AI"));
    assert_eq!(v.tables.first().map(|t| t.table.as_str()), Some("sales.orders"));

    crate::ai_api::set_join_status(&st, shown.join.id, JoinStatus::Rejected).unwrap();
    assert_eq!(
        crate::ai_api::learned(&st, &p.id).unwrap().joins.iter().find(|j| j.join.id == shown.join.id).unwrap().hidden_reason.as_deref(),
        Some("Rejected")
    );
    assert_eq!(crate::ai_api::join_evidence(&st, shown.join.id).unwrap().len(), 2);

    // Clearing history alone keeps what was learned; with the option it goes.
    clear_history(&st, Some(databrain_workspace::HistoryClear::All), false).unwrap();
    assert_eq!(crate::ai_api::learned(&st, &p.id).unwrap().joins.len(), 3);
    run("select 1", Origin::User);
    clear_history(&st, Some(databrain_workspace::HistoryClear::Ai), true).unwrap();
    let v = crate::ai_api::learned(&st, &p.id).unwrap();
    assert!(v.joins.is_empty() && v.tables.is_empty());
    assert!(ws.connections_to_learn().unwrap().is_empty(), "the remaining history is not learned again");
}

/// The cost preview is refused with a message on engines without an
/// estimate (here SQLite); BigQuery, Snowflake and Databricks need a live
/// service (their parsers are tested in the connector crate).
#[tokio::test]
async fn cost_preview_is_refused_without_an_estimate() {
    let (st, _sink, dir) = state();
    let cfg = ConnectionConfig {
        kind: ConnectorKind::Sqlite,
        host: None,
        port: None,
        database: None,
        file_path: Some(dir.path().join("c.db").to_string_lossy().into()),
        auth: AuthMethod::None,
        ssl_mode: Default::default(),
        read_only: false,
        options: Default::default(),
        ssh: None,
    };
    let p = save_profile(&st, "c", cfg, None);
    let e = estimate_cost(&st, &p.id, "tab", "select 1", &Default::default(), false).await.unwrap_err();
    assert_eq!(e.kind, "unsupported", "{}", e.message);
    assert!(e.message.contains("SQLite"), "{}", e.message);
}

/// A combined query's cost preview: each part on its own connection (here
/// SQLite, which gives no estimate: said per part), parameters bound in
/// each part's dialect, on any tab; no sum when nothing was estimated.
#[tokio::test]
async fn cost_of_a_combined_query_is_per_part() {
    let (st, _sink, dir) = state();
    let mut c = ConnectionConfig::new(ConnectorKind::Sqlite, AuthMethod::None);
    c.file_path = Some(dir.path().join("p.db").to_string_lossy().into());
    let p = save_profile(&st, "shop", c, None);
    exec(&st, &p.id, "create table t (id int)").await;
    let params = std::collections::HashMap::from([("n".to_string(), databrain_connector_core::sql::ParamValue { value: "3".into(), raw: false, typed: None })]);
    let e = estimate_cost(&st, &p.id, "tab", "with a as (@shop select id from t where id > :n), b as (@shop select 1 x) select * from a, b", &params, false)
        .await
        .unwrap();
    assert_eq!(e.parts.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    assert!(e.parts.iter().all(|x| x.connection == "shop" && x.bytes.is_none() && x.note.as_deref().is_some_and(|n| n.contains("SQLite"))), "{e:?}");
    assert_eq!(e.bytes, None);
    // A `@` that isn't a part (in a string, a BigQuery parameter): estimated as any statement.
    let plain = estimate_cost(&st, &p.id, "tab", "with u as (select 'a@b.com' x) select * from u", &Default::default(), false).await.unwrap_err();
    assert_eq!(plain.kind, "unsupported", "{}", plain.message);
    assert!(plain.message.contains("SQLite gives no cost estimate"), "{}", plain.message);
    // One statement at a time.
    let two = estimate_cost(&st, &p.id, "tab", "with a as (@shop select 1 x) select * from a; select 2", &Default::default(), false).await.unwrap_err();
    assert!(two.message.contains("one statement at a time"), "{}", two.message);
    // A part that writes is refused as a run would refuse it.
    let w = estimate_cost(&st, &p.id, "tab", "with a as (@shop delete from t returning id) select * from a", &Default::default(), false).await.unwrap_err();
    assert!(w.message.contains("must be a query that only reads"), "{}", w.message);
}

/// Settings → Results memory: automatic from the computer's memory, or a
/// chosen size within 256 MB and the computer's memory; set only here.
#[test]
fn results_memory_is_automatic_or_chosen() {
    let (st, _sink, _dir) = state();
    apply_results_memory(&st);
    let m = results_memory(&st);
    assert_eq!((m.custom_mb, m.budget), (None, m.auto), "automatic by default");
    assert_eq!(m.auto as usize, databrain_query_engine::outputs::auto_budget(crate::sysmem::total()));

    let m = set_results_memory(&st, Some(768)).unwrap();
    assert_eq!((m.custom_mb, m.budget), (Some(768), 768 << 20));
    assert_eq!(st.engine.outputs().budget(), 768 << 20, "applied at once");

    assert!(set_results_memory(&st, Some(100)).unwrap_err().message.contains("256 MB"));
    if let Some(t) = crate::sysmem::total() {
        let too_big = t / (1024 * 1024) + 1;
        assert!(set_results_memory(&st, Some(too_big)).is_err());
    }
    assert_eq!(results_memory(&st).custom_mb, Some(768), "a refused size changes nothing");
    assert!(set_setting(&st, RESULTS_MEMORY_SETTING, serde_json::json!(1)).is_err(), "not through set_setting");

    let m = set_results_memory(&st, None).unwrap();
    assert_eq!((m.custom_mb, m.budget), (None, m.auto), "back to automatic");
}

/// DuckDB gets what the results budget and the free-memory floor leave: at
/// most its default 80%, at least 512 MB.
#[test]
fn duckdb_gets_the_memory_left_over() {
    const GB: u64 = 1 << 30;
    let limit = |total: u64| {
        let budget = databrain_query_engine::outputs::auto_budget(Some(total)) as u64;
        duckdb_memory_limit(total, budget, databrain_query_engine::outputs::free_floor(Some(total)))
    };
    assert_eq!(limit(16 * GB), 16 * GB - 4 * GB - 16 * GB / 10);
    assert_eq!(limit(8 * GB), 8 * GB - 2 * GB - 8 * GB / 10);
    assert_eq!(limit(GB), 512 << 20, "at least 512 MB");
    assert_eq!(duckdb_memory_limit(100 * GB, GB, GB), 80 * GB, "at most 80%");
}

/// A conversation closed while its cancelled turn still runs a statement:
/// the statement's output, made after the leave, is let go when the turn
/// ends, and the conversation is then forgotten.
#[tokio::test]
async fn a_conversation_left_during_a_turn_lets_late_outputs_go() {
    let (st, _sink, dir) = state();
    let cfg = ConnectionConfig {
        kind: ConnectorKind::Sqlite,
        host: None,
        port: None,
        database: None,
        file_path: Some(dir.path().join("chat.db").to_string_lossy().into()),
        auth: AuthMethod::None,
        ssl_mode: Default::default(),
        read_only: false,
        options: Default::default(),
        ssh: None,
    };
    let p = save_profile(&st, "chat", cfg, None);
    let key = databrain_workspace::SessionRole::Ai { chat: "s".into(), part: databrain_workspace::AiPart::Query }.key();
    let run = |sql: &str| databrain_query_engine::RunRequest {
        connection_id: p.id.clone(),
        tab_id: key.clone(),
        sql: sql.into(),
        base_offset: 0,
        row_limit: None,
        confirmed: true,
        origin: Default::default(),
        session_key: None,
        output_name: None,
        params: Default::default(),
        output_masks: None,
        part_rows: None,
        pushdown: None,
        only_part: None,
        reuse_parts: false,
        ai_parts: None,
        ai_step: None,
    };
    let active = || st.engine.outputs().list().into_iter().filter(|o| o.tab_id == key && o.active).count();
    st.engine.run_and_wait(&st.hub, run("select 1"), None).await.unwrap();
    assert_eq!(active(), 1);
    // A turn runs; the conversation is closed.
    st.ai.runs.lock().insert("turn".into(), Default::default());
    crate::ai_api::leave_session(&st, "s");
    assert_eq!(active(), 0);
    // Its statement finishes after the leave: active again.
    st.engine.run_and_wait(&st.hub, run("select 2"), None).await.unwrap();
    assert_eq!(active(), 1);
    // The turn ends: let go, and nothing is left to remember.
    st.ai.runs.lock().remove("turn");
    crate::ai_api::release_left(&st.engine, &st.ai.left, &st.ai.runs);
    assert_eq!(active(), 0);
    assert!(st.ai.left.lock().is_empty());
    // Left with no turn running: nothing to remember.
    crate::ai_api::leave_session(&st, "t");
    assert!(st.ai.left.lock().is_empty());
}

/// Change password: the current password must be the saved one (PostgreSQL
/// doesn't check it), a new one is required, and a database that can't is
/// refused, all before anything reaches a server.
#[tokio::test]
async fn change_password_checks_before_the_server() {
    use secrecy::ExposeSecret;
    let (st, _, _dir) = state();
    let save = |kind: ConnectorKind, secret: Option<&str>| {
        let mut cfg = ConnectionConfig::new(kind, databrain_auth::AuthMethod::Password { user: "me".into() });
        cfg.host = Some("127.0.0.1".into());
        cfg.port = Some(1);
        if kind == ConnectorKind::Snowflake {
            cfg.options.insert("account".into(), "acme".into());
        }
        save_connection(
            &st,
            SaveConnectionArgs {
                profile: ConnectionProfile {
                    id: String::new(),
                    name: format!("{kind:?}"),
                    config: cfg,
                    color: None,
                    env: EnvTag::None,
                    folder_id: None,
                    has_secret: false,
                    ai_policy: Default::default(),
                    created_at: 0,
                    updated_at: 0,
                },
                secret: secret.map(str::to_string),
                clear_secret: false,
                extra_secrets: Default::default(),
            },
        )
        .unwrap()
    };
    let pg = save(ConnectorKind::Postgres, Some("hunter2"));
    let e = change_password(&st, &pg.id, Some("guess".into()), "new".into()).await.unwrap_err();
    assert!(e.message.contains("isn't the one saved"), "{e:?}");
    assert!(change_password(&st, &pg.id, Some("hunter2".into()), "".into()).await.unwrap_err().message.contains("new password"));
    assert!(change_password(&st, &pg.id, Some("hunter2".into()), "hunter2".into()).await.unwrap_err().message.contains("is the current one"));
    // The current password must sign in first: no server listens here, so
    // that error (not "wrong password") comes back and the saved one stays.
    let e = change_password(&st, &pg.id, Some("hunter2".into()), "new".into()).await.unwrap_err();
    assert!(e.kind != "auth" && !e.message.contains("doesn't sign in"), "{e:?}");
    assert_eq!(st.secrets.get(&SecretRef::for_connection(&pg.id)).unwrap().unwrap().expose_secret(), "hunter2");
    // No current password given: the saved one is used (it goes as far as
    // the sign-in above), and "is the current one" is checked against it.
    let e = change_password(&st, &pg.id, None, "new".into()).await.unwrap_err();
    assert!(e.kind != "invalid" && !e.message.contains("No password is saved"), "{e:?}");
    assert!(change_password(&st, &pg.id, None, "hunter2".into()).await.unwrap_err().message.contains("is the current one"));
    let unsaved = save(ConnectorKind::Postgres, None);
    assert!(change_password(&st, &unsaved.id, None, "new".into()).await.unwrap_err().message.contains("No password is saved"));
    // A read-only connection is refused before anything signs in.
    let mut ro = st.workspace.get_connection(&pg.id).unwrap();
    ro.config.read_only = true;
    st.workspace.save_connection(ro).unwrap();
    assert_eq!(change_password(&st, &pg.id, Some("hunter2".into()), "new".into()).await.unwrap_err().kind, "read_only");
    // Another sign-in than a password isn't offered (the engine refuses it).
    let mut cli = st.workspace.get_connection(&pg.id).unwrap();
    cli.config.read_only = false;
    cli.config.auth = databrain_auth::AuthMethod::CloudCli { profile: None };
    st.workspace.save_connection(cli).unwrap();
    assert!(change_password(&st, &pg.id, Some("hunter2".into()), "new".into()).await.unwrap_err().message.contains("signs in with a password"));
    assert!(st.engine.change_password(&pg.id, "a", "b").await.unwrap_err().message.contains("password"));
    let sf = save(ConnectorKind::Snowflake, Some("pw"));
    assert_eq!(change_password(&st, &sf.id, Some("pw".into()), "new".into()).await.unwrap_err().kind, "unsupported");
}

/// After a password change, the other saved connections signing in as the
/// same user are found (same type, server, port and user, a password
/// saved; SQL Server's instance and Oracle's service too); updating them
/// saves the new password only where it signs in.
#[tokio::test]
async fn other_connections_with_the_same_login() {
    let (st, _, _dir) = state();
    let profile = |name: &str, kind: ConnectorKind, host: &str, port: Option<u16>, user: &str, has_secret: bool, opts: &[(&str, &str)]| {
        let mut cfg = ConnectionConfig::new(kind, databrain_auth::AuthMethod::Password { user: user.into() });
        cfg.host = Some(host.into());
        cfg.port = port;
        for (k, v) in opts {
            cfg.options.insert(k.to_string(), v.to_string());
        }
        ConnectionProfile {
            id: format!("id-{name}"),
            name: name.into(),
            config: cfg,
            color: None,
            env: EnvTag::None,
            folder_id: None,
            has_secret,
            ai_policy: Default::default(),
            created_at: 0,
            updated_at: 0,
        }
    };
    let pg = profile("pg", ConnectorKind::Postgres, "db.example.com", Some(5432), "me", true, &[]);
    // Same login: another name, the host in capitals, the default port left empty.
    assert!(same_login(&pg, &profile("pg2", ConnectorKind::Postgres, "DB.example.com", None, "me", true, &[])));
    // Not: itself, another user (case counts on PostgreSQL), host, port or type, no password saved.
    assert!(!same_login(&pg, &pg));
    assert!(!same_login(&pg, &profile("a", ConnectorKind::Postgres, "db.example.com", Some(5432), "Me", true, &[])));
    assert!(!same_login(&pg, &profile("b", ConnectorKind::Postgres, "other", Some(5432), "me", true, &[])));
    assert!(!same_login(&pg, &profile("c", ConnectorKind::Postgres, "db.example.com", Some(6543), "me", true, &[])));
    assert!(!same_login(&pg, &profile("d", ConnectorKind::Mysql, "db.example.com", Some(5432), "me", true, &[])));
    assert!(!same_login(&pg, &profile("e", ConnectorKind::Postgres, "db.example.com", Some(5432), "me", false, &[])));
    // SQL Server: users in any case, the same instance; Oracle: the same service.
    let ms = profile("ms", ConnectorKind::Mssql, "sql", None, "Sa", true, &[("instance", "PROD")]);
    assert!(same_login(&ms, &profile("ms2", ConnectorKind::Mssql, "sql", Some(1433), "sa", true, &[("instance", "prod")])));
    assert!(!same_login(&ms, &profile("ms3", ConnectorKind::Mssql, "sql", None, "sa", true, &[("instance", "TEST")])));
    // Not through another SSH tunnel (the same host and port, another machine).
    let mut tunnelled = profile("pg3", ConnectorKind::Postgres, "db.example.com", Some(5432), "me", true, &[]);
    tunnelled.config.ssh = Some(databrain_connector_core::SshConfig {
        host: "bastion".into(),
        port: 22,
        user: "ops".into(),
        auth: databrain_connector_core::SshAuth::Agent,
        host_key_fingerprint: None,
    });
    assert!(!same_login(&pg, &tunnelled));
    let ora = profile("ora", ConnectorKind::Oracle, "o", None, "APP", true, &[("service_name", "pdb1")]);
    assert!(same_login(&ora, &profile("ora2", ConnectorKind::Oracle, "o", None, "app", true, &[("service_name", "PDB1")])));
    assert!(!same_login(&ora, &profile("ora3", ConnectorKind::Oracle, "o", None, "app", true, &[("service_name", "pdb2")])));
    // The service may be the database field instead; a connect string picks its own.
    let by_db = |name: &str, db: &str| {
        let mut p = profile(name, ConnectorKind::Oracle, "o", None, "app", true, &[]);
        p.config.database = Some(db.into());
        p
    };
    assert!(same_login(&ora, &by_db("ora4", "PDB1")));
    assert!(!same_login(&by_db("ora5", "PDB1"), &by_db("ora6", "PDB2")));
    assert!(!same_login(
        &ora,
        &profile("ora7", ConnectorKind::Oracle, "o", None, "app", true, &[("service_name", "pdb1"), ("connect_string", "other:1521/pdb1")])
    ));

    // Updating: one that isn't the same login is refused; one where the new
    // password can't be checked (no server here) keeps its own.
    let save = |p: ConnectionProfile, secret: &str| {
        save_connection(
            &st,
            SaveConnectionArgs {
                profile: ConnectionProfile { id: String::new(), has_secret: false, ..p },
                secret: Some(secret.into()),
                clear_secret: false,
                extra_secrets: Default::default(),
            },
        )
        .unwrap()
    };
    let a = save(profile("A", ConnectorKind::Postgres, "127.0.0.1", Some(1), "me", true, &[]), "old");
    let b = save(profile("B", ConnectorKind::Postgres, "127.0.0.1", Some(1), "me", true, &[]), "old");
    let c = save(profile("C", ConnectorKind::Postgres, "127.0.0.1", Some(1), "you", true, &[]), "old");
    let out = update_saved_passwords(&st, &a.id, &[b.id.clone(), c.id.clone()], "new".into()).await.unwrap();
    assert_eq!(out.len(), 2);
    assert!(out[0].error.as_deref().is_some_and(|e| e.starts_with("Couldn't sign in to check")), "{out:?}");
    assert_eq!(out[1].error.as_deref(), Some("It doesn't sign in as the same user"));
    // A wrong password, as each database says it.
    let err = |code: Option<&str>, message: &str| EngineError { code: code.map(str::to_string), ..EngineError::new("connection", message) };
    assert!(password_refused(&err(None, "password authentication failed for user \"me\"")));
    assert!(password_refused(&err(Some("1045 (28000)"), "Zugriff verweigert")), "the code, whatever the language");
    assert!(password_refused(&err(Some("18456 (line 1)"), "Échec de l'ouverture de session")));
    assert!(password_refused(&err(None, "Access denied for user 'me'@'%' (using password: YES)")));
    assert!(!password_refused(&err(Some("28000"), "no pg_hba.conf entry for host")), "not a wrong password");
    assert!(password_refused(&err(None, "Login failed for user 'me'.")));
    assert!(password_refused(&err(None, "ORA-01017: invalid username/password; logon denied")));
    assert!(!password_refused(&err(None, "Connection refused (os error 61)")));
    use secrecy::ExposeSecret;
    for id in [&b.id, &c.id] {
        assert_eq!(st.secrets.get(&SecretRef::for_connection(id)).unwrap().unwrap().expose_secret(), "old", "kept its own");
    }
}

/// Live (PostgreSQL, `DATABRAIN_PG_*`): a password changed through one
/// connection is offered for the other connection signing in as the same
/// user, and updating it saves the new password there (it signs in).
#[tokio::test]
#[ignore = "needs DATABRAIN_PG_HOST"]
async fn live_password_change_updates_the_other_connections() {
    use secrecy::ExposeSecret;
    let host = std::env::var("DATABRAIN_PG_HOST").expect("live test: DATABRAIN_PG_HOST not set");
    let port = std::env::var("DATABRAIN_PG_PORT").ok().and_then(|p| p.parse().ok());
    let db = std::env::var("DATABRAIN_PG_DB").unwrap_or_else(|_| "postgres".into());
    let (st, _, _dir) = state();
    let save = |name: &str, user: &str, secret: &str| {
        let mut cfg = ConnectionConfig::new(ConnectorKind::Postgres, AuthMethod::Password { user: user.into() });
        cfg.host = Some(host.clone());
        cfg.port = port;
        cfg.database = Some(db.clone());
        save_connection(
            &st,
            SaveConnectionArgs {
                profile: ConnectionProfile {
                    id: String::new(),
                    name: name.into(),
                    config: cfg,
                    color: None,
                    env: EnvTag::None,
                    folder_id: None,
                    has_secret: false,
                    ai_policy: Default::default(),
                    created_at: 0,
                    updated_at: 0,
                },
                secret: Some(secret.into()),
                clear_secret: false,
                extra_secrets: Default::default(),
            },
        )
        .unwrap()
    };
    let admin =
        save("admin", &std::env::var("DATABRAIN_PG_USER").unwrap_or_else(|_| "postgres".into()), &std::env::var("DATABRAIN_PG_PASSWORD").unwrap_or_default());
    let run = |sql: &str| databrain_query_engine::RunRequest {
        connection_id: admin.id.clone(),
        tab_id: "admin".into(),
        sql: sql.into(),
        base_offset: 0,
        row_limit: None,
        confirmed: true,
        origin: Default::default(),
        session_key: None,
        output_name: None,
        params: Default::default(),
        output_masks: None,
        part_rows: None,
        pushdown: None,
        only_part: None,
        reuse_parts: false,
        ai_parts: None,
        ai_step: None,
    };
    let _ = st.engine.run_and_wait(&st.hub, run("drop role if exists kb_pw2"), None).await;
    let out = st.engine.run_and_wait(&st.hub, run("create role kb_pw2 login password 'Old_pw_1'"), None).await.unwrap();
    assert!(out[0].error.is_none(), "{out:?}");
    let one = save("kb one", "kb_pw2", "Old_pw_1");
    let two = save("kb two", "kb_pw2", "Old_pw_1");
    let changed = change_password(&st, &one.id, Some("Old_pw_1".into()), "New_pw_2".into()).await.unwrap();
    assert_eq!(changed.others, [OtherLogin { id: two.id.clone(), name: "kb two".into() }], "only the other one with this login");
    let updated = update_saved_passwords(&st, &one.id, std::slice::from_ref(&two.id), "New_pw_2".into()).await.unwrap();
    assert_eq!(updated[0].error, None, "{updated:?}");
    assert_eq!(st.secrets.get(&SecretRef::for_connection(&two.id)).unwrap().unwrap().expose_secret(), "New_pw_2");
    // A wrong password isn't saved: it must sign in.
    let wrong = update_saved_passwords(&st, &one.id, std::slice::from_ref(&two.id), "Not_it".into()).await.unwrap();
    assert!(wrong[0].error.as_deref().is_some_and(|e| e.starts_with("The new password doesn't sign in")), "{wrong:?}");
    assert_eq!(st.secrets.get(&SecretRef::for_connection(&two.id)).unwrap().unwrap().expose_secret(), "New_pw_2");
    st.engine.disconnect(&one.id);
    st.engine.disconnect(&two.id);
    let _ = st.engine.run_and_wait(&st.hub, run("drop role kb_pw2"), None).await;
}

/// Oracle: switching the driver (thin ↔ Instant Client) in the connection's
/// settings keeps its saved password (the same server and user); a new
/// server still drops it (it is only sent where it was saved for).
#[test]
fn switching_the_oracle_driver_keeps_the_saved_password() {
    use secrecy::ExposeSecret;
    let (st, _sink, _dir) = state();
    let mut cfg = ConnectionConfig::new(ConnectorKind::Oracle, AuthMethod::Password { user: "app".into() });
    cfg.host = Some("ora.example.com".into());
    cfg.options.insert("service_name".into(), "PDB1".into());
    let saved = save_profile(&st, "Ora", cfg, Some("hunter2"));
    let secret = || st.secrets.get(&SecretRef::for_connection(&saved.id)).unwrap().map(|s| s.expose_secret().to_string());
    for driver in ["instant_client", "thin", ""] {
        let mut p = st.workspace.get_connection(&saved.id).unwrap();
        p.config.options.insert("driver".into(), driver.into());
        let kept = save_connection(&st, SaveConnectionArgs { profile: p, secret: None, clear_secret: false, extra_secrets: Default::default() }).unwrap();
        assert!(kept.has_secret, "driver {driver:?}");
        assert_eq!(secret().as_deref(), Some("hunter2"), "driver {driver:?}");
    }
    let mut p = st.workspace.get_connection(&saved.id).unwrap();
    p.config.host = Some("other.example.com".into());
    let moved = save_connection(&st, SaveConnectionArgs { profile: p, secret: None, clear_secret: false, extra_secrets: Default::default() }).unwrap();
    assert!(!moved.has_secret && secret().is_none(), "another server: typed again");
}

/// With TLS or wallet settings (read by the thin driver only), switching
/// to Instant Client would send the saved password without them: it is
/// asked again, on save and on Test.
#[tokio::test]
async fn switching_the_oracle_driver_with_tls_settings_asks_for_the_password() {
    use secrecy::ExposeSecret;
    let (st, _sink, _dir) = state();
    let mut cfg = ConnectionConfig::new(ConnectorKind::Oracle, AuthMethod::Password { user: "app".into() });
    cfg.host = Some("ora.example.com".into());
    cfg.options.insert("service_name".into(), "PDB1".into());
    cfg.options.insert("driver_options".into(), "SSL=true".into());
    let saved = save_profile(&st, "Ora TLS", cfg, Some("hunter2"));
    let mut edited = st.workspace.get_connection(&saved.id).unwrap().config;
    edited.options.insert("driver".into(), "instant_client".into());
    let e = test_connection(&st, edited.clone(), None, Some(saved.id.clone()), None, None).await.unwrap_err();
    assert!(e.message.contains("type the password"), "{e:?}");
    let mut p = st.workspace.get_connection(&saved.id).unwrap();
    p.config = edited;
    let moved = save_connection(&st, SaveConnectionArgs { profile: p, secret: None, clear_secret: false, extra_secrets: Default::default() }).unwrap();
    assert!(!moved.has_secret);
    assert!(st.secrets.get(&SecretRef::for_connection(&saved.id)).unwrap().map(|s| s.expose_secret().to_string()).is_none());
}

// ------------------------------------------------------------ running queries

/// Stop from History: a run here stops at once with the reason; one in
/// another process is asked through the workspace; a job step's try that its
/// job no longer runs is stopped as a run; nothing running is said so. The
/// list goes to the UI when it changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn running_queries_are_listed_and_stopped_from_history() {
    let (st, sink, dir) = state();
    let mut c = ConnectionConfig::new(ConnectorKind::Sqlite, AuthMethod::None);
    c.file_path = Some(dir.path().join("r.db").to_string_lossy().into());
    let conn = save_profile(&st, "Local", c, None).id;
    let slow = "with recursive c(x) as (select 1 union all select x+1 from c) select count(*) from c";
    let start = |key: &str| {
        let r = st
            .engine
            .run(RunRequest {
                connection_id: conn.clone(),
                tab_id: key.into(),
                sql: slow.into(),
                base_offset: 0,
                row_limit: None,
                confirmed: true,
                origin: databrain_workspace::Origin::User,
                session_key: None,
                output_name: None,
                params: Default::default(),
                output_masks: None,
                part_rows: None,
                pushdown: None,
                only_part: None,
                reuse_parts: false,
                ai_parts: None,
                ai_step: None,
            })
            .unwrap();
        let RunResponse::Started { job_id, .. } = r else { panic!("{r:?}") };
        job_id
    };
    let ui = Arc::new(TestUi::default());
    tokio::spawn(watch_running(st.engine.clone(), st.hub.clone(), ui.clone()));

    let tab = start("tab-1");
    let step = start("job:j1:n1");
    assert_eq!(list_running(&st).len(), 2);
    // The UI hears of them (just after they start).
    let heard = |id: &str| ui.0.lock().iter().any(|(ch, v)| ch == RUNNING_EVENT && v.as_array().is_some_and(|a| a.iter().any(|r| r["id"] == id)));
    for _ in 0..300 {
        if heard(&tab) && heard(&step) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(heard(&tab) && heard(&step), "{:?}", ui.0.lock());
    assert_eq!(stop_running(&st, &tab).unwrap(), StopOutcome::Stopped);
    // No job runs `j1`: its step's query is stopped as a run left behind.
    assert_eq!(stop_running(&st, &step).unwrap(), StopOutcome::Stopped);
    for job in [&tab, &step] {
        finished_results(&sink, job).await;
    }
    let h = st.workspace.list_history(&Default::default()).unwrap();
    assert!(h.iter().all(|e| e.error.as_deref() == Some(STOPPED_FROM_HISTORY)), "{h:?}");
    assert_eq!(stop_running(&st, &tab).unwrap(), StopOutcome::NotRunning);

    // Another process's run (published to the workspace): asked.
    let other = databrain_workspace::RunningQuery {
        id: "elsewhere".into(),
        owner: "mcp:1:abcd".into(),
        origin: databrain_workspace::Origin::Mcp,
        run_key: "ai:mcp".into(),
        place: databrain_workspace::RunPlace::Mcp,
        connection_id: conn.clone(),
        statement: 1,
        statements: 1,
        sql: "select 1".into(),
        sql_cut: false,
        started_at: databrain_workspace::now_ms(),
        stopping: false,
        phase: None,
    };
    st.workspace.running_publish("mcp:1:abcd", std::slice::from_ref(&other), databrain_workspace::now_ms()).unwrap();
    assert!(list_running(&st).iter().any(|r| r.id == "elsewhere"));
    assert_eq!(stop_running(&st, "elsewhere").unwrap(), StopOutcome::Asked);
    assert!(list_running(&st).iter().find(|r| r.id == "elsewhere").unwrap().stopping);
    let stops = st.workspace.running_publish("mcp:1:abcd", &[other], databrain_workspace::now_ms()).unwrap();
    assert_eq!(stops, vec![("elsewhere".to_string(), STOPPED_FROM_HISTORY.to_string())]);

    // The other process's run reaches the UI too (its 2 s read).
    for _ in 0..300 {
        if heard("elsewhere") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(heard("elsewhere"));
}

/// The assistant's questions to the UI (approvals, edit proposals): only
/// `"approved": true` approves, an answer to a request nothing waits for is
/// refused, and a question nobody answers is declined when its wait ends,
/// leaving nothing pending.
#[tokio::test]
async fn ui_questions_are_declined_unless_clearly_approved() {
    use databrain_ai::ToolHost;
    let (st, _sink, _dir) = state();
    let ui = Arc::new(TestUi::default());
    let host = |wait: Duration| crate::ai_api::UiHost {
        ui: ui.clone(),
        ai: st.ai.clone(),
        run_id: "run".into(),
        result_id: None,
        tab_id: None,
        jobs: st.job_ctx(),
        wait,
    };
    // The request id of the latest question the UI was sent.
    let asked = || async {
        for _ in 0..500 {
            if let Some((_, p)) = ui.0.lock().last()
                && let Some(id) = p["request_id"].as_str()
                && st.ai.pending.lock().contains_key(id)
            {
                return id.to_string();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("no question was sent")
    };
    let detail = serde_json::json!({"sql": "select 1"});
    let st_ = &st;
    let answer = |body: serde_json::Value| {
        let h = host(Duration::from_secs(30));
        let detail = detail.clone();
        let st = st_;
        async move {
            let wait = tokio::spawn(async move { h.approve("run_query", "q", &detail).await });
            let id = asked().await;
            assert!(crate::ai_api::ai_respond(st, &id, body));
            // Answered once: a second answer finds nothing waiting.
            assert!(!crate::ai_api::ai_respond(st, &id, serde_json::json!({"approved": true})));
            (wait.await.unwrap(), id)
        }
    };
    for declined in [serde_json::json!({"approved": "true"}), serde_json::json!({}), serde_json::json!({"approved": 1}), serde_json::json!({"approved": false})]
    {
        let (got, id) = answer(declined.clone()).await;
        assert_eq!(got, None, "{declined}");
        assert!(!st.ai.pending.lock().contains_key(&id));
    }
    let (got, _) = answer(serde_json::json!({"approved": true})).await;
    assert_eq!(got, Some(detail.clone()), "approved as shown");
    let (got, _) = answer(serde_json::json!({"approved": true, "detail": {"sql": "select 2"}})).await;
    assert_eq!(got, Some(serde_json::json!({"sql": "select 2"})), "approved as the user edited it");
    let (_, p) = ui.0.lock().last().cloned().unwrap();
    assert_eq!((p["type"].as_str(), p["run_id"].as_str(), p["tool"].as_str()), (Some("approval_request"), Some("run"), Some("run_query")));

    // An answer to a request that was never asked.
    assert!(!crate::ai_api::ai_respond(&st, "no-such-request", serde_json::json!({"approved": true})));

    // Nobody answers: declined when the wait ends, and forgotten.
    let quick = host(Duration::from_millis(50));
    assert_eq!(quick.approve("run_query", "q", &detail).await, None);
    assert!(!quick.propose_edit(&serde_json::json!({"sql": "select 1", "mode": "replace_all"})).await);
    assert!(st.ai.pending.lock().is_empty(), "nothing waits after the timeout");
    let late = ui.0.lock().last().unwrap().1["request_id"].as_str().unwrap().to_string();
    assert!(!crate::ai_api::ai_respond(&st, &late, serde_json::json!({"accepted": true})), "an answer after the wait finds nothing");

    // An edit proposal: only `"accepted": true` applies.
    for (body, want) in [(serde_json::json!({"accepted": "true"}), false), (serde_json::json!({}), false), (serde_json::json!({"accepted": true}), true)] {
        let h = host(Duration::from_secs(30));
        let wait = tokio::spawn(async move { h.propose_edit(&serde_json::json!({"sql": "select 1"})).await });
        let id = asked().await;
        assert!(crate::ai_api::ai_respond(&st, &id, body.clone()));
        assert_eq!(wait.await.unwrap(), want, "{body}");
    }
    assert!(st.ai.pending.lock().is_empty());
}

/// Type hints for a slow statement read column types from the explorer
/// cache (no server is asked for a cached table), and only for the
/// engines they are about.
#[tokio::test]
async fn type_hints_read_cached_columns() {
    use databrain_connector_core::sql::{TypeHintKind, TypedColumn};
    let (st, _sink, _dir) = state();
    let mut cfg = ConnectionConfig::new(ConnectorKind::Oracle, AuthMethod::Password { user: "app".into() });
    cfg.host = Some("ora.invalid".into());
    let ora = save_profile(&st, "Ora", cfg, None);
    let ws = st.engine.workspace();
    let obj = |name: &str| databrain_connector_core::DbObject {
        schema: "APP".into(),
        name: name.into(),
        kind: databrain_connector_core::ObjectKind::Table,
        comment: None,
        row_estimate: None,
    };
    ws.meta_put_schema(&ora.id, "APP", &[obj("DOCS")]).unwrap();
    let col = |n: &str, t: &str| databrain_connector_core::ColumnInfo {
        name: n.into(),
        data_type: t.into(),
        nullable: true,
        is_primary_key: false,
        default: None,
        comment: None,
    };
    ws.meta_put_columns(&ora.id, "APP", "DOCS", &[col("RECID", "VARCHAR2(20)"), col("DOC", "XMLTYPE")]).unwrap();
    let t = std::time::Instant::now();
    let h = crate::ai_api::type_hints(&st, &ora.id, "select * from app.docs where recid = 7", None, vec![]).await.unwrap();
    assert!(t.elapsed() < Duration::from_secs(2), "asked the server: {:?}", t.elapsed());
    let kinds: Vec<TypeHintKind> = h.hints.iter().map(|x| x.kind).collect();
    assert_eq!(kinds, [TypeHintKind::SlowType, TypeHintKind::Conversion], "{h:?}");
    assert_eq!(h.rewrite.as_deref(), Some("select RECID, XMLSERIALIZE(CONTENT DOC AS CLOB) AS DOC from app.docs where recid = '7'"));
    // The result's columns count when the table isn't cached (MySQL and
    // SQL Server aren't asked live either).
    let result = vec![TypedColumn { name: "X".into(), data_type: "CLOB".into() }];
    let h = crate::ai_api::type_hints(&st, &ora.id, "select x from app.docs", None, result).await.unwrap();
    assert_eq!(h.rewrite.as_deref(), Some("select DBMS_LOB.SUBSTR(x, 1000, 1) AS x from app.docs"));
    // Other engines: nothing (Postgres refuses `text = int` itself).
    let pg = save_profile(&st, "Pg", ConnectionConfig::new(ConnectorKind::Postgres, AuthMethod::Password { user: "u".into() }), None);
    assert!(crate::ai_api::type_hints(&st, &pg.id, "select * from docs where recid = 7", None, vec![]).await.unwrap().hints.is_empty());
}

/// "Export trace…": by default no SQL, error text, arguments or passwords
/// leave (only their shapes); with the text asked for, the SQL and errors
/// are there, redacted. Connections by name and kind only.
#[test]
fn a_trace_export_leaves_text_out_unless_asked() {
    use databrain_workspace::{NewAiStep, NewAiTrace, NewHistory, Origin, RunStatus};
    let (st, _sink, dir) = state();
    let mut c = ConnectionConfig::new(ConnectorKind::Postgres, AuthMethod::Password { user: "svc_user".into() });
    c.host = Some("db.internal.example".into());
    let p = save_profile(&st, "Shop", c, Some("hunter2-secret"));
    let ws = &st.workspace;
    let sid = ws
        .save_ai_session(databrain_workspace::AiSessionRecord {
            id: String::new(),
            title: "t".into(),
            connection_id: None,
            provider_id: None,
            model: None,
            created_at: 0,
            updated_at: 0,
        })
        .unwrap()
        .id;
    ws.ai_trace_open(&NewAiTrace {
        id: "t1".into(),
        session_id: Some(sid.clone()),
        caller: "app".into(),
        owner: "me".into(),
        client: None,
        provider_id: None,
        provider_kind: Some("openai".into()),
        model: Some("m".into()),
        connection_id: Some(p.id.clone()),
    })
    .unwrap();
    let step = |kind: &str, data: serde_json::Value| NewAiStep {
        kind: kind.into(),
        started_at: 1,
        duration_ms: Some(2),
        tool: (kind == "tool").then(|| "run_query".into()),
        connection_id: Some(p.id.clone()),
        decision: Some("allowed".into()),
        rule: None,
        audit_id: None,
        message_id: None,
        group_id: None,
        data,
    };
    let ids = ws
        .ai_trace_add_steps(
            "t1",
            &[
                step("model", serde_json::json!({"input_tokens": 10})),
                step("tool", serde_json::json!({"args": {"sql": "select email from users where name = 'Ann Lee'", "purpose": "Find Ann Lee"}})),
                NewAiStep {
                    kind: "agent_tool".into(),
                    tool: Some("Reading /Users/ann-lee/notes.txt".into()),
                    ..step("x", serde_json::json!({"input_chars": 30, "by": "kiro"}))
                },
            ],
        )
        .unwrap();
    ws.ai_trace_end("t1", "done", None).unwrap();
    ws.add_history(NewHistory {
        origin: Origin::Ai,
        connection_id: Some(p.id.clone()),
        sql: "alter user bob identified by 'pw-123'; select email from users where name = 'Ann Lee'".into(),
        started_at: 1,
        duration_ms: 5,
        rows: None,
        status: Some(RunStatus::Error),
        error: Some("ERROR: relation \"users_ann_lee\" does not exist (SQLSTATE 42P01)".into()),
        output_handle: None,
        result_id: None,
        group_id: None,
        group_join: false,
        run_id: None,
        stmt_index: None,
        trace_json: None,
        ai_step: Some(ids[1]),
    })
    .unwrap();

    let of = TraceExportOf::Conversation { session_id: sid };
    let path = dir.path().join("trace.json");
    export_trace(&st, &of, false, path.to_str().unwrap()).unwrap();
    let out = std::fs::read_to_string(&path).unwrap();
    for leak in ["Ann Lee", "ann-lee", "select email", "users_ann_lee", "pw-123", "hunter2", "db.internal", "svc_user"] {
        assert!(!out.contains(leak), "{leak} in {out}");
    }
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["text_included"], false);
    assert_eq!(v["connections"], serde_json::json!([{"id": p.id, "name": "Shop", "kind": "postgres"}]));
    assert_eq!(v["traces"][0]["steps"].as_array().unwrap().len(), 3);
    assert_eq!(v["queries"][0]["step_id"], ids[1]);
    assert_eq!(v["queries"][0]["sql"]["kind"], "alter");
    assert_eq!(v["queries"][0]["error"]["code"], "SQLSTATE 42P01");

    let with = trace_export(&st, &of, true).unwrap().to_string();
    assert!(with.contains("select email from users") && with.contains("users_ann_lee") && with.contains("notes.txt"), "{with}");
    for leak in ["pw-123", "hunter2", "db.internal", "svc_user"] {
        assert!(!with.contains(leak), "{leak} in {with}");
    }

    // One run: the History entry alone.
    let h = ws.list_history(&HistoryQuery::default()).unwrap()[0].id;
    let run = trace_export(&st, &TraceExportOf::Run { history_id: h }, false).unwrap();
    assert_eq!(run["traces"], serde_json::json!([]));
    assert_eq!(run["queries"][0]["history_id"], h);
    assert!(trace_export(&st, &TraceExportOf::Run { history_id: h + 99 }, false).is_err());

    // History's "Open in the conversation trace": the turn that ran it.
    assert_eq!(history_ai_trace(&st, h).unwrap().map(|t| t.id).as_deref(), Some("t1"));
    let mine = ws.add_history(NewHistory { origin: Origin::User, sql: "select 1".into(), connection_id: Some(p.id.clone()), ..Default::default() }).unwrap();
    assert_eq!(history_ai_trace(&st, mine).unwrap(), None);
}

/// Server details from the app: a database with no server says why
/// (SQLite), without opening a session.
#[tokio::test]
async fn server_details_answer_for_a_database_without_a_server() {
    let (st, _sink, dir) = state();
    let cfg = ConnectionConfig {
        kind: ConnectorKind::Sqlite,
        file_path: Some(dir.path().join("t.db").to_string_lossy().into()),
        ..ConnectionConfig::new(ConnectorKind::Sqlite, AuthMethod::None)
    };
    let p = save_profile(&st, "lite", cfg, None);
    let req = databrain_query_engine::ServerDetailsRequest { sql: "select 1".into(), ..Default::default() };
    let d = server_details(&st, &p.id, req).await.unwrap();
    assert!(matches!(d, databrain_connector_core::ServerDetails::Unsupported { reason } if reason.contains("no server")));
}

/// The sample database: written on first use and saved as a SQLite
/// connection with the shop's tables; asked again, the same connection and
/// the user's changes to the file are kept; a deleted file is written again.
#[tokio::test]
async fn sample_connection_is_added_once() {
    let (st, _sink, dir) = state();
    let p = add_sample_connection(&st, dir.path()).unwrap();
    assert_eq!(p.name, SAMPLE_NAME);
    assert_eq!(p.config.kind, ConnectorKind::Sqlite);
    let file = sample_path(dir.path());
    assert_eq!(p.config.file_path.as_deref(), Some(file.to_string_lossy().as_ref()));
    let s = st.engine.session_for_tests(&p.id).await.unwrap();
    let count = |sql: &'static str| {
        let s = s.clone();
        async move {
            let c = s.execute(databrain_connector_core::Statement::internal(sql), Default::default()).await.unwrap().collect().await.unwrap();
            let b = &c.batches[0];
            databrain_connector_core::arrow::array::cast::as_primitive_array::<databrain_connector_core::arrow::datatypes::Int64Type>(b.column(0)).value(0)
        }
    };
    assert_eq!(count("select count(*) from orders").await, 3000);
    assert!(count("select count(*) from revenue_by_country").await > 0, "the view reads");
    assert_eq!(count("select count(*) from pragma_foreign_key_list('orders')").await, 1, "the ER diagram has its links");
    s.execute(databrain_connector_core::Statement::internal("create table mine (x int)"), Default::default()).await.unwrap().collect().await.unwrap();
    st.engine.disconnect(&p.id);
    // The test's own handle keeps the file open too (Windows will not delete an open file).
    drop(s);

    let again = add_sample_connection(&st, dir.path()).unwrap();
    assert_eq!(again.id, p.id, "one sample connection");
    assert_eq!(st.workspace.list_connections().unwrap().len(), 1);
    let s = st.engine.session_for_tests(&p.id).await.unwrap();
    let c = s
        .execute(databrain_connector_core::Statement::internal("select count(*) from sqlite_master where name = 'mine'"), Default::default())
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert_eq!(
        databrain_connector_core::arrow::array::cast::as_primitive_array::<databrain_connector_core::arrow::datatypes::Int64Type>(c.batches[0].column(0))
            .value(0),
        1,
        "the user's table is kept"
    );
    st.engine.disconnect(&p.id);
    drop(s);

    std::fs::remove_file(&file).unwrap();
    assert_eq!(add_sample_connection(&st, dir.path()).unwrap().id, p.id);
    assert!(file.exists(), "written again");
}

/// The session bot's brief through the app: the editor's tables, the
/// user's recent ones; an unknown connection is an error.
#[test]
fn session_brief_reads_the_editor_and_history() {
    use databrain_workspace::{NewHistory, Origin, RunStatus};
    let (st, _, dir) = state();
    let p = add_sample_connection(&st, dir.path()).unwrap();
    st.workspace
        .add_history(NewHistory {
            origin: Origin::User,
            connection_id: Some(p.id.clone()),
            sql: "select * from customers".into(),
            started_at: 1_000,
            status: Some(RunStatus::Success),
            ..Default::default()
        })
        .unwrap();
    let b = crate::ai_api::session_brief(&st, &p.id, "select * from orders").unwrap();
    assert_eq!(b.connection_name, SAMPLE_NAME);
    assert_eq!(b.editor.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["orders"]);
    assert_eq!(b.recent.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["customers"]);
    assert!(crate::ai_api::session_brief(&st, "no-such-connection", "").is_err());
}
