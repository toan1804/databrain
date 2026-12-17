//! Engine tests on SQLite.
use super::*;
use databrain_auth::{AuthMethod, MemoryStore};
use databrain_connector_core::ConnectorKind;
use databrain_connector_sqlite::SqliteConnector;
use databrain_result_store::ViewSpec;

struct Fixture {
    engine: Arc<QueryEngine>,
    sink: Arc<CollectingSink>,
    ws: Arc<Workspace>,
    conn_id: String,
    _dir: TempFile,
}

struct TempFile(std::path::PathBuf);
impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn fixture(env: EnvTag) -> Fixture {
    fixture_with_store(env, Arc::new(MemoryStore::default()))
}

fn fixture_with_store(env: EnvTag, secrets: Arc<dyn SecretStore>) -> Fixture {
    let path = std::env::temp_dir().join(format!("databrain-qe-{}-{}.db", std::process::id(), uuid::Uuid::new_v4()));
    let mut reg = ConnectorRegistry::new();
    reg.register(Arc::new(SqliteConnector));
    let ws = Arc::new(Workspace::open_in_memory().unwrap());
    let profile = ws
        .save_connection(ConnectionProfile {
            id: String::new(),
            name: "Local".into(),
            config: {
                let mut c = ConnectionConfig::new(ConnectorKind::Sqlite, AuthMethod::None);
                c.file_path = Some(path.to_string_lossy().into());
                c
            },
            color: None,
            env,
            folder_id: None,
            has_secret: false,
            ai_policy: Default::default(),
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    let sink = Arc::new(CollectingSink::default());
    let engine = QueryEngine::new(reg, ws.clone(), secrets, Arc::new(ResultStore::new()), sink.clone());
    Fixture { engine, sink, ws, conn_id: profile.id, _dir: TempFile(path) }
}

fn req(f: &Fixture, sql: &str) -> RunRequest {
    RunRequest {
        connection_id: f.conn_id.clone(),
        tab_id: "tab1".into(),
        sql: sql.into(),
        base_offset: 0,
        row_limit: Some(100),
        confirmed: false,
        origin: Origin::User,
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
    }
}

async fn wait_job(f: &Fixture, job_id: &str) -> Vec<JobEvent> {
    for _ in 0..500 {
        if !f.engine.is_running(job_id) {
            let evs = f.sink.0.lock().clone();
            if evs.iter().any(|e| matches!(e, JobEvent::JobFinished { job_id: j, .. } if j == job_id)) {
                return evs.into_iter().filter(|e| e.job_id() == job_id).collect();
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("job did not finish");
}

fn started(r: RunResponse) -> String {
    match r {
        RunResponse::Started { job_id, .. } => job_id,
        other => panic!("expected start, got {other:?}"),
    }
}

#[tokio::test]
async fn parameters_are_bound_before_running() {
    let f = fixture(EnvTag::Dev);
    let sql = "select :d as d, :n as n, typeof(:n) as t, ':d' as lit";
    let e = f.engine.run(req(&f, sql)).unwrap_err();
    assert_eq!((e.kind.as_str(), e.code.as_deref()), ("invalid", Some("missing_parameters")));
    assert!(e.message.contains(":d") && e.message.contains(":n"), "{}", e.message);
    let mut r = req(&f, sql);
    r.params.insert("d".into(), databrain_connector_core::sql::ParamValue { value: "2026-09-09".into(), raw: false, typed: None });
    r.params.insert("n".into(), databrain_connector_core::sql::ParamValue { value: "2000".into(), raw: false, typed: None });
    let resp = f.engine.run(r).unwrap();
    let RunResponse::Started { job_id, statements } = resp else { panic!() };
    assert_eq!(statements[0].sql(), "select '2026-09-09' as d, 2000 as n, typeof(2000) as t, ':d' as lit");
    assert_eq!((statements[0].start, statements[0].end), (0, sql.len()), "spans of the editor text");
    let evs = wait_job(&f, &job_id).await;
    let rid = evs
        .iter()
        .find_map(|e| match e {
            JobEvent::StatementFinished { result: Some(r), .. } => Some(r.id.clone()),
            _ => None,
        })
        .expect("result");
    let page = f.engine.results().get(&rid).unwrap().lock().page(&Default::default(), 0, 1).unwrap();
    let row = format!("{:?}", page.rows[0]);
    assert!(row.contains("2026-09-09") && row.contains("integer"), "{row}");
}

#[tokio::test]
async fn cells_share_session_but_keep_results() {
    let f = fixture(EnvTag::Dev);
    let cell = |tab: &str, sql: &str| RunRequest { tab_id: tab.into(), session_key: Some("nb:1".into()), ..req(&f, sql) };
    let j1 = started(f.engine.run(cell("nb:1:a", "create temp table tt as select 42 as v; select * from tt;")).unwrap());
    let e1 = wait_job(&f, &j1).await;
    let r1 = e1
        .iter()
        .find_map(|e| match e {
            JobEvent::StatementFinished { result: Some(r), .. } => Some(r.id.clone()),
            _ => None,
        })
        .unwrap();
    // Temp table (session state) is visible to another cell of the notebook.
    let j2 = started(f.engine.run(cell("nb:1:b", "select v from tt")).unwrap());
    let e2 = wait_job(&f, &j2).await;
    assert!(e2.iter().any(|e| matches!(e, JobEvent::StatementFinished { result: Some(r), .. } if r.total_rows == 1)), "{e2:?}");
    // Cell a's result survives cell b's run.
    assert!(f.engine.results().get(&r1).is_ok());
    // A different notebook/tab has its own session.
    let j3 = started(f.engine.run(req(&f, "select v from tt")).unwrap());
    let e3 = wait_job(&f, &j3).await;
    assert!(e3.iter().any(|e| matches!(e, JobEvent::StatementFailed { .. })));
    // Closing the notebook session releases it.
    f.engine.close_tab("nb:1");
    let j4 = started(f.engine.run(cell("nb:1:b", "select v from tt")).unwrap());
    assert!(wait_job(&f, &j4).await.iter().any(|e| matches!(e, JobEvent::StatementFailed { .. })));
}

#[tokio::test]
async fn runs_script_and_records_history() {
    let f = fixture(EnvTag::Dev);
    let job =
        started(f.engine.run(req(&f, "create table t(id integer, name text);\ninsert into t values (1,'a'),(2,'b');\nselect * from t order by id;")).unwrap());
    let evs = wait_job(&f, &job).await;
    let finished: Vec<_> = evs
        .iter()
        .filter_map(|e| match e {
            JobEvent::StatementFinished { result, rows_affected, .. } => Some((result.clone(), *rows_affected)),
            _ => None,
        })
        .collect();
    assert_eq!(finished.len(), 3);
    assert_eq!(finished[1].1, Some(2));
    let info = finished[2].0.clone().unwrap();
    assert_eq!(info.total_rows, 2);
    assert!(!info.truncated);
    let rs = f.engine.results().get(&info.id).unwrap();
    let page = rs.lock().page(&ViewSpec::default(), 0, 10).unwrap();
    assert_eq!(page.rows[1][1].as_deref(), Some("b"));
    assert!(matches!(evs.last(), Some(JobEvent::JobFinished { status: RunStatus::Success, .. })));
    let hist = f.ws.list_history(&Default::default()).unwrap();
    assert_eq!(hist.len(), 3);
}

#[tokio::test]
async fn row_limit_truncates() {
    let f = fixture(EnvTag::None);
    let mut r = req(&f, "with recursive c(x) as (select 1 union all select x+1 from c where x < 5000) select x from c");
    r.row_limit = Some(250);
    let job = started(f.engine.run(r).unwrap());
    let evs = wait_job(&f, &job).await;
    let info = evs
        .iter()
        .find_map(|e| match e {
            JobEvent::StatementFinished { result, .. } => result.clone(),
            _ => None,
        })
        .unwrap();
    assert_eq!(info.total_rows, 250);
    assert!(info.truncated);

    // Exactly at the limit is not truncated.
    let mut r = req(&f, "select 1 union all select 2");
    r.row_limit = Some(2);
    let job = started(f.engine.run(r).unwrap());
    let evs = wait_job(&f, &job).await;
    let info = evs
        .iter()
        .find_map(|e| match e {
            JobEvent::StatementFinished { result, .. } => result.clone(),
            _ => None,
        })
        .unwrap();
    assert_eq!(info.total_rows, 2);
    assert!(!info.truncated);
}

#[tokio::test]
async fn manual_commit_opens_a_transaction_until_commit_or_rollback() {
    let f = fixture(EnvTag::None);
    let run = |sql: &str| RunRequest { confirmed: true, ..req(&f, sql) };
    let job = started(f.engine.run(run("create table t (a int)")).unwrap());
    wait_job(&f, &job).await;
    f.engine.set_manual_commit("tab1", true);
    let job = started(f.engine.run(run("insert into t values (1)")).unwrap());
    let evs = wait_job(&f, &job).await;
    assert!(evs.iter().any(|e| matches!(e, JobEvent::JobFinished { in_transaction: true, .. })), "{evs:?}");
    assert!(f.engine.in_transaction(&f.conn_id, "tab1"));
    // Reads don't open one; Rollback undoes the insert.
    assert!(!f.engine.end_transaction(&f.conn_id, "tab1", false).await.unwrap());
    let count = |f: &Fixture| {
        let ws = f.engine.clone();
        let id = f.conn_id.clone();
        async move {
            let s = ws.session_for_tests(&id).await.unwrap();
            let c = s.execute(databrain_connector_core::Statement::internal("select * from t"), ExecOptions::default()).await.unwrap().collect().await.unwrap();
            c.batches.iter().map(|b| b.num_rows()).sum::<usize>()
        }
    };
    assert_eq!(count(&f).await, 0);
    // Commit keeps it.
    let job = started(f.engine.run(run("insert into t values (2)")).unwrap());
    wait_job(&f, &job).await;
    assert!(!f.engine.end_transaction(&f.conn_id, "tab1", true).await.unwrap());
    assert_eq!(count(&f).await, 1);
    // Auto-commit again: no transaction is left open.
    f.engine.set_manual_commit("tab1", false);
    let job = started(f.engine.run(run("insert into t values (3)")).unwrap());
    wait_job(&f, &job).await;
    assert!(!f.engine.in_transaction(&f.conn_id, "tab1"));
}

/// A connection's own idle time and connect timeout win over the global
/// settings; `0` minutes keeps its sessions open.
#[tokio::test]
async fn per_connection_idle_time_and_connect_timeout() {
    let f = fixture(EnvTag::None);
    let set = |k: &str, v: Option<&str>| {
        let mut p = f.ws.get_connection(&f.conn_id).unwrap();
        match v {
            Some(v) => p.config.options.insert(k.into(), v.into()),
            None => p.config.options.remove(k),
        };
        f.ws.save_connection(p).unwrap();
    };
    let open = |f: &Fixture| {
        let (e, id) = (f.engine.clone(), f.conn_id.clone());
        async move { e.session_for_tests(&id).await.unwrap() }
    };
    drop(open(&f).await);
    set(databrain_connector_core::IDLE_DISCONNECT_OPTION, Some("0"));
    assert_eq!(f.engine.close_idle_with(Some(Duration::ZERO)), 0, "0 = never for this connection");
    set(databrain_connector_core::IDLE_DISCONNECT_OPTION, Some("30"));
    assert_eq!(f.engine.close_idle_with(Some(Duration::ZERO)), 0, "its own 30 minutes, not the global zero");
    set(databrain_connector_core::IDLE_DISCONNECT_OPTION, None);
    assert_eq!(f.engine.close_idle_with(None), 0, "global: never");
    assert_eq!(f.engine.close_idle_with(Some(Duration::ZERO)), 1, "global applies without its own");

    let mut cfg = f.ws.get_connection(&f.conn_id).unwrap().config;
    assert_eq!(f.engine.connect_timeout_for(&cfg), f.engine.connect_timeout());
    cfg.options.insert(databrain_connector_core::CONNECT_TIMEOUT_OPTION.into(), "90".into());
    assert_eq!(f.engine.connect_timeout_for(&cfg), Duration::from_secs(90));
    cfg.options.insert(databrain_connector_core::CONNECT_TIMEOUT_OPTION.into(), "1".into());
    assert_eq!(f.engine.connect_timeout_for(&cfg), Duration::from_secs(3), "kept within 3–600");
}

/// A load's or export's session its owner didn't close goes at the next
/// sweep even when sessions never close when idle; a tab's stays, and one
/// still in use stays.
#[tokio::test]
async fn left_over_one_off_sessions_close_at_the_next_sweep() {
    let f = fixture(EnvTag::None);
    let keys = |f: &Fixture| {
        let mut v: Vec<String> = f.engine.sessions.lock().keys().map(|(_, t)| t.clone()).collect();
        v.sort();
        v
    };
    let tab = SessionRole::Tab("tab1".into()).key();
    let load = SessionRole::Load("l1".into()).key();
    let export = SessionRole::Export("e1".into()).key();
    drop(f.engine.session(&f.conn_id, &tab).await.unwrap());
    drop(f.engine.session(&f.conn_id, &load).await.unwrap());
    let held = f.engine.session(&f.conn_id, &export).await.unwrap();
    assert_eq!(f.engine.close_idle_with(None), 1, "never idle-closes, but the load's goes");
    assert_eq!(keys(&f), vec![export.clone(), tab.clone()]);
    drop(held);
    assert_eq!(f.engine.close_idle_with(None), 1, "the export's, once nobody uses it");
    assert_eq!(keys(&f), vec![tab]);
}

#[tokio::test]
async fn idle_sessions_close_but_not_mid_transaction() {
    let f = fixture(EnvTag::None);
    let job = started(f.engine.run(req(&f, "select 1")).unwrap());
    wait_job(&f, &job).await;
    assert!(f.engine.connected_ids().contains(&f.conn_id));
    assert_eq!(f.engine.close_idle(Duration::from_secs(3600)), 0, "recently used");
    assert_eq!(f.engine.close_idle(Duration::ZERO), 1);
    assert!(f.engine.connected_ids().is_empty());
    // An open transaction keeps the session (and its uncommitted rows).
    let job = started(f.engine.run(req(&f, "begin")).unwrap());
    wait_job(&f, &job).await;
    assert_eq!(f.engine.close_idle(Duration::ZERO), 0);
    let job = started(f.engine.run(req(&f, "rollback")).unwrap());
    wait_job(&f, &job).await;
    assert_eq!(f.engine.close_idle(Duration::ZERO), 1);
    // Setting: minutes, 0 = never.
    assert_eq!(f.engine.idle_disconnect(), Some(Duration::from_secs(IDLE_DISCONNECT_DEFAULT_MINUTES * 60)));
    f.ws.set_setting(IDLE_DISCONNECT_SETTING, &serde_json::json!(0)).unwrap();
    assert_eq!(f.engine.idle_disconnect(), None);
}

#[tokio::test]
async fn error_stops_script_with_offset() {
    let f = fixture(EnvTag::None);
    let mut r = req(&f, "select 1;\nselec 2;\nselect 3;");
    r.base_offset = 100;
    let job = started(f.engine.run(r).unwrap());
    let evs = wait_job(&f, &job).await;
    let failed = evs
        .iter()
        .find_map(|e| match e {
            JobEvent::StatementFailed { index, statement_start, error, .. } => Some((*index, *statement_start, error.kind.clone())),
            _ => None,
        })
        .unwrap();
    assert_eq!(failed, (1, 110, "query".to_string()));
    assert!(!evs.iter().any(|e| matches!(e, JobEvent::StatementStarted { index: 2, .. })));
    assert!(matches!(evs.last(), Some(JobEvent::JobFinished { status: RunStatus::Error, .. })));
}

#[tokio::test]
async fn cancel_long_query() {
    let f = fixture(EnvTag::None);
    let job = started(f.engine.run(req(&f, "with recursive c(x) as (select 1 union all select x+1 from c) select count(*) from c")).unwrap());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(f.engine.cancel(&job));
    let evs = wait_job(&f, &job).await;
    assert!(matches!(evs.last(), Some(JobEvent::JobFinished { status: RunStatus::Cancelled, .. })));
    // Tab session still works afterwards.
    let job = started(f.engine.run(req(&f, "select 42")).unwrap());
    let evs = wait_job(&f, &job).await;
    assert!(matches!(evs.last(), Some(JobEvent::JobFinished { status: RunStatus::Success, .. })));
}

/// Runs started at the same moment on one tab: exactly one starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_run_per_tab_even_when_started_at_once() {
    let f = fixture(EnvTag::None);
    let slow = "with recursive c(x) as (select 1 union all select x+1 from c where x < 3000000) select count(*) from c";
    for _ in 0..5 {
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let tasks: Vec<_> = (0..8)
            .map(|_| {
                let (engine, r, b) = (f.engine.clone(), req(&f, slow), barrier.clone());
                tokio::task::spawn_blocking(move || {
                    b.wait();
                    engine.run(r)
                })
            })
            .collect();
        let mut ids = vec![];
        for t in tasks {
            if let Ok(RunResponse::Started { job_id, .. }) = t.await.unwrap() {
                ids.push(job_id);
            }
        }
        assert_eq!(ids.len(), 1, "{ids:?}");
        f.engine.cancel(&ids[0]);
        wait_job(&f, &ids[0]).await;
    }
}

#[tokio::test]
async fn safety_confirmation() {
    let f = fixture(EnvTag::Prod);
    // A read runs without asking. Waited for, not slept on: on a slow runner
    // it was still running and the confirmed run below found the tab busy.
    let first = started(f.engine.run(req(&f, "select 1")).unwrap());
    wait_job(&f, &first).await;
    match f.engine.run(req(&f, "create table x(a int); delete from x")).unwrap() {
        RunResponse::NeedsConfirmation { reasons, .. } => {
            assert_eq!(reasons.len(), 2, "{reasons:?}");
        }
        other => panic!("{other:?}"),
    }
    let mut r = req(&f, "create table x(a int); delete from x");
    r.confirmed = true;
    let job = started(f.engine.run(r).unwrap());
    let evs = wait_job(&f, &job).await;
    assert!(matches!(evs.last(), Some(JobEvent::JobFinished { status: RunStatus::Success, .. })));
}

/// Production asks before admin and server-wide statements too, not only
/// DML and DDL; reads, transaction control and harmless USE/SET don't ask.
#[test]
fn prod_confirmation_covers_admin_statements() {
    use ConnectorKind::*;
    let profile = |kind| {
        let mut c = ConnectionConfig::new(kind, AuthMethod::None);
        c.host = Some("h".into());
        ConnectionProfile {
            id: "c".into(),
            name: "Prod".into(),
            config: c,
            color: None,
            env: EnvTag::Prod,
            folder_id: None,
            has_secret: false,
            ai_policy: Default::default(),
            created_at: 0,
            updated_at: 0,
        }
    };
    let asks = |kind, sql: &str| {
        let p = profile(kind);
        let plan: Vec<PlannedStatement> = databrain_connector_core::sql::split_statements(sql, kind)
            .into_iter()
            .enumerate()
            .map(|(index, s)| PlannedStatement {
                index,
                checked: databrain_connector_core::Checked::new(s.sql, kind),
                start: s.start,
                end: s.end,
                combined: false,
            })
            .collect();
        !QueryEngine::safety_reasons(&p, &plan).is_empty()
    };
    for (kind, sql) in [
        (Mysql, "KILL 42"),
        (Mysql, "SHUTDOWN"),
        (Mysql, "FLUSH TABLES WITH READ LOCK"),
        (Mysql, "SET GLOBAL max_connections = 1"),
        (Mysql, "SET @@global.read_only = 0"),
        (Mssql, "RESTORE DATABASE d FROM DISK = 'x.bak'"),
        (Mssql, "SHUTDOWN WITH NOWAIT"),
        (Postgres, "VACUUM FULL orders"),
        (Postgres, "REFRESH MATERIALIZED VIEW mv"),
        (Postgres, "SET default_transaction_read_only = off"),
        (Postgres, "select 1; CHECKPOINT"),
        (Postgres, "delete from t where id = 1"),
        (Postgres, "frobnicate"),
    ] {
        assert!(asks(kind, sql), "{kind:?}: {sql} must ask on production");
    }
    for (kind, sql) in [
        (Postgres, "select * from t"),
        (Postgres, "begin; select 1; commit"),
        (Postgres, "set search_path = app"),
        (Mysql, "use shop"),
        (Mysql, "set time_zone = '+00:00'"),
    ] {
        assert!(!asks(kind, sql), "{kind:?}: {sql} should run without asking");
    }
}

/// Refresh signs in again: the metadata session and idle tabs close, a
/// tab mid-transaction (or with a running statement) keeps its session.
#[tokio::test]
async fn reconnect_closes_metadata_and_idle_tabs_only() {
    let f = fixture(EnvTag::None);
    f.engine.list_schemas(&f.conn_id).await.unwrap();
    let job = started(f.engine.run(req(&f, "select 1")).unwrap());
    wait_job(&f, &job).await;
    let keys = |f: &Fixture| {
        let mut v: Vec<String> = f.engine.sessions.lock().keys().map(|(_, t)| t.clone()).collect();
        v.sort();
        v
    };
    assert_eq!(keys(&f), vec![meta_tab(), "tab1".to_string()]);
    assert_eq!(f.engine.reconnect(&f.conn_id), 2);
    assert!(f.engine.connected_ids().is_empty());
    // The next catalog call reconnects on its own.
    f.engine.list_schemas(&f.conn_id).await.unwrap();
    let job = started(f.engine.run(req(&f, "begin")).unwrap());
    wait_job(&f, &job).await;
    assert_eq!(f.engine.reconnect(&f.conn_id), 1, "only the metadata session");
    assert_eq!(keys(&f), vec!["tab1".to_string()]);
    assert!(f.engine.in_transaction(&f.conn_id, "tab1"));
    let job = started(f.engine.run(req(&f, "rollback")).unwrap());
    wait_job(&f, &job).await;
    assert_eq!(f.engine.reconnect("other-connection"), 0);
    assert_eq!(f.engine.reconnect(&f.conn_id), 1);
}

/// A credential store that blocks (the OS keychain waiting on a permission
/// prompt): connecting fails within the connect time limit with a message
/// that says so, and the runtime keeps serving meanwhile.
#[tokio::test]
async fn blocked_credential_store_times_out_with_a_message() {
    struct Slow;
    impl SecretStore for Slow {
        fn get(&self, _: &databrain_auth::SecretRef) -> std::result::Result<Option<SecretString>, databrain_auth::AuthError> {
            std::thread::sleep(Duration::from_secs(8));
            Ok(None)
        }
        fn set(&self, _: &databrain_auth::SecretRef, _: &SecretString) -> std::result::Result<(), databrain_auth::AuthError> {
            Ok(())
        }
        fn delete(&self, _: &databrain_auth::SecretRef) -> std::result::Result<(), databrain_auth::AuthError> {
            Ok(())
        }
    }
    let f = fixture_with_store(EnvTag::None, Arc::new(Slow));
    f.ws.set_setting("connect_timeout_secs", &serde_json::json!(3)).unwrap();
    let mut p = f.ws.get_connection(&f.conn_id).unwrap();
    p.config.auth = AuthMethod::Password { user: "u".into() };
    f.ws.save_connection(p).unwrap();
    let started = Instant::now();
    let other = tokio::spawn(async { 1 + 1 });
    let e = f.engine.session_for_tests(&f.conn_id).await.err().expect("times out");
    assert!(e.message.contains("credential store") && e.message.contains("keychain"), "{}", e.message);
    assert!(started.elapsed() < Duration::from_secs(7), "{:?}", started.elapsed());
    assert_eq!(other.await.unwrap(), 2, "the runtime was not blocked");
}

#[tokio::test]
async fn metadata_and_close_tab() {
    let f = fixture(EnvTag::None);
    let job = started(f.engine.run(req(&f, "create table users(id integer primary key); select * from users")).unwrap());
    wait_job(&f, &job).await;
    let schemas = f.engine.list_schemas(&f.conn_id).await.unwrap();
    assert_eq!(schemas[0].name, "main");
    let objs = f.engine.list_objects(&f.conn_id, "main").await.unwrap();
    assert_eq!(objs[0].name, "users");
    let d = f.engine.describe(&f.conn_id, "main", "users").await.unwrap();
    assert!(d.columns[0].is_primary_key);
    assert!(f.engine.connected_ids().contains(&f.conn_id));
    let before = f.engine.outputs().for_tab("tab1");
    assert_eq!(before[0].sql, "select * from users");
    f.engine.close_tab("tab1");
    assert!(f.engine.results().get(&before[0].result_id).is_err());
    f.engine.disconnect(&f.conn_id);
    assert!(f.engine.connected_ids().is_empty());
}

/// "Check with database" sends `EXPLAIN <sql>`: a read is checked, what
/// isn't one (a write, two statements) is refused before anything is sent.
#[tokio::test]
async fn check_sql_takes_reads_only() {
    let f = fixture(EnvTag::None);
    let job = started(f.engine.run(req(&f, "create table t (a int)")).unwrap());
    wait_job(&f, &job).await;
    assert!(f.engine.check_sql(&f.conn_id, "select a from t").await.unwrap());
    assert!(f.engine.check_sql(&f.conn_id, "select nope from t").await.is_err());
    for sql in ["drop table t", "select 1; drop table t", "insert into t values (1)"] {
        let e = f.engine.check_sql(&f.conn_id, sql).await.unwrap_err();
        assert!(e.kind == "invalid" && e.message.contains("Only queries that read"), "{sql}: {}", e.message);
    }
    assert!(f.engine.check_sql(&f.conn_id, "select a from t").await.unwrap(), "t is still there");
}

/// A read-only connection runs reads only, for every origin and even when
/// confirmed (jobs and the AI confirm their runs): writes, transactions
/// and session statements could make it writable.
#[tokio::test]
async fn read_only_connections_refuse_everything_but_reads() {
    let f = fixture(EnvTag::Dev);
    let id = started(f.engine.run(RunRequest { confirmed: true, ..req(&f, "create table t (a int); insert into t values (1)") }).unwrap());
    wait_job(&f, &id).await;
    let mut p = f.ws.get_connection(&f.conn_id).unwrap();
    p.config.read_only = true;
    f.ws.save_connection(p).unwrap();
    f.engine.disconnect(&f.conn_id);
    for origin in [Origin::User, Origin::Ai, Origin::Mcp, Origin::Job] {
        for sql in ["delete from t", "drop table t", "select 1; insert into t values (2)", "begin", "pragma query_only = off", "attach 'x.db' as x"] {
            let e = f.engine.run(RunRequest { confirmed: true, origin, tab_id: format!("ro-{}", origin.as_str()), ..req(&f, sql) }).unwrap_err();
            assert!(e.message.contains("read-only") && e.message.contains("was not run"), "{origin:?} {sql}: {}", e.message);
        }
    }
    let id = started(f.engine.run(req(&f, "select count(*) from t")).unwrap());
    let evs = wait_job(&f, &id).await;
    assert!(evs.iter().any(|e| matches!(e, JobEvent::StatementFinished { result: Some(r), .. } if r.total_rows == 1)), "{evs:?}");
}

/// The table explorer's sample runs one read, and only that, even when
/// confirmed: a `;` typed in its `where` box can't start a write, and the
/// read is in the history as the explorer's.
#[tokio::test]
async fn explorer_runs_one_read_only() {
    let f = fixture(EnvTag::Dev);
    let id = started(f.engine.run(RunRequest { confirmed: true, ..req(&f, "create table t (a int); insert into t values (1)") }).unwrap());
    wait_job(&f, &id).await;
    let explorer = |sql: &str| RunRequest { origin: Origin::Explorer, confirmed: true, tab_id: "table:t".into(), ..req(&f, sql) };
    for sql in [
        "SELECT *\nFROM t\nWHERE 1=1; delete from t where a > 0\nLIMIT 100;",
        "SELECT *\nFROM t\nWHERE 1=1; update t set a = 2 where a > 0\nLIMIT 100;",
        "SELECT *\nFROM t\nWHERE a = 1; -- paid only\nLIMIT 100;",
        "delete from t",
        "pragma query_only = off",
    ] {
        let e = f.engine.run(explorer(sql)).unwrap_err();
        assert!(e.message.contains("one read only"), "{sql}: {}", e.message);
    }
    let id = started(f.engine.run(explorer("SELECT *\nFROM t\nWHERE a = 1 -- the first\nLIMIT 100;")).unwrap());
    let evs = wait_job(&f, &id).await;
    assert!(evs.iter().any(|e| matches!(e, JobEvent::StatementFinished { result: Some(r), .. } if r.total_rows == 1)), "{evs:?}");
    let id = started(f.engine.run(req(&f, "select count(*) from t")).unwrap());
    let evs = wait_job(&f, &id).await;
    assert!(evs.iter().any(|e| matches!(e, JobEvent::StatementFinished { result: Some(r), .. } if r.total_rows == 1)), "nothing was deleted: {evs:?}");
    let origins: Vec<Origin> = f.ws.list_history(&Default::default()).unwrap().into_iter().map(|h| h.origin).collect();
    assert!(origins.contains(&Origin::Explorer), "{origins:?}");
}

/// A statement's stored result is kept only when it finished: an error, a
/// stream that ends without `Done` and an abandoned read all remove it.
#[tokio::test]
async fn unfinished_statement_results_are_removed_from_the_store() {
    use databrain_connector_core::arrow::array::{Int64Array, RecordBatch};
    use databrain_connector_core::arrow::datatypes::{DataType, Field, Schema};
    use databrain_connector_core::{ExecSummary, QueryStream, StreamEvent};
    let f = fixture(EnvTag::Dev);
    let r = req(&f, "select 1");
    let profile = f.ws.get_connection(&f.conn_id).unwrap();
    let stmt = f.engine.plan(&profile, "select 1").remove(0);
    let schema = Arc::new(Schema::new(vec![Field::new("a", DataType::Int64, false)]));
    let batch = RecordBatch::try_new(schema.clone(), vec![Arc::new(Int64Array::from(vec![1, 2]))]).unwrap();
    // `end`: how the stream ends after a schema and a batch.
    let run = |job: &'static str, end: Option<std::result::Result<StreamEvent, ConnectorError>>| {
        let (tx, stream) = QueryStream::channel(8);
        let (schema, batch) = (schema.clone(), batch.clone());
        tokio::spawn(async move {
            tx.send(StreamEvent::Schema(schema)).await;
            tx.send(StreamEvent::Batch(batch)).await;
            match end {
                Some(Ok(ev)) => {
                    tx.send(ev).await;
                }
                Some(Err(e)) => {
                    tx.send_err(e).await;
                }
                None => {} // dropped: the stream ends without Done
            }
        });
        let (engine, r, stmt) = (f.engine.clone(), r.clone(), stmt.clone());
        async move {
            engine.collect_stream(job, &r, &stmt, None, CancellationToken::new(), stream, &mut crate::trace::Clock::off(), Instant::now(), None, None).await
        }
    };

    let ok = run("done", Some(Ok(StreamEvent::Done(ExecSummary::default())))).await.unwrap();
    assert_eq!(ok.result.unwrap().total_rows, 2);
    assert!(f.engine.results().contains("done:0"), "a finished result stays");

    let e = run("early", None).await.err().unwrap();
    assert_eq!(e.kind, "internal");
    assert!(!f.engine.results().contains("early:0"), "a stream that ends without Done leaves nothing");

    assert!(run("failed", Some(Err(ConnectorError::internal("boom")))).await.is_err());
    assert!(!f.engine.results().contains("failed:0"), "an error leaves nothing");

    // Read stops half way (the future is dropped).
    let (tx, stream) = QueryStream::channel(8);
    tx.send(StreamEvent::Schema(schema.clone())).await;
    let engine = f.engine.clone();
    let (r2, s2) = (r.clone(), stmt.clone());
    let reading = tokio::spawn(async move {
        engine.collect_stream("dropped", &r2, &s2, None, CancellationToken::new(), stream, &mut crate::trace::Clock::off(), Instant::now(), None, None).await
    });
    for _ in 0..100 {
        if f.engine.results().contains("dropped:0") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(f.engine.results().contains("dropped:0"));
    reading.abort();
    let _ = reading.await;
    assert!(!f.engine.results().contains("dropped:0"), "an abandoned read leaves nothing");
    drop(tx);
}

/// A run whose tab closed while it ran (its statement finished before it
/// saw the cancel) doesn't leave an active output behind; a run of an open
/// tab keeps its output.
#[tokio::test]
async fn outputs_of_a_run_whose_tab_closed_are_freed() {
    let f = fixture(EnvTag::Dev);
    let profile = f.ws.get_connection(&f.conn_id).unwrap();
    let run = |tab: &str, close: bool| {
        let r = RunRequest { tab_id: tab.into(), ..req(&f, "select 1 as a") };
        let plan = f.engine.plan(&profile, &r.sql);
        let job = format!("job-{tab}");
        f.engine.jobs.lock().insert(
            job.clone(),
            JobHandle {
                connection_id: String::new(),
                tab_id: tab.into(),
                session_key: tab.into(),
                cancel: CancellationToken::new(),
                tab_closed: false,
                run: None,
            },
        );
        if close {
            f.engine.close_tab(tab);
            let jobs = f.engine.jobs.lock();
            let j = &jobs[&job];
            assert!(j.tab_closed && j.cancel.is_cancelled());
        }
        // The statement runs as if the cancel came too late.
        f.engine.clone().run_job(job, r, plan, CancellationToken::new(), None, Default::default())
    };

    run("open", false).await;
    let open = f.engine.outputs().for_tab("open");
    assert_eq!(open.len(), 1);
    assert!(open[0].active && f.engine.results().contains(&open[0].result_id));

    run("closed", true).await;
    assert!(f.engine.outputs().for_tab("closed").is_empty(), "no active output for a closed tab");
    let freed = f.engine.outputs().list().into_iter().find(|o| o.tab_id == "closed").unwrap();
    assert_eq!(freed.state, OutputState::Evicted);
    assert!(!freed.active && !f.engine.results().contains(&freed.result_id));
}

/// A load's before/after SQL can't control the transaction: a `COMMIT` in
/// it would keep a dry run's sample rows (and their deletes, in Sync mode).
/// Plain SQL runs inside the load's transaction, and a dry run keeps nothing.
#[tokio::test]
async fn load_sql_that_controls_the_transaction_is_refused() {
    use databrain_connector_core::arrow::array::Int64Array;
    use databrain_connector_core::arrow::datatypes::{DataType, Field, Schema};
    let f = fixture(EnvTag::Dev);
    let s = f.engine.session_for_tests(&f.conn_id).await.unwrap();
    s.execute(databrain_connector_core::Statement::internal("create table t (id integer)"), Default::default()).await.unwrap().collect().await.unwrap();
    let schema = Arc::new(Schema::new(vec![Field::new("id", DataType::Int64, true)]));
    let batch = databrain_connector_core::arrow::record_batch::RecordBatch::try_new(schema.clone(), vec![Arc::new(Int64Array::from(vec![1, 2, 3]))]).unwrap();
    let rows = crate::load::LoadRows { schema, batches: vec![batch] };
    let spec = |before: Option<&str>, after: Option<&str>| crate::load::LoadSpec {
        table: "t".into(),
        before_sql: before.map(str::to_string),
        after_sql: after.map(str::to_string),
        ..Default::default()
    };
    let count = || async {
        let s = f.engine.session_for_tests(&f.conn_id).await.unwrap();
        databrain_connector_core::query_text(&*s, "select count(*) from t").await.unwrap()[0][0].clone().unwrap()
    };
    for (b, a) in [(None, Some("COMMIT")), (Some("begin"), None), (None, Some("select 1;\nrollback"))] {
        let e = f.engine.load_rows(&rows, &f.conn_id, "l", &spec(b, a), &Default::default(), &crate::load::NoLoadObserver).await.unwrap_err();
        assert!(e.message.contains("can't control the transaction"), "{b:?} {a:?}: {}", e.message);
        let dry = f.engine.dry_run_load(Some(&rows), None, &f.conn_id, "d", &spec(b, a)).await;
        assert!(!dry.ok && dry.checks.iter().any(|c| c.message.as_deref().is_some_and(|m| m.contains("can't control the transaction"))), "{dry:?}");
    }
    assert_eq!(count().await, "0", "nothing was written");
    // Plain before/after SQL: the dry run runs it in a transaction and keeps nothing.
    let dry = f.engine.dry_run_load(Some(&rows), None, &f.conn_id, "d", &spec(Some("select 1"), Some("update t set id = id"))).await;
    assert!(dry.ok && dry.method == "transaction", "{dry:?}");
    assert_eq!(count().await, "0", "the dry run rolled back");
    let r = f
        .engine
        .load_rows(&rows, &f.conn_id, "l", &spec(None, Some("update t set id = id + 10")), &Default::default(), &crate::load::NoLoadObserver)
        .await
        .unwrap();
    assert_eq!(r.rows, 3);
    assert_eq!(count().await, "3");
}

/// A load, and a load's dry run in a transaction, move the connection's
/// write count ("Run the join only" then reads its parts again), and
/// leave no write going on once they end; a refused load too.
#[tokio::test]
async fn loads_mark_their_connection_written() {
    use databrain_connector_core::arrow::array::Int64Array;
    use databrain_connector_core::arrow::datatypes::{DataType, Field, Schema};
    let f = fixture(EnvTag::Dev);
    let s = f.engine.session_for_tests(&f.conn_id).await.unwrap();
    s.execute(databrain_connector_core::Statement::internal("create table t (id integer)"), Default::default()).await.unwrap().collect().await.unwrap();
    let schema = Arc::new(Schema::new(vec![Field::new("id", DataType::Int64, true)]));
    let batch = databrain_connector_core::arrow::record_batch::RecordBatch::try_new(schema.clone(), vec![Arc::new(Int64Array::from(vec![1, 2]))]).unwrap();
    let rows = crate::load::LoadRows { schema, batches: vec![batch] };
    let spec = crate::load::LoadSpec { table: "t".into(), ..Default::default() };
    let state = || f.engine.workspace().write_state(&f.conn_id, databrain_workspace::now_ms()).unwrap();
    let (before, _) = state();
    f.engine.load_rows(&rows, &f.conn_id, "l", &spec, &Default::default(), &crate::load::NoLoadObserver).await.unwrap();
    let (after_load, writing) = state();
    assert!(after_load > before && !writing, "{before} -> {after_load}");
    let dry = f.engine.dry_run_load(Some(&rows), None, &f.conn_id, "d", &spec).await;
    assert!(dry.ok && dry.method == "transaction", "{dry:?}");
    let (after_dry, writing) = state();
    assert!(after_dry > after_load && !writing);
    // Refused before writing: still marked (the mark is taken first), never left going on.
    let bad = crate::load::LoadSpec { table: "t".into(), after_sql: Some("COMMIT".into()), ..Default::default() };
    assert!(f.engine.load_rows(&rows, &f.conn_id, "l", &bad, &Default::default(), &crate::load::NoLoadObserver).await.is_err());
    assert!(!state().1);
}

/// Every failed load says whether it kept nothing (what decides a job
/// step's retry): yes when it failed before writing or its one transaction
/// was rolled back; no when its before/after SQL may commit on its own.
#[tokio::test]
async fn failed_loads_say_whether_they_kept_nothing() {
    use databrain_connector_core::arrow::array::Int64Array;
    use databrain_connector_core::arrow::datatypes::{DataType, Field, Schema};
    #[derive(Default)]
    struct Failed(parking_lot::Mutex<Vec<bool>>);
    impl crate::load::LoadObserver for Failed {
        fn event(&self, e: crate::load::LoadEvent) {
            if let crate::load::LoadEvent::Failed { kept_nothing } = e {
                self.0.lock().push(kept_nothing);
            }
        }
    }
    let f = fixture(EnvTag::Dev);
    let s = f.engine.session_for_tests(&f.conn_id).await.unwrap();
    s.execute(databrain_connector_core::Statement::internal("create table t (id integer)"), Default::default()).await.unwrap().collect().await.unwrap();
    let schema = Arc::new(Schema::new(vec![Field::new("id", DataType::Int64, true)]));
    let batch = databrain_connector_core::arrow::record_batch::RecordBatch::try_new(schema.clone(), vec![Arc::new(Int64Array::from(vec![1, 2, 3]))]).unwrap();
    let rows = crate::load::LoadRows { schema, batches: vec![batch] };
    let count = || async {
        let s = f.engine.session_for_tests(&f.conn_id).await.unwrap();
        databrain_connector_core::query_text(&*s, "select count(*) from t").await.unwrap()[0][0].clone().unwrap()
    };
    let (fx, rows) = (&f, &rows);
    let load = |spec: crate::load::LoadSpec| async move {
        let obs = Failed::default();
        let r = fx.engine.load_rows(rows, &fx.conn_id, "l", &spec, &Default::default(), &obs).await;
        (r, obs.0.into_inner())
    };
    let spec = |table: &str, after: Option<&str>| crate::load::LoadSpec {
        table: table.into(),
        after_sql: after.map(str::to_string),
        create_table: false,
        ..Default::default()
    };
    // Rolled back as a whole: kept nothing.
    let (r, sent) = load(spec("t", Some("update no_such_table set id = 1"))).await;
    assert!(r.unwrap_err().message.contains("rolled back"));
    assert_eq!(sent, [true]);
    assert_eq!(count().await, "0");
    // Before SQL that may commit on its own (classified Other): it can't say so.
    let mut maybe = spec("t", Some("update no_such_table set id = 1"));
    maybe.before_sql = Some("vacuum".into());
    let (r, sent) = load(maybe).await;
    assert!(r.is_err());
    assert_eq!(sent, [false]);
    // Failed before writing (the table is missing and not created): kept nothing.
    let (r, sent) = load(spec("missing", None)).await;
    assert!(r.is_err());
    assert_eq!(sent, [true]);
    // A load that succeeds sends no failure.
    let (r, sent) = load(spec("t", None)).await;
    assert_eq!(r.unwrap().rows, 3);
    assert!(sent.is_empty());
}

/// Stop right after a load's first INSERT (a hook on its progress, so not
/// a matter of timing): it fails as cancelled, says it kept nothing (the
/// job's retry and incremental mark go by it), and the table keeps the rows
/// it had; the same while a Merge stages its rows.
#[tokio::test]
async fn a_load_stopped_after_its_first_batch_keeps_nothing() {
    use databrain_connector_core::arrow::array::{Int64Array, StringArray};
    use databrain_connector_core::arrow::datatypes::{DataType, Field, Schema};
    struct StopAfterFirst {
        cancel: databrain_connector_core::CancellationToken,
        failed: parking_lot::Mutex<Vec<bool>>,
        batches: parking_lot::Mutex<u64>,
    }
    impl crate::load::LoadObserver for StopAfterFirst {
        fn event(&self, e: crate::load::LoadEvent) {
            match e {
                crate::load::LoadEvent::Progress { done, .. } if done > 0 => {
                    *self.batches.lock() += 1;
                    self.cancel.cancel();
                }
                crate::load::LoadEvent::Failed { kept_nothing } => self.failed.lock().push(kept_nothing),
                _ => {}
            }
        }
    }
    let f = fixture(EnvTag::Dev);
    let s = f.engine.session_for_tests(&f.conn_id).await.unwrap();
    s.execute(databrain_connector_core::Statement::internal("create table t (id integer, v text)"), Default::default()).await.unwrap().collect().await.unwrap();
    s.execute(databrain_connector_core::Statement::internal("insert into t values (1, 'kept')"), Default::default()).await.unwrap().collect().await.unwrap();
    let schema = Arc::new(Schema::new(vec![Field::new("id", DataType::Int64, true), Field::new("v", DataType::Utf8, true)]));
    let n = 1000i64;
    let batch = databrain_connector_core::arrow::record_batch::RecordBatch::try_new(
        schema.clone(),
        vec![Arc::new(Int64Array::from_iter_values(10..10 + n)), Arc::new(StringArray::from_iter_values((0..n).map(|i| format!("new {i}"))))],
    )
    .unwrap();
    let rows = crate::load::LoadRows { schema, batches: vec![batch] };
    use databrain_workspace::LoadMode;
    for mode in [LoadMode::Append, LoadMode::Truncate, LoadMode::Merge] {
        let obs = StopAfterFirst { cancel: Default::default(), failed: Default::default(), batches: Default::default() };
        let spec = crate::load::LoadSpec { table: "t".into(), mode, key_columns: vec!["id".into()], batch_rows: Some(1), ..Default::default() };
        let e = f.engine.load_rows(&rows, &f.conn_id, "l", &spec, &obs.cancel, &obs).await.unwrap_err();
        assert_eq!(e.kind, "cancelled", "{mode:?}: {e:?}");
        assert_eq!(*obs.batches.lock(), 1, "{mode:?}: stopped after the first batch");
        assert_eq!(*obs.failed.lock(), [true], "{mode:?}: kept nothing");
        let s = f.engine.session_for_tests(&f.conn_id).await.unwrap();
        let left = databrain_connector_core::query_text(&*s, "select count(*), max(v) from t").await.unwrap();
        assert_eq!(left, vec![vec![Some("1".to_string()), Some("kept".to_string())]], "{mode:?}");
        let stages = databrain_connector_core::query_text(&*s, "select count(*) from sqlite_master where name like 'databrain_stage%'").await.unwrap();
        assert_eq!(stages[0][0].as_deref(), Some("0"), "{mode:?}");
    }
}

/// A load into a production connection asks first, like a run: unconfirmed
/// it writes nothing (code `needs_confirmation`); a dry run doesn't ask;
/// confirmed, it loads. A non-production connection doesn't ask.
#[tokio::test]
async fn load_into_production_needs_confirmation() {
    use databrain_connector_core::arrow::array::Int64Array;
    use databrain_connector_core::arrow::datatypes::{DataType, Field, Schema};
    let schema = Arc::new(Schema::new(vec![Field::new("id", DataType::Int64, true)]));
    let batch = databrain_connector_core::arrow::record_batch::RecordBatch::try_new(schema.clone(), vec![Arc::new(Int64Array::from(vec![1, 2]))]).unwrap();
    let rows = crate::load::LoadRows { schema, batches: vec![batch] };
    for env in [EnvTag::Prod, EnvTag::Dev] {
        let f = fixture(env);
        let s = f.engine.session_for_tests(&f.conn_id).await.unwrap();
        s.execute(databrain_connector_core::Statement::internal("create table t (id integer)"), Default::default()).await.unwrap().collect().await.unwrap();
        let count = || async {
            let s = f.engine.session_for_tests(&f.conn_id).await.unwrap();
            databrain_connector_core::query_text(&*s, "select count(*) from t").await.unwrap()[0][0].clone().unwrap()
        };
        let mut spec = crate::load::LoadSpec { table: "t".into(), ..Default::default() };
        let r = f.engine.load_rows(&rows, &f.conn_id, "l", &spec, &Default::default(), &crate::load::NoLoadObserver).await;
        if env == EnvTag::Prod {
            let e = r.unwrap_err();
            assert_eq!(e.code.as_deref(), Some("needs_confirmation"), "{e:?}");
            assert_eq!(count().await, "0", "nothing was written");
            let dry = f.engine.dry_run_load(Some(&rows), None, &f.conn_id, "d", &spec).await;
            assert!(dry.ok, "a dry run doesn't ask: {dry:?}");
            spec.confirmed = true;
            let r = f.engine.load_rows(&rows, &f.conn_id, "l", &spec, &Default::default(), &crate::load::NoLoadObserver).await.unwrap();
            assert_eq!(r.rows, 2);
        } else {
            assert_eq!(r.unwrap().rows, 2);
        }
        assert_eq!(count().await, "2");
    }
}

/// Plan, Commit/Rollback and runs on a tab wait for whatever holds its
/// session (an edit being applied, an export): the claim is checked and
/// taken under one lock, and freed when its holder ends.
#[tokio::test]
async fn a_claimed_session_refuses_other_work() {
    let f = fixture(EnvTag::Dev);
    let claim = f.engine.claim(&f.conn_id, "tab1", Default::default(), "held").unwrap();
    assert_eq!(f.engine.claim(&f.conn_id, "tab1", Default::default(), "held twice").err().map(|e| e.message).as_deref(), Some("held twice"));
    assert_eq!(f.engine.run(req(&f, "select 1")).err().map(|e| e.kind), Some("busy".to_string()));
    assert_eq!(f.engine.explain(&f.conn_id, "tab1", "select 1", false).await.err().map(|e| e.kind), Some("busy".to_string()));
    assert_eq!(f.engine.end_transaction(&f.conn_id, "tab1", true).await.err().map(|e| e.kind), Some("busy".to_string()));
    assert!(f.engine.explain(&f.conn_id, "tab2", "select 1; select 2", false).await.unwrap_err().message.contains("one statement"));
    // Another tab isn't held.
    assert!(f.engine.explain(&f.conn_id, "tab2", "select 1", false).await.is_ok());
    drop(claim);
    assert!(f.engine.jobs.lock().is_empty(), "the claim is freed");
    assert!(f.engine.explain(&f.conn_id, "tab1", "select 1", false).await.is_ok());
    assert!(f.engine.jobs.lock().is_empty(), "explain freed its claim");
    let job = started(f.engine.run(req(&f, "select 1")).unwrap());
    wait_job(&f, &job).await;
}

/// A result stops at the memory a result may keep, even with no row
/// limit: wide rows can't exhaust memory. It says so, and is marked capped.
#[tokio::test]
async fn a_result_stops_at_the_memory_cap() {
    let f = fixture(EnvTag::Dev);
    f.engine.outputs().set_budget(0); // the 16 MB floor: the tabs' 12 MB, 6 MB per result
    let mut r = req(&f, "with recursive n(i) as (select 1 union all select i + 1 from n where i < 400) select i, randomblob(100000) as b from n");
    r.row_limit = None;
    let evs = wait_job(&f, &started(f.engine.run(r).unwrap())).await;
    let (info, notices) = evs
        .iter()
        .find_map(|e| match e {
            JobEvent::StatementFinished { result: Some(r), notices, .. } => Some((r.clone(), notices.clone())),
            _ => None,
        })
        .expect("finished");
    assert!(info.truncated && info.total_rows < 400 && info.total_rows > 0 && info.bytes <= 6 << 20, "{info:?}");
    assert!(notices.iter().any(|n| n.contains("6 MB a result may keep")), "{notices:?}");
}

/// A job step's result that can't move to disk (the disk is low) stays in
/// memory up to the tabs' cap, as before job steps had a budget of their
/// own: it isn't cut at the job budget's smaller share.
#[tokio::test]
async fn a_job_step_refused_by_the_disk_keeps_the_tabs_cap() {
    let f = fixture(EnvTag::Dev);
    let dir = tempfile::tempdir().unwrap();
    f.engine.results().set_spill_root(dir.path().to_path_buf());
    f.engine.outputs().set_budget(0); // 16 MB: jobs 4 MB (a 4 MB result), tabs 12 MB (6 MB a result)
    f.engine.outputs().set_free_disk_probe(Some(Arc::new(|| Some(100))), 1_000);
    let mut r = req(&f, "with recursive n(i) as (select 1 union all select i + 1 from n where i < 400) select i, randomblob(100000) as b from n");
    r.row_limit = None;
    let finished = |evs: Vec<JobEvent>| {
        evs.into_iter()
            .find_map(|e| match e {
                JobEvent::StatementFinished { result: Some(r), notices, .. } => Some((r, notices)),
                _ => None,
            })
            .expect("finished")
    };
    let (tab, _) = finished(wait_job(&f, &started(f.engine.run(r.clone()).unwrap())).await);
    r.tab_id = "job:j1:n1".into();
    let (step, notices) = finished(wait_job(&f, &started(f.engine.run(r).unwrap())).await);
    assert!(step.truncated && !step.on_disk, "{step:?}");
    assert!(notices.iter().any(|n| n.contains("the disk has only")), "{notices:?}");
    // The same rows as a tab keeps (6 MB), more than the job budget's 4 MB would.
    assert_eq!(step.total_rows, tab.total_rows, "{step:?} {tab:?}");
    assert!(step.bytes > 4 << 20, "{step:?}");
}

/// The budget follows the computer's memory: a quarter, between 512 MB and
/// 16 GB; 1 GB when unknown. A result leaves a tenth free, at least 500 MB.
#[test]
fn the_budget_follows_the_computers_memory() {
    use crate::outputs::{auto_budget, free_floor, size_text};
    const GB: u64 = 1 << 30;
    assert_eq!(auto_budget(Some(8 * GB)), (2 * GB) as usize);
    assert_eq!(auto_budget(Some(16 * GB)), (4 * GB) as usize);
    assert_eq!(auto_budget(Some(GB)), 512 << 20, "at least 512 MB");
    assert_eq!(auto_budget(Some(256 * GB)), (16 * GB) as usize, "at most 16 GB");
    assert_eq!(auto_budget(None), GB as usize);
    assert_eq!(free_floor(Some(16 * GB)), 16 * GB / 10);
    assert_eq!(free_floor(Some(2 * GB)), 500 << 20);
    assert_eq!(free_floor(None), 500 << 20);
    assert_eq!((size_text(2 << 30), size_text(1536 << 20), size_text(512 << 20)), ("2 GB".into(), "1.5 GB".into(), "512 MB".into()));
}

fn outcome(evs: &[JobEvent]) -> (databrain_result_store::ResultInfo, Vec<String>) {
    evs.iter()
        .find_map(|e| match e {
            JobEvent::StatementFinished { result: Some(r), notices, .. } => Some((r.clone(), notices.clone())),
            _ => None,
        })
        .expect("finished")
}

/// A script's results share the memory a result may keep: with the budget
/// at its 16 MB floor (8 MB a result), a second ~5 MB result after a first
/// one stops at what's left, at least 4 MB (no spill folder here), while
/// either alone fits.
#[tokio::test]
async fn a_scripts_results_share_the_memory_a_result_may_keep() {
    let f = fixture(EnvTag::Dev);
    f.engine.outputs().set_budget(0);
    let one = "with recursive n(i) as (select 1 union all select i + 1 from n where i < 70000) select i, printf('%040d', i) as s from n";
    let run = |sql: String| {
        let mut r = req(&f, &sql);
        r.row_limit = None;
        r
    };
    let evs = wait_job(&f, &started(f.engine.run(run(one.to_string())).unwrap())).await;
    let (alone, _) = outcome(&evs);
    assert!(!alone.truncated && alone.total_rows == 70000, "alone it fits: {alone:?}");
    let evs = wait_job(&f, &started(f.engine.run(run(format!("{one};\n{one}"))).unwrap())).await;
    let infos: Vec<_> = evs
        .iter()
        .filter_map(|e| match e {
            JobEvent::StatementFinished { result: Some(r), .. } => Some(r.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(infos.len(), 2);
    assert!(!infos[0].truncated && infos[0].total_rows == 70000, "{:?}", infos[0]);
    assert!(infos[1].truncated && infos[1].total_rows < 70000, "the second stops at what's left: {:?}", infos[1]);
    // What's left of the 8 MB, or the 4 MB every result may keep.
    let left = (8usize << 20).saturating_sub(infos[0].bytes).max(4 << 20);
    assert!(infos[1].bytes <= left, "{} > {left}", infos[1].bytes);
}

/// A result stops loading when the computer runs low on free memory, keeping
/// the rows so far and saying why; with memory to spare it loads in full.
#[tokio::test]
async fn a_result_stops_when_free_memory_runs_low() {
    let f = fixture(EnvTag::Dev);
    let sql = "with recursive n(i) as (select 1 union all select i + 1 from n where i < 20000) select i, 'row ' || i as s from n";
    let free = Arc::new(std::sync::atomic::AtomicU64::new(8 << 30));
    let probe = free.clone();
    f.engine.outputs().set_free_memory_probe(Some(Arc::new(move || Some(probe.load(std::sync::atomic::Ordering::Relaxed)))), 500 << 20);
    let mut r = req(&f, sql);
    r.row_limit = None;
    let (info, _) = outcome(&wait_job(&f, &started(f.engine.run(r.clone()).unwrap())).await);
    assert!(!info.truncated && info.total_rows == 20000, "{info:?}");

    free.store(300 << 20, std::sync::atomic::Ordering::Relaxed);
    std::thread::sleep(std::time::Duration::from_millis(250)); // past the 200 ms between reads
    let (info, notices) = outcome(&wait_job(&f, &started(f.engine.run(r).unwrap())).await);
    assert!(info.truncated && info.total_rows > 0 && info.total_rows < 20000, "{info:?}");
    assert!(notices.iter().any(|n| n.contains("low on free memory (300 MB free)")), "{notices:?}");
}

/// Low on free memory, a result moves to disk and keeps loading; only
/// critically low memory (under half the floor) stops it there.
#[tokio::test(flavor = "multi_thread")]
async fn low_memory_moves_a_result_to_disk() {
    let f = fixture(EnvTag::Dev);
    let dir = tempfile::tempdir().unwrap();
    f.engine.results().set_spill_root(dir.path().to_path_buf());
    let sql = "with recursive n(i) as (select 1 union all select i + 1 from n where i < 20000) select i, 'row ' || i as s from n";
    let free = Arc::new(std::sync::atomic::AtomicU64::new(300 << 20)); // under the 500 MB floor
    let probe = free.clone();
    f.engine.outputs().set_free_memory_probe(Some(Arc::new(move || Some(probe.load(std::sync::atomic::Ordering::Relaxed)))), 500 << 20);
    let mut r = req(&f, sql);
    r.row_limit = None;
    let (info, notices) = outcome(&wait_job(&f, &started(f.engine.run(r.clone()).unwrap())).await);
    assert!(info.on_disk && !info.truncated && info.total_rows == 20000, "{info:?} {notices:?}");

    free.store(100 << 20, std::sync::atomic::Ordering::Relaxed); // critically low
    std::thread::sleep(std::time::Duration::from_millis(250));
    let (info, notices) = outcome(&wait_job(&f, &started(f.engine.run(r).unwrap())).await);
    assert!(info.truncated && info.total_rows < 20000, "{info:?}");
    assert!(notices.iter().any(|n| n.contains("low on free memory")), "{notices:?}");
}

/// When the disk where results spill runs low, older results kept on disk
/// that no tab shows are freed (least recently used first) so the new one
/// keeps loading; one a tab still shows is never freed for it, and the new
/// result then stops, saying why.
#[tokio::test(flavor = "multi_thread")]
async fn low_disk_frees_older_results_on_disk() {
    let f = fixture(EnvTag::Dev);
    let dir = tempfile::tempdir().unwrap();
    f.engine.results().set_spill_root(dir.path().to_path_buf());
    let sql = "with recursive n(i) as (select 1 union all select i + 1 from n where i < 20000) select i, 'row ' || i as s from n";
    // Low free memory sends each result to disk.
    f.engine.outputs().set_free_memory_probe(Some(Arc::new(|| Some(300 << 20))), 500 << 20);
    let mut r = req(&f, sql);
    r.row_limit = None;
    let (first, _) = outcome(&wait_job(&f, &started(f.engine.run(r.clone()).unwrap())).await);
    assert!(first.on_disk && first.total_rows == 20000, "{first:?}");
    let first_dir = f.engine.results().spill_dir(&first.id).unwrap();
    assert!(first_dir.exists());
    // The disk is low while the first result's files are there.
    let d = first_dir.clone();
    f.engine.outputs().set_free_disk_probe(Some(Arc::new(move || Some(if d.exists() { 100 } else { 10_000 }))), 1_000);

    // Shown in its tab (the tab's latest result): kept; the new one, in another tab, stops.
    let other = RunRequest { tab_id: "tab2".into(), ..r.clone() };
    let (stopped, notices) = outcome(&wait_job(&f, &started(f.engine.run(other).unwrap())).await);
    assert!(first_dir.exists(), "a result a tab shows isn't freed");
    assert!(stopped.truncated && !stopped.on_disk && stopped.total_rows < 20000, "{stopped:?}");
    // Still in memory, refused a move for the disk: the stop names the disk, not the memory.
    assert!(notices.iter().any(|n| n.contains("the disk has only")), "{notices:?}");
    assert!(!notices.iter().any(|n| n.contains("memory")), "{notices:?}");

    // Run again in the first tab: its earlier result is no longer shown, so it goes.
    let (second, notices) = outcome(&wait_job(&f, &started(f.engine.run(r).unwrap())).await);
    assert!(!first_dir.exists(), "the older result's files are deleted");
    assert!(second.on_disk && !second.truncated && second.total_rows == 20000, "{second:?} {notices:?}");
    let o = f.engine.outputs().by_result(&first.id).unwrap();
    assert_eq!(o.state, crate::outputs::OutputState::Evicted);
}

/// The free memory is read at most every 200 ms while rows load.
#[test]
fn free_memory_is_read_sparingly() {
    let f = fixture(EnvTag::Dev);
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let n = reads.clone();
    f.engine.outputs().set_free_memory_probe(
        Some(Arc::new(move || {
            n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Some(100)
        })),
        500,
    );
    for _ in 0..1000 {
        assert_eq!(f.engine.outputs().low_memory(), Some(100));
    }
    assert_eq!(reads.load(std::sync::atomic::Ordering::Relaxed), 1);
    f.engine.outputs().set_free_memory_probe(None, 0);
    assert_eq!(f.engine.outputs().low_memory(), None, "off");
}

/// A script's statements together stay near the budget: once it is used,
/// each statement may keep 64 KB, not another 4 MB never freed.
#[test]
fn a_scripts_results_stay_near_the_budget() {
    use crate::run::result_memory_cap as cap;
    const MB: usize = 1 << 20;
    assert_eq!(cap(16 * MB, 0), 8 * MB, "half the budget");
    assert_eq!(cap(16 * MB, 8 * MB), 4 * MB, "the floor, within the budget");
    assert_eq!(cap(16 * MB, 12 * MB), 4 * MB);
    assert_eq!(cap(16 * MB, 16 * MB), 64 << 10, "past it");
    // Ten statements that each fill what they may keep.
    let mut kept = 0;
    for _ in 0..10 {
        kept += cap(16 * MB, kept);
    }
    assert!(kept <= 16 * MB + 10 * (64 << 10), "{} MB", kept / MB);
}

/// A script whose results are each cut at their memory cap (the run loop
/// stops each statement's stream) runs every statement: the stop of one
/// never reaches the next (SQLite's interrupt is for the whole connection).
#[tokio::test(flavor = "multi_thread")]
async fn results_cut_at_their_cap_dont_stop_the_next_statement() {
    let f = fixture(EnvTag::Dev);
    f.engine.outputs().set_budget(0); // the 16 MB floor
    let one = "with recursive n(i) as (select 1 union all select i + 1 from n where i < 100) select i, randomblob(100000) as b from n";
    let sql = [one; 6].join(";\n");
    for round in 0..10 {
        let mut r = req(&f, &sql);
        // Every other round each result is cut at once (a row limit of one).
        r.row_limit = if round % 2 == 0 { None } else { Some(1) };
        r.tab_id = format!("cut{round}");
        let evs = tokio::time::timeout(Duration::from_secs(60), wait_job(&f, &started(f.engine.run(r).unwrap()))).await.expect("no hang");
        let failed: Vec<String> = evs
            .iter()
            .filter_map(|e| match e {
                JobEvent::StatementFailed { index, error, .. } => Some(format!("{index}: {}", error.message)),
                _ => None,
            })
            .collect();
        assert!(failed.is_empty(), "round {round}: {failed:?}");
        let done = evs.iter().filter(|e| matches!(e, JobEvent::StatementFinished { result: Some(_), .. })).count();
        assert_eq!(done, 6, "round {round}");
    }
}

/// Lowering the budget frees older results at once (the latest of a tab stays).
#[tokio::test]
async fn a_lower_budget_frees_older_results() {
    let f = fixture(EnvTag::Dev);
    let sql = "with recursive n(i) as (select 1 union all select i + 1 from n where i < 300) select i, randomblob(100000) as b from n"; // ~30 MB each: above the 16 MB floor
    for _ in 0..2 {
        // A new run in the tab makes its earlier result an older one.
        f.engine.outputs().begin_run("a");
        let mut r = req(&f, sql);
        r.tab_id = "a".into();
        r.row_limit = None;
        wait_job(&f, &started(f.engine.run(r).unwrap())).await;
    }
    let live = |f: &Fixture| f.engine.outputs().list().into_iter().filter(|o| o.state == crate::outputs::OutputState::Live).count();
    assert_eq!(live(&f), 2);
    let used = f.engine.outputs().used();
    f.engine.outputs().set_budget(used - 1);
    assert_eq!(live(&f), 1, "the older result is freed");
    assert!(f.engine.outputs().used() < used);
}

/// Freeing a result that has an output drops the output too: no output
/// stays listed (Live) whose rows are gone.
#[tokio::test]
async fn releasing_a_result_drops_its_output() {
    let f = fixture(EnvTag::Dev);
    let evs = wait_job(&f, &started(f.engine.run(req(&f, "select 1 as a")).unwrap())).await;
    let id = evs
        .iter()
        .find_map(|e| match e {
            JobEvent::StatementFinished { result: Some(r), .. } => Some(r.id.clone()),
            _ => None,
        })
        .unwrap();
    assert!(f.engine.outputs().by_result(&id).is_some());
    assert!(f.engine.outputs().release_result(&id));
    assert!(f.engine.outputs().by_result(&id).is_none() && !f.engine.results().contains(&id));
    assert!(!f.engine.outputs().release_result(&id), "nothing left to free");
}

/// Disconnecting stops the connection's running statements: a script's
/// next statement doesn't reconnect and run outside its transaction.
#[tokio::test]
async fn disconnect_stops_running_statements() {
    let f = fixture(EnvTag::Dev);
    let mut r = req(&f, "with recursive n(i) as (select 1 union all select i + 1 from n) select count(*) from n; select 2");
    r.row_limit = None;
    let job = started(f.engine.run(r).unwrap());
    tokio::time::sleep(Duration::from_millis(100)).await;
    f.engine.disconnect(&f.conn_id);
    let evs = tokio::time::timeout(Duration::from_secs(10), wait_job(&f, &job)).await.expect("the run stops");
    assert!(matches!(evs.last(), Some(JobEvent::JobFinished { status: RunStatus::Cancelled, .. })), "{:?}", evs.last());
    assert!(!evs.iter().any(|e| matches!(e, JobEvent::StatementStarted { index: 1, .. })), "the next statement didn't run");
}

/// A run whose task dies (a panic) frees its tab and says it ended, so the
/// tab can run again and nothing waits for it forever.
#[tokio::test]
async fn a_run_that_dies_frees_its_tab() {
    let f = fixture(EnvTag::Dev);
    f.engine.jobs.lock().insert(
        "dead".into(),
        JobHandle {
            connection_id: String::new(),
            tab_id: "tab1".into(),
            session_key: "tab1".into(),
            cancel: CancellationToken::new(),
            tab_closed: false,
            run: None,
        },
    );
    assert!(f.engine.run(req(&f, "select 1")).is_err(), "busy while the job is listed");
    // What a panic in the task does: the guard drops without finishing.
    drop(crate::run::JobGuard { engine: f.engine.clone(), job_id: "dead".into(), tab_id: "tab1".into(), waiter: None, done: false });
    assert!(f.engine.jobs.lock().is_empty());
    assert!(
        f.sink.0.lock().iter().any(|e| matches!(e, JobEvent::JobFinished { job_id, status: RunStatus::Error, .. } if job_id == "dead")),
        "the UI hears it ended"
    );
    let r = f.engine.run(req(&f, "select 1")).unwrap();
    let RunResponse::Started { job_id, .. } = r else { panic!("{r:?}") };
    wait_job(&f, &job_id).await;
    // A guard that finished does nothing.
    f.engine.jobs.lock().insert(
        "live".into(),
        JobHandle {
            connection_id: String::new(),
            tab_id: "t2".into(),
            session_key: "t2".into(),
            cancel: CancellationToken::new(),
            tab_closed: false,
            run: None,
        },
    );
    crate::run::JobGuard { engine: f.engine.clone(), job_id: "live".into(), tab_id: "t2".into(), waiter: None, done: false }.finish();
    assert_eq!(f.engine.jobs.lock().len(), 1);
    // A waiter (AI, MCP, job steps) gets an error, not an empty success.
    let view = |error: Option<&str>| StatementOutcomeView {
        index: 0,
        sql: "select 1".into(),
        result: None,
        rows_affected: None,
        error: error.map(|e| EngineError::new("query", e)),
        duration_ms: 0,
        notices: vec![],
    };
    assert!(crate::run::finished(RunStatus::Error, vec![view(None)]).is_err(), "died");
    assert!(crate::run::finished(RunStatus::Error, vec![view(Some("syntax"))]).is_ok(), "a statement's error is in its outcome");
    assert!(crate::run::finished(RunStatus::Success, vec![view(None)]).is_ok());
}

// ------------------------------------------------------------------ guard

fn set_conn(f: &Fixture, change: impl FnOnce(&mut ConnectionProfile)) {
    let mut p = f.ws.get_connection(&f.conn_id).unwrap();
    change(&mut p);
    f.ws.save_connection(p).unwrap();
}

/// Each intent's rules: what a read-only connection refuses, what
/// production asks, and what passes.
#[test]
fn intents_are_checked_against_the_connection() {
    use crate::guard::Intent;
    let f = fixture(EnvTag::None);
    let profile = || f.ws.get_connection(&f.conn_id).unwrap();
    let p = profile();
    let read = f.engine.plan(&p, "select 1");
    let write = f.engine.plan(&p, "update t set a = 1 where id = 1");
    let check = |p: &ConnectionProfile, i: Intent| QueryEngine::check_intent(p, &i);

    // Allowed on a plain connection: everything, nothing to confirm.
    for i in [
        Intent::Run { plan: &write, confirmed: false },
        Intent::Load { table: "t", confirmed: false, dry: false },
        Intent::Edit { confirmed: false },
        Intent::Inspect,
        Intent::EndTransaction,
    ] {
        assert_eq!(check(&p, i).unwrap(), Vec::<String>::new());
    }

    // Read-only: reads, plans and Commit/Rollback only.
    set_conn(&f, |p| p.config.read_only = true);
    let ro = profile();
    assert!(check(&ro, Intent::Run { plan: &read, confirmed: false }).unwrap().is_empty());
    let e = check(&ro, Intent::Run { plan: &write, confirmed: true }).unwrap_err();
    assert!(e.message.contains("is read-only; statement 1 (UPDATE) was not run"), "{}", e.message);
    let e = check(&ro, Intent::Load { table: "t", confirmed: true, dry: true }).unwrap_err();
    assert!(e.message.contains("read-only; nothing was written"), "{}", e.message);
    assert_eq!(check(&ro, Intent::Edit { confirmed: true }).unwrap_err().message, "The connection is read-only");
    assert!(check(&ro, Intent::Inspect).unwrap().is_empty() && check(&ro, Intent::EndTransaction).unwrap().is_empty());

    // Production: writes ask until confirmed; a dry run and reads don't.
    set_conn(&f, |p| {
        p.config.read_only = false;
        p.env = EnvTag::Prod;
    });
    let prod = profile();
    assert!(check(&prod, Intent::Run { plan: &read, confirmed: false }).unwrap().is_empty());
    let asks = check(&prod, Intent::Run { plan: &write, confirmed: false }).unwrap();
    assert!(asks.iter().any(|r| r.contains("production connection")), "{asks:?}");
    assert!(check(&prod, Intent::Run { plan: &write, confirmed: true }).unwrap().is_empty());
    let asks = check(&prod, Intent::Load { table: "t", confirmed: false, dry: false }).unwrap();
    assert!(asks[0].contains("confirm writing rows into t"), "{asks:?}");
    assert!(check(&prod, Intent::Load { table: "t", confirmed: true, dry: false }).unwrap().is_empty());
    assert!(check(&prod, Intent::Load { table: "t", confirmed: false, dry: true }).unwrap().is_empty());
    // Saving grid edits writes too: asked on production, allowed once confirmed.
    let asks = check(&prod, Intent::Edit { confirmed: false }).unwrap();
    assert!(asks[0].contains("production connection") && asks[0].contains("edited rows"), "{asks:?}");
    assert!(check(&prod, Intent::Edit { confirmed: true }).unwrap().is_empty());
}

/// A refused or unconfirmed start claims nothing (the tab stays free); an
/// allowed one holds the session until its claim drops.
#[test]
fn the_guard_claims_only_what_it_lets_through() {
    use crate::guard::{Guarded, Hold, Intent};
    let f = fixture(EnvTag::Prod);
    let p = f.ws.get_connection(&f.conn_id).unwrap();
    let write = f.engine.plan(&p, "delete from t where id = 1");
    let hold = || Some(Hold::session("tab1", Default::default(), "held"));
    assert!(matches!(f.engine.guarded(&f.conn_id, hold(), Intent::Run { plan: &write, confirmed: false }).unwrap(), Guarded::Ask { .. }));
    let e = f.engine.guarded_or_refuse(&f.conn_id, hold(), Intent::Load { table: "t", confirmed: false, dry: false }).err().unwrap();
    assert_eq!(e.code.as_deref(), Some("needs_confirmation"));
    set_conn(&f, |p| p.config.read_only = true);
    assert!(f.engine.guarded(&f.conn_id, hold(), Intent::Edit { confirmed: true }).is_err());
    // Nothing above holds tab1.
    let (_, claim) = f.engine.guarded_or_refuse(&f.conn_id, hold(), Intent::Inspect).unwrap();
    assert!(claim.is_some());
    assert_eq!(f.engine.guarded_or_refuse(&f.conn_id, hold(), Intent::EndTransaction).err().map(|e| e.message).as_deref(), Some("held"));
    drop(claim);
    assert!(f.engine.guarded_or_refuse(&f.conn_id, hold(), Intent::EndTransaction).is_ok());
}

/// Saving grid edits checks the connection itself: made read-only after
/// the editor read the target, the save is refused and nothing runs.
#[tokio::test]
async fn edits_are_refused_on_a_connection_made_read_only() {
    let f = fixture(EnvTag::None);
    wait_job(&f, &started(f.engine.run(req(&f, "create table t (id integer primary key, a text); insert into t values (1, 'x')")).unwrap())).await;
    let target = crate::edit::EditTarget {
        connection_id: f.conn_id.clone(),
        schema: "main".into(),
        table: "t".into(),
        key_columns: vec![0],
        columns: vec![Some("id".into()), Some("a".into())],
        apply: "transaction".into(),
    };
    let stmts = [crate::edit::EditStatement { sql: "UPDATE t SET a = 'y' WHERE id = 1".into(), expect_rows: Some(1) }];
    set_conn(&f, |p| p.config.read_only = true);
    let e = f.engine.apply_edits(&target, "tab1", &stmts).await.unwrap_err();
    assert_eq!(e.message, "The connection is read-only");
    // Allowed again: saved (the refused save left the tab free).
    set_conn(&f, |p| p.config.read_only = false);
    let rep = f.engine.apply_edits(&target, "tab1", &stmts).await.unwrap();
    assert_eq!(rep.statements, 1);
    // Production: refused until the user confirmed (nothing runs, the tab stays free), then saved.
    set_conn(&f, |p| p.env = EnvTag::Prod);
    let e = f.engine.apply_edits(&target, "tab1", &stmts).await.unwrap_err();
    assert_eq!(e.code.as_deref(), Some("needs_confirmation"), "{}", e.message);
    assert!(e.message.contains("production connection"), "{}", e.message);
    let rep = f.engine.apply_edits_with(&target, "tab1", &stmts, true).await.unwrap();
    assert_eq!(rep.statements, 1);
}

// ------------------------------------------------------------------ cost preview

/// A Snowflake stand-in whose estimates fail with a dropped connection.
struct DroppingConnector(Arc<std::sync::atomic::AtomicUsize>);
struct DroppingSession;

#[async_trait::async_trait]
impl databrain_connector_core::Connector for DroppingConnector {
    fn info(&self) -> databrain_connector_core::ConnectorInfo {
        databrain_connector_core::ConnectorInfo {
            kind: ConnectorKind::Snowflake,
            traits: ConnectorKind::Snowflake.traits(),
            display_name: "Snowflake (test)",
            default_port: None,
            uses_file: false,
            auth_methods: vec![],
            capabilities: databrain_connector_core::Capabilities { ssh: false },
            fields: vec![],
            note: None,
        }
    }
    async fn connect(&self, _: &ConnectionConfig, _: Arc<dyn CredentialSource>) -> databrain_connector_core::Result<Box<dyn Session>> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Box::new(DroppingSession))
    }
}

#[async_trait::async_trait]
impl Session for DroppingSession {
    fn kind(&self) -> ConnectorKind {
        ConnectorKind::Snowflake
    }
    async fn server_version(&self) -> databrain_connector_core::Result<String> {
        Ok("test".into())
    }
    async fn ping(&self) -> databrain_connector_core::Result<()> {
        Ok(())
    }
    async fn execute(
        &self,
        _: databrain_connector_core::Statement<'_>,
        _: ExecOptions,
    ) -> databrain_connector_core::Result<databrain_connector_core::QueryStream> {
        Err(ConnectorError::connection("gone"))
    }
    async fn list_schemas(&self) -> databrain_connector_core::Result<Vec<SchemaInfo>> {
        Ok(vec![])
    }
    async fn list_objects(&self, _: &str) -> databrain_connector_core::Result<Vec<DbObject>> {
        Ok(vec![])
    }
    async fn describe(&self, _: &str, _: &str) -> databrain_connector_core::Result<ObjectDetail> {
        Err(ConnectorError::connection("gone"))
    }
    async fn estimate_cost(&self, _: &databrain_connector_core::Checked) -> databrain_connector_core::Result<Option<databrain_connector_core::CostEstimate>> {
        Err(ConnectorError::connection("connection reset"))
    }
}

/// The cost preview never replaces the tab's session: after a dropped
/// connection the estimate fails and the session a script may be using
/// stays; on the metadata session it reconnects once.
#[tokio::test]
async fn the_cost_preview_never_reconnects_the_tabs_session() {
    let connects = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut reg = ConnectorRegistry::new();
    reg.register(Arc::new(DroppingConnector(connects.clone())));
    let ws = Arc::new(Workspace::open_in_memory().unwrap());
    let p = ws
        .save_connection(ConnectionProfile {
            id: String::new(),
            name: "Snow".into(),
            config: ConnectionConfig::new(ConnectorKind::Snowflake, AuthMethod::None),
            color: None,
            env: EnvTag::None,
            folder_id: None,
            has_secret: false,
            ai_policy: Default::default(),
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    let engine = QueryEngine::new(reg, ws, Arc::new(MemoryStore::default()), Arc::new(ResultStore::new()), Arc::new(CollectingSink::default()));
    let tab = engine.session(&p.id, "tab1").await.unwrap();
    let n = || connects.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(n(), 1);
    let e = engine.estimate_cost(&p.id, "tab1", "select 1").await.unwrap_err();
    assert!(e.message.contains("connection reset"), "{}", e.message);
    assert_eq!(n(), 1, "no new session for the tab");
    let now = engine.sessions.lock().get(&(p.id.clone(), "tab1".to_string())).map(|l| l.session.clone()).unwrap();
    assert!(Arc::ptr_eq(&now, &tab), "the tab keeps its session");
    // The metadata session (the tab busy, or no tab): one reconnect.
    assert!(engine.estimate_cost(&p.id, "", "select 1").await.is_err());
    assert_eq!(n(), 3, "metadata: connect, then reconnect once");
}

/// Refreshing one result of a script (the grid's saved edits shown again)
/// runs that statement only, under its own statement index, and leaves the
/// script's other results as they were.
#[tokio::test]
async fn rerunning_one_output_keeps_the_tabs_other_results() {
    let f = fixture(EnvTag::None);
    wait_job(&f, &started(f.engine.run(req(&f, "select 1 as a; select 2 as b; select 3 as c")).unwrap())).await;
    let before = f.engine.outputs().for_tab("tab1");
    assert_eq!(before.len(), 3);
    let middle = before.iter().find(|o| o.statement_index == 1).unwrap().clone();
    let job = started(f.engine.rerun_output(req(&f, &middle.sql), &middle.handle).unwrap());
    let evs = wait_job(&f, &job).await;
    // The events say statement 1, where the result belongs.
    assert!(evs.iter().any(|e| matches!(e, JobEvent::StatementFinished { index: 1, .. })), "{evs:?}");
    let after = f.engine.outputs().for_tab("tab1");
    let indexes: std::collections::BTreeSet<usize> = after.iter().map(|o| o.statement_index).collect();
    assert_eq!(indexes, [0, 1, 2].into(), "{after:?}");
    assert!(after.iter().all(|o| o.handle != middle.handle), "the old result of statement 1 is replaced");
    for i in [0, 2] {
        let old = before.iter().find(|o| o.statement_index == i).unwrap();
        assert!(after.iter().any(|o| o.handle == old.handle), "statement {i}'s result stays");
    }
    // Only one statement, on the output's own tab.
    let e = f.engine.rerun_output(req(&f, "select 1; select 2"), &after[0].handle).unwrap_err();
    assert!(e.message.contains("one statement"), "{}", e.message);
    let other = RunRequest { tab_id: "tab2".into(), ..req(&f, "select 1") };
    let e = f.engine.rerun_output(other, &after[0].handle).unwrap_err();
    assert!(e.message.contains("another tab"), "{}", e.message);
}

/// A flavor the server revealed (Redshift behind an alias) is recorded on
/// the connection once, so a read-only Redshift connection reached that way
/// is no longer taken as enforced by the server.
#[test]
fn a_revealed_flavor_is_recorded_on_the_connection() {
    let f = fixture(EnvTag::Dev);
    let mut p = f.engine.workspace().get_connection(&f.conn_id).unwrap();
    p.config.kind = databrain_connector_core::ConnectorKind::Postgres;
    p.config.host = Some("warehouse.corp.example".into());
    p.config.read_only = true;
    f.engine.workspace().save_connection(p).unwrap();
    let before = f.engine.workspace().get_connection(&f.conn_id).unwrap();
    assert!(!before.config.is_redshift() && before.config.server_read_only(), "an alias: taken as Postgres");
    f.engine.remember_flavor(&f.conn_id, "redshift");
    let after = f.engine.workspace().get_connection(&f.conn_id).unwrap();
    assert!(after.config.is_redshift() && !after.config.server_read_only());
    assert_eq!(after.config.host, before.config.host, "nothing else changes");
    // Again: nothing to save.
    f.engine.remember_flavor(&f.conn_id, "redshift");
    assert_eq!(f.engine.workspace().get_connection(&f.conn_id).unwrap().updated_at, after.updated_at);
}

/// A load of a result on disk (a large job step's) is streamed, and its
/// progress still has the result's row count as total, not 0 ("running"
/// with no end in sight); the rows the step's query read go to its waiter
/// as they come.
#[tokio::test(flavor = "multi_thread")]
async fn a_load_of_a_result_on_disk_knows_its_total() {
    #[derive(Default)]
    struct Seen(parking_lot::Mutex<Vec<(u64, u64)>>);
    impl crate::load::LoadObserver for Seen {
        fn event(&self, e: crate::load::LoadEvent) {
            if let crate::load::LoadEvent::Progress { done, total, .. } = e {
                self.0.lock().push((done, total));
            }
        }
    }
    let f = fixture(EnvTag::Dev);
    let dir = tempfile::tempdir().unwrap();
    f.engine.results().set_spill_root(dir.path().to_path_buf());
    f.engine.outputs().set_budget(0); // 16 MB: a job step keeps 4 MB in memory
    let mut r = req(&f, "with recursive n(i) as (select 1 union all select i + 1 from n where i < 300000) select i, hex(randomblob(40)) as b from n");
    (r.row_limit, r.confirmed, r.tab_id, r.output_name) = (None, true, "job:j1:n1".into(), Some("big".into()));
    let read = parking_lot::Mutex::new(vec![]);
    let hub = crate::EventHub::new(f.sink.clone());
    let out = f.engine.run_and_watch(&hub, r, None, &|rows, _| read.lock().push(rows)).await.unwrap();
    let info = out[0].result.clone().expect("a result");
    assert!(info.on_disk && info.total_rows == 300_000, "{info:?}");
    let read = read.into_inner();
    assert!(read.windows(2).all(|w| w[0] <= w[1]) && read.iter().all(|n| *n <= 300_000), "{read:?}");

    let s = f.engine.session_for_tests(&f.conn_id).await.unwrap();
    s.execute(databrain_connector_core::Statement::internal("create table big_copy (i integer, b text)"), Default::default())
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let spec = crate::load::LoadSpec { table: "big_copy".into(), create_table: false, ..Default::default() };
    let seen = Seen::default();
    let report = f.engine.write_output("big", &f.conn_id, "l", &spec, &Default::default(), &seen).await.unwrap();
    assert_eq!(report.rows, 300_000);
    let seen = seen.0.into_inner();
    assert!(seen.len() > 2 && seen.iter().all(|(_, total)| *total == 300_000), "{:?}", &seen[..seen.len().min(5)]);
    assert_eq!(seen.last().unwrap().0, 300_000);
}

/// A stand-in (the default object_ddl) counting its table descriptions (each slow, so two
/// at once overlap); `fail` makes them fail.
struct DescribeCounting(Arc<std::sync::atomic::AtomicUsize>, Arc<std::sync::atomic::AtomicBool>);
struct DescribeCountingSession(Arc<std::sync::atomic::AtomicUsize>, Arc<std::sync::atomic::AtomicBool>);

#[async_trait::async_trait]
impl databrain_connector_core::Connector for DescribeCounting {
    fn info(&self) -> databrain_connector_core::ConnectorInfo {
        databrain_connector_core::ConnectorInfo {
            kind: ConnectorKind::Clickhouse,
            traits: ConnectorKind::Clickhouse.traits(),
            display_name: "ClickHouse (test)",
            default_port: None,
            uses_file: false,
            auth_methods: vec![],
            capabilities: databrain_connector_core::Capabilities { ssh: false },
            fields: vec![],
            note: None,
        }
    }
    async fn connect(&self, _: &ConnectionConfig, _: Arc<dyn CredentialSource>) -> databrain_connector_core::Result<Box<dyn Session>> {
        Ok(Box::new(DescribeCountingSession(self.0.clone(), self.1.clone())))
    }
}

#[async_trait::async_trait]
impl Session for DescribeCountingSession {
    fn kind(&self) -> ConnectorKind {
        ConnectorKind::Clickhouse
    }
    async fn server_version(&self) -> databrain_connector_core::Result<String> {
        Ok("test".into())
    }
    async fn ping(&self) -> databrain_connector_core::Result<()> {
        Ok(())
    }
    async fn execute(
        &self,
        _: databrain_connector_core::Statement<'_>,
        _: ExecOptions,
    ) -> databrain_connector_core::Result<databrain_connector_core::QueryStream> {
        let (tx, stream) = databrain_connector_core::QueryStream::channel(1);
        tokio::spawn(async move {
            tx.send(databrain_connector_core::StreamEvent::Done(Default::default())).await;
        });
        Ok(stream)
    }
    async fn list_schemas(&self) -> databrain_connector_core::Result<Vec<SchemaInfo>> {
        Ok(vec![])
    }
    async fn list_objects(&self, _: &str) -> databrain_connector_core::Result<Vec<DbObject>> {
        Ok(vec![])
    }
    async fn describe(&self, schema: &str, name: &str) -> databrain_connector_core::Result<ObjectDetail> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(100)).await;
        if self.1.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(ConnectorError::query("no such table"));
        }
        Ok(ObjectDetail {
            object: DbObject { schema: schema.into(), name: name.into(), kind: databrain_connector_core::ObjectKind::Table, comment: None, row_estimate: None },
            columns: vec![],
            ddl: Some(format!("CREATE TABLE {name} (id INT)")),
            foreign_keys: vec![],
        })
    }
}

/// Opening a table describes it twice (the explorer's click, the tab):
/// the server is asked once; again after Refresh (`fresh`), DDL run on the
/// connection or a reconnect; an error isn't kept.
#[tokio::test]
async fn a_table_is_described_once_for_callers_together() {
    use std::sync::atomic::Ordering::SeqCst;
    let (calls, fail) = (Arc::new(std::sync::atomic::AtomicUsize::new(0)), Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let mut reg = ConnectorRegistry::new();
    reg.register(Arc::new(DescribeCounting(calls.clone(), fail.clone())));
    let ws = Arc::new(Workspace::open_in_memory().unwrap());
    let p = ws
        .save_connection(ConnectionProfile {
            id: String::new(),
            name: "DBX".into(),
            config: ConnectionConfig::new(ConnectorKind::Clickhouse, AuthMethod::None),
            color: None,
            env: EnvTag::None,
            folder_id: None,
            has_secret: false,
            ai_policy: Default::default(),
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    let engine = QueryEngine::new(reg, ws, Arc::new(MemoryStore::default()), Arc::new(ResultStore::new()), Arc::new(CollectingSink::default()));
    let id = p.id.clone();
    // Two at once (the tree and the tab), then a third a moment later.
    let (a, b) = tokio::join!(engine.describe(&id, "main.sales", "orders"), engine.describe(&id, "main.sales", "orders"));
    assert_eq!(a.unwrap().ddl, b.unwrap().ddl);
    engine.describe(&id, "main.sales", "orders").await.unwrap();
    assert_eq!(calls.load(SeqCst), 1, "described once");
    // The DDL tab: its DDL comes with the description (no query); Reload asks.
    let ddl = engine.object_ddl(&id, "main.sales", "orders", databrain_connector_core::ObjectKind::Table).await.unwrap();
    assert_eq!(ddl.as_deref(), Some("CREATE TABLE orders (id INT)"));
    assert_eq!(calls.load(SeqCst), 1, "the DDL from the description");
    engine.object_ddl_with(&id, "main.sales", "orders", databrain_connector_core::ObjectKind::Table, true).await.unwrap();
    assert_eq!(calls.load(SeqCst), 2, "Reload asks again");
    calls.store(1, SeqCst);
    // Another table is its own.
    engine.describe(&id, "main.sales", "customers").await.unwrap();
    assert_eq!(calls.load(SeqCst), 2);
    // Refresh asks again, and what it read is reused after.
    engine.describe_fresh(&id, "main.sales", "orders").await.unwrap();
    engine.describe(&id, "main.sales", "orders").await.unwrap();
    assert_eq!(calls.load(SeqCst), 3);
    // DDL run on the connection forgets them; a read doesn't.
    let r = |sql: &str| RunRequest {
        connection_id: id.clone(),
        tab_id: "t".into(),
        sql: sql.into(),
        base_offset: 0,
        row_limit: Some(10),
        confirmed: true,
        origin: Origin::User,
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
    let hub = crate::EventHub::new(Arc::new(CollectingSink::default()));
    assert!(engine.run_and_wait(&hub, r("select 1"), None).await.unwrap().iter().all(|o| o.error.is_none()));
    engine.describe(&id, "main.sales", "orders").await.unwrap();
    assert_eq!(calls.load(SeqCst), 3, "a read keeps them");
    assert!(engine.run_and_wait(&hub, r("alter table main.sales.orders add column note string"), None).await.unwrap().iter().all(|o| o.error.is_none()));
    engine.describe(&id, "main.sales", "orders").await.unwrap();
    assert_eq!(calls.load(SeqCst), 4, "DDL forgets them");
    engine.reconnect(&id);
    engine.describe(&id, "main.sales", "orders").await.unwrap();
    assert_eq!(calls.load(SeqCst), 5, "a reconnect forgets them");
    // A table the explorer saw change (its cached columns stale) is asked
    // anew, so the old description is never saved over the stale mark.
    let ws = engine.workspace().clone();
    engine.describe(&id, "main.sales", "orders").await.unwrap();
    let before = calls.load(SeqCst);
    let orders =
        DbObject { schema: "main.sales".into(), name: "orders".into(), kind: databrain_connector_core::ObjectKind::Table, comment: None, row_estimate: None };
    ws.meta_put_table(&id, "main.sales", "orders", &[], None).unwrap();
    ws.meta_put_listing(&id, "main.sales", &[orders], None, None).unwrap();
    assert!(ws.meta_table_is_stale(&id, "main.sales", "orders").unwrap());
    engine.describe(&id, "main.sales", "orders").await.unwrap();
    assert_eq!(calls.load(SeqCst), before + 1, "stale: described anew");
    // DuckDB's query outputs change with runs elsewhere: never kept.
    engine.describe(&id, "results.main", "out_1").await.unwrap();
    engine.describe(&id, "results.main", "out_1").await.unwrap();
    assert_eq!(calls.load(SeqCst), before + 3);
    // A view's DDL is read anew (kept for masking with the view's version).
    let n = calls.load(SeqCst);
    engine.describe(&id, "main.sales", "v").await.unwrap();
    engine.object_ddl(&id, "main.sales", "v", databrain_connector_core::ObjectKind::View).await.unwrap();
    assert_eq!(calls.load(SeqCst), n + 2, "a view's DDL not from a kept description");
    // An error reaches a caller waiting on it too, and isn't kept.
    fail.store(true, SeqCst);
    let (a, b) = tokio::join!(engine.describe(&id, "main.sales", "gone"), engine.describe(&id, "main.sales", "gone"));
    assert!(a.is_err() && b.is_err());
    fail.store(false, SeqCst);
    calls.store(5, SeqCst);
    // An error isn't kept.
    fail.store(true, SeqCst);
    assert!(engine.describe(&id, "main.sales", "new_t").await.is_err());
    fail.store(false, SeqCst);
    engine.describe(&id, "main.sales", "new_t").await.unwrap();
    assert_eq!(calls.load(SeqCst), 7);
}

/// An expired password is changed only where a password change is: not on
/// a read-only connection, another sign-in or a database that can't, all
/// refused before anything signs in.
#[tokio::test]
async fn expired_password_change_is_refused_where_a_change_is() {
    let f = fixture(EnvTag::None);
    let save = |kind: ConnectorKind, auth: AuthMethod, read_only: bool| {
        let mut c = ConnectionConfig::new(kind, auth);
        c.host = Some("127.0.0.1".into());
        c.port = Some(1);
        c.read_only = read_only;
        f.ws.save_connection(ConnectionProfile {
            id: String::new(),
            name: format!("{kind:?} {read_only}"),
            config: c,
            color: None,
            env: EnvTag::None,
            folder_id: None,
            has_secret: false,
            ai_policy: Default::default(),
            created_at: 0,
            updated_at: 0,
        })
        .unwrap()
        .id
    };
    let pw = || AuthMethod::Password { user: "me".into() };
    let ro = save(ConnectorKind::Oracle, pw(), true);
    assert_eq!(f.engine.change_expired_password(&ro, "old", "new").await.unwrap_err().kind, "read_only");
    let cli = save(ConnectorKind::Oracle, AuthMethod::CloudCli { profile: None }, false);
    assert!(f.engine.change_expired_password(&cli, "old", "new").await.unwrap_err().message.contains("signs in with a password"));
    let sqlite = f.conn_id.clone();
    assert_eq!(f.engine.change_expired_password(&sqlite, "old", "new").await.unwrap_err().kind, "unsupported");
    // Allowed: it goes on to the driver (none registered for Oracle here).
    let ok = save(ConnectorKind::Oracle, pw(), false);
    let e = f.engine.change_expired_password(&ok, "old", "new").await.unwrap_err();
    assert!(e.message.contains("not enabled in this build"), "past every refusal: {e:?}");
}

/// A server database stand-in (ClickHouse: not local) whose fingerprint
/// query is slow, as ALL_OBJECTS is on a large Oracle; it counts them and
/// answers for schemas `a` and `b`. Each session runs one call at a time,
/// as a real driver's does. `fail_from`: connections after that many fail
/// (a server's per-user session limit).
struct SlowScan(Arc<std::sync::atomic::AtomicUsize>, Arc<std::sync::atomic::AtomicUsize>, usize);
struct SlowScanSession(Arc<std::sync::atomic::AtomicUsize>, tokio::sync::Mutex<()>);

#[async_trait::async_trait]
impl databrain_connector_core::Connector for SlowScan {
    fn info(&self) -> databrain_connector_core::ConnectorInfo {
        databrain_connector_core::ConnectorInfo {
            kind: ConnectorKind::Clickhouse,
            traits: ConnectorKind::Clickhouse.traits(),
            display_name: "ClickHouse (test)",
            default_port: None,
            uses_file: false,
            auth_methods: vec![],
            capabilities: databrain_connector_core::Capabilities { ssh: false },
            fields: vec![],
            note: None,
        }
    }
    async fn connect(&self, _: &ConnectionConfig, _: Arc<dyn CredentialSource>) -> databrain_connector_core::Result<Box<dyn Session>> {
        if self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= self.2 {
            return Err(ConnectorError::connection("ORA-02391: exceeded simultaneous SESSIONS_PER_USER limit"));
        }
        Ok(Box::new(SlowScanSession(self.0.clone(), tokio::sync::Mutex::new(()))))
    }
}

#[async_trait::async_trait]
impl Session for SlowScanSession {
    fn kind(&self) -> ConnectorKind {
        ConnectorKind::Clickhouse
    }
    async fn server_version(&self) -> databrain_connector_core::Result<String> {
        Ok("test".into())
    }
    async fn ping(&self) -> databrain_connector_core::Result<()> {
        Ok(())
    }
    async fn execute(
        &self,
        _: databrain_connector_core::Statement<'_>,
        _: ExecOptions,
    ) -> databrain_connector_core::Result<databrain_connector_core::QueryStream> {
        Err(ConnectorError::query("not here"))
    }
    async fn list_schemas(&self) -> databrain_connector_core::Result<Vec<SchemaInfo>> {
        Ok(vec![])
    }
    async fn list_objects(&self, _: &str) -> databrain_connector_core::Result<Vec<DbObject>> {
        Ok(vec![])
    }
    async fn describe(&self, schema: &str, name: &str) -> databrain_connector_core::Result<ObjectDetail> {
        let _one_at_a_time = self.1.lock().await;
        Ok(ObjectDetail {
            object: DbObject { schema: schema.into(), name: name.into(), kind: databrain_connector_core::ObjectKind::Table, comment: None, row_estimate: None },
            columns: vec![],
            ddl: Some(format!("CREATE TABLE {name} (id INT)")),
            foreign_keys: vec![],
        })
    }
    async fn explorer_fingerprints(&self) -> databrain_connector_core::Result<Option<HashMap<String, String>>> {
        let _one_at_a_time = self.1.lock().await;
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(1500)).await;
        Ok(Some([("a".to_string(), "1".to_string()), ("b".to_string(), "2".to_string())].into_iter().collect()))
    }
}

/// The explorer's background check (slow on a large catalog) runs on its
/// own session on a server database: a describe (Show DDL, Columns) asked
/// meanwhile answers at once instead of waiting behind it. Only the listed
/// schemas are asked for; none listed, nothing is asked. A local file keeps
/// one catalog session (one handle per file).
#[tokio::test]
async fn background_catalog_work_never_holds_up_the_user() {
    use std::sync::atomic::Ordering::SeqCst;
    let scans = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut reg = ConnectorRegistry::new();
    reg.register(Arc::new(SlowScan(scans.clone(), Arc::default(), usize::MAX)));
    let ws = Arc::new(Workspace::open_in_memory().unwrap());
    let p = ws
        .save_connection(ConnectionProfile {
            id: String::new(),
            name: "Big".into(),
            config: ConnectionConfig::new(ConnectorKind::Clickhouse, AuthMethod::None),
            color: None,
            env: EnvTag::None,
            folder_id: None,
            has_secret: false,
            ai_policy: Default::default(),
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    let engine = QueryEngine::new(reg, ws, Arc::new(MemoryStore::default()), Arc::new(ResultStore::new()), Arc::new(CollectingSink::default()));
    let id = p.id.clone();
    let listed = vec!["a".to_string()];
    let (fps, described) = tokio::join!(engine.explorer_fingerprints(&id, &listed), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let t = Instant::now();
        engine.object_ddl(&id, "a", "t", databrain_connector_core::ObjectKind::Table).await.unwrap();
        t.elapsed()
    });
    assert!(described < Duration::from_millis(700), "Show DDL waited behind the scan: {described:?}");
    // The listed schemas only.
    assert_eq!(fps.unwrap().unwrap().into_iter().collect::<Vec<_>>(), vec![("a".to_string(), "1".to_string())]);
    let mut keys: Vec<String> = engine.sessions.lock().keys().map(|(_, t)| t.clone()).collect();
    keys.sort();
    assert_eq!(keys, vec![meta_tab(), SessionRole::Scan.key()]);
    // Nothing listed: nothing to compare, nothing asked.
    assert!(engine.explorer_fingerprints(&id, &[]).await.unwrap().unwrap().is_empty());
    assert_eq!(scans.load(SeqCst), 1);
    // The background session closes two minutes after its work, idle
    // disconnect or not; the user's stays.
    for ((_, key), live) in engine.sessions.lock().iter() {
        if *key == SessionRole::Scan.key() {
            *live.last_used.lock() = Instant::now() - crate::sessions::SCAN_IDLE - Duration::from_secs(1);
        }
    }
    assert_eq!(engine.close_idle_with(None), 1);
    let keys: Vec<String> = engine.sessions.lock().keys().map(|(_, t)| t.clone()).collect();
    assert_eq!(keys, vec![meta_tab()]);
    // Refresh (reconnect) closes the catalog sessions.
    engine.explorer_fingerprints(&id, &listed).await.unwrap();
    engine.reconnect(&id);
    assert!(engine.sessions.lock().is_empty());
    // A local file: one catalog session for both lanes.
    let f = fixture(EnvTag::None);
    f.engine.list_objects_in(&f.conn_id, "main", Lane::Background).await.unwrap();
    f.engine.list_objects(&f.conn_id, "main").await.unwrap();
    let keys: Vec<String> = f.engine.sessions.lock().keys().map(|(_, t)| t.clone()).collect();
    assert_eq!(keys, vec![meta_tab()]);
}

/// A server that refuses a second session (a per-user session limit): the
/// background work runs on the user's catalog session, as before there were two.
#[tokio::test]
async fn background_work_falls_back_when_its_session_cant_open() {
    let mut reg = ConnectorRegistry::new();
    reg.register(Arc::new(SlowScan(Arc::default(), Arc::default(), 1)));
    let ws = Arc::new(Workspace::open_in_memory().unwrap());
    let p = ws
        .save_connection(ConnectionProfile {
            id: String::new(),
            name: "Capped".into(),
            config: ConnectionConfig::new(ConnectorKind::Clickhouse, AuthMethod::None),
            color: None,
            env: EnvTag::None,
            folder_id: None,
            has_secret: false,
            ai_policy: Default::default(),
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    let engine = QueryEngine::new(reg, ws, Arc::new(MemoryStore::default()), Arc::new(ResultStore::new()), Arc::new(CollectingSink::default()));
    engine.object_ddl(&p.id, "a", "t", databrain_connector_core::ObjectKind::Table).await.unwrap();
    let fps = engine.explorer_fingerprints(&p.id, &["a".to_string()]).await.unwrap().unwrap();
    assert_eq!(fps.len(), 1);
    let keys: Vec<String> = engine.sessions.lock().keys().map(|(_, t)| t.clone()).collect();
    assert_eq!(keys, vec![meta_tab()]);
}

/// How a script splits depends on which connections exist only for the
/// user's own runs: theirs read a combined query's parts in their
/// connections' dialects; the assistant's, MCP's and jobs' in the tab's.
#[test]
fn only_the_users_runs_split_parts_by_their_connection() {
    let f = fixture(EnvTag::None);
    let mut my = f.ws.get_connection(&f.conn_id).unwrap();
    my.id = String::new();
    my.name = "my".into();
    my.config.kind = ConnectorKind::Mysql;
    my.config.file_path = None;
    my.config.host = Some("db.invalid".into());
    f.ws.save_connection(my).unwrap();
    let p = f.ws.get_connection(&f.conn_id).unwrap();
    let text = "with a as (@my select 'a\\'; select 3; x' y) select * from a; select 2";
    let n = |o: Origin| f.engine.plan_from(&p, text, o, None).len();
    assert_eq!((n(Origin::User), n(Origin::Cli), n(Origin::Job)), (2, 2, 2));
    let tab = f.engine.plan(&p, text).len();
    assert_ne!(tab, 2, "the tab's dialect alone splits it elsewhere");
    for o in [Origin::Ai, Origin::Mcp, Origin::Explorer] {
        assert_eq!(n(o), tab, "{o:?}");
    }
}

/// The assistant's combined query (with a scope): a part naming an id in
/// the scope is read in its connection's dialect; by name, or by an id
/// outside it, in the tab's, so the split says nothing of other connections.
#[test]
fn the_assistants_scoped_parts_split_in_their_dialect() {
    let f = fixture(EnvTag::None);
    let mut my = f.ws.get_connection(&f.conn_id).unwrap();
    my.id = String::new();
    my.name = "my".into();
    my.config.kind = ConnectorKind::Mysql;
    my.config.file_path = None;
    my.config.host = Some("db.invalid".into());
    let my = f.ws.save_connection(my).unwrap().id;
    let p = f.ws.get_connection(&f.conn_id).unwrap();
    let text = |r: &str| format!("with a as (@{r} select 'a\\'; select 3; x' y) select * from a; select 2");
    let scope = vec![my.clone()];
    let split = |t: &str, scope: Option<&[String]>| f.engine.plan_from(&p, t, Origin::Ai, scope).len();
    assert_eq!(split(&text(&format!("id:{my}")), Some(&scope)), 2, "an id in the scope: MySQL's dialect");
    let tab = f.engine.plan(&p, &text("my")).len();
    assert_ne!(tab, 2);
    assert_eq!(split(&text("my"), Some(&scope)), tab, "by name: the tab's");
    assert_eq!(split(&text(&format!("id:{my}")), Some(&[])), tab, "an id outside it: the tab's");
    assert_eq!(split(&text(&format!("id:{my}")), None), tab, "no scope: the tab's");
}

// ------------------------------------------------------------ running queries

const SLOW: &str = "with recursive c(x) as (select 1 union all select x+1 from c) select count(*) from c";

/// Until `job`'s statement has started (a stop before it fails no statement).
async fn until_started(sink: &CollectingSink, job: &str) {
    for _ in 0..500 {
        if sink.0.lock().iter().any(|e| matches!(e, JobEvent::StatementStarted { job_id, .. } if job_id == job)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{job} never started");
}

async fn until_listed(engine: &QueryEngine, job: &str) -> databrain_workspace::RunningQuery {
    for _ in 0..500 {
        if let Some(r) = engine.running_everywhere().into_iter().find(|r| r.id == job) {
            return r;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{job} never listed");
}

/// A run is listed while it runs (a claim that isn't a run is not), and a
/// stop for a reason fails its statement with it, in history too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_is_listed_and_stopped_for_a_reason() {
    let f = fixture(EnvTag::None);
    f.engine.jobs.lock().insert(
        "claim".into(),
        JobHandle {
            connection_id: f.conn_id.clone(),
            tab_id: "edit".into(),
            session_key: "edit".into(),
            cancel: CancellationToken::new(),
            tab_closed: false,
            run: None,
        },
    );
    let mut r = req(&f, &format!("{SLOW}; select 2"));
    r.row_limit = None;
    let job = started(f.engine.run(r).unwrap());
    let listed = until_listed(&f.engine, &job).await;
    assert_eq!((listed.statement, listed.statements), (1, 2));
    until_started(&f.sink, &job).await;
    assert_eq!(listed.place, databrain_workspace::RunPlace::Tab { tab: "tab1".into() });
    assert!(listed.sql.starts_with("with recursive") && !listed.stopping, "{listed:?}");
    assert_eq!(f.engine.running().len(), 1, "the edit's claim isn't a running query");
    f.engine.jobs.lock().remove("claim");

    assert!(f.engine.cancel_with(&job, crate::StopBy::History, "Stopped by the user in DataBrain (History)"));
    assert!(f.engine.cancel_with(&job, crate::StopBy::History, "a second reason") || !f.engine.is_running(&job));
    let evs = wait_job(&f, &job).await;
    let failed = evs.iter().find_map(|e| match e {
        JobEvent::StatementFailed { error, .. } => Some(error.clone()),
        _ => None,
    });
    let failed = failed.expect("the statement failed");
    assert_eq!(
        (failed.kind.as_str(), failed.code.as_deref(), failed.message.as_str()),
        ("cancelled", Some(crate::STOPPED), "Stopped by the user in DataBrain (History)")
    );
    assert!(
        matches!(evs.last(), Some(JobEvent::JobFinished { status: RunStatus::Cancelled, stop_reason: Some(r), .. }) if r == "Stopped by the user in DataBrain (History)"),
        "{:?}",
        evs.last()
    );
    let h = f.ws.list_history(&Default::default()).unwrap();
    assert_eq!((h[0].status, h[0].error.as_deref()), (RunStatus::Cancelled, Some("Stopped by the user in DataBrain (History)")));
    assert!(f.engine.running().is_empty());
}

/// A plain Stop (a tab's, Ctrl-C) is as before: no reason, no error kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plain_stop_has_no_reason() {
    let f = fixture(EnvTag::None);
    let job = started(f.engine.run(req(&f, SLOW)).unwrap());
    until_listed(&f.engine, &job).await;
    // Started: a stop before it fails no statement and writes no history.
    until_started(&f.sink, &job).await;
    assert!(f.engine.cancel(&job));
    let evs = wait_job(&f, &job).await;
    assert!(matches!(evs.last(), Some(JobEvent::JobFinished { status: RunStatus::Cancelled, stop_reason: None, .. })), "{:?}", evs.last());
    let h = f.ws.list_history(&Default::default()).unwrap();
    assert_eq!((h[0].status, h[0].error.as_deref()), (RunStatus::Cancelled, None));
}

/// A caller waiting on a run stopped for a reason (the assistant, `dbr -i`)
/// gets the reason on the statements that never ran too, not "done".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiter_sees_the_reason_on_statements_not_run() {
    let f = fixture(EnvTag::None);
    let mut r = req(&f, &format!("{SLOW}; select 2"));
    (r.row_limit, r.confirmed, r.tab_id) = (None, true, "ai:chat".into());
    let stopper = {
        let engine = f.engine.clone();
        tokio::spawn(async move {
            for _ in 0..500 {
                if let Some(run) = engine.running().into_iter().next() {
                    return engine.cancel_with(&run.id, crate::StopBy::Assistant, "Stopped by the assistant");
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            false
        })
    };
    let hub = EventHub::new(Arc::new(CollectingSink::default()));
    let out = f.engine.run_and_wait(&hub, r, None).await.unwrap();
    assert!(stopper.await.unwrap());
    let why = |i: usize| out[i].error.as_ref().map(|e| (e.code.clone(), e.message.clone()));
    assert_eq!(why(0), Some((Some(crate::STOPPED.into()), "Stopped by the assistant".into())));
    assert_eq!(why(1), Some((Some(crate::STOPPED.into()), "Stopped by the assistant".into())), "the statement it didn't get to");

    // A plain cancel (the caller's own token) leaves the unrun one as before.
    let mut r = req(&f, &format!("{SLOW}; select 2"));
    (r.row_limit, r.confirmed, r.tab_id) = (None, true, "ai:chat".into());
    let token = CancellationToken::new();
    let (t, engine, sink) = (token.clone(), f.engine.clone(), f.sink.clone());
    tokio::spawn(async move {
        // Once its statement runs: a stop before it fails none.
        for _ in 0..500 {
            if let Some(run) = engine.running().into_iter().next() {
                until_started(&sink, &run.id).await;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        t.cancel();
    });
    let out = f.engine.run_and_wait(&hub, r, Some(token)).await.unwrap();
    assert_eq!(out[0].error.as_ref().map(|e| e.kind.as_str()), Some("cancelled"));
    assert!(out[0].error.as_ref().unwrap().code.is_none());
    assert!(out[1].error.is_none());
}

/// A run waited on within a time limit (the assistant's, MCP's): one that
/// ends in time returns its rows; one that doesn't is stopped on the server
/// with the limit's reason (the statements it didn't get to too), is no
/// longer running when the wait returns, and the history says why. Without
/// a limit it runs on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_over_its_time_limit_is_stopped_with_the_reason() {
    let f = fixture(EnvTag::None);
    let hub = EventHub::new(Arc::new(CollectingSink::default()));
    let limit = TimeLimit { after: Duration::from_millis(200), reason: "Stopped after 200 ms (the limit)".into() };
    let ai = |sql: &str| {
        let mut r = req(&f, sql);
        (r.row_limit, r.confirmed, r.tab_id, r.origin) = (None, true, "ai:chat".into(), Origin::Ai);
        r
    };

    let out = f.engine.run_and_wait_within(&hub, ai("select 1 as x"), None, Some(&limit)).await.unwrap();
    assert!(out[0].error.is_none(), "{:?}", out[0].error);
    assert_eq!(out[0].result.as_ref().map(|r| r.total_rows), Some(1));

    let t0 = std::time::Instant::now();
    let out = f.engine.run_and_wait_within(&hub, ai(&format!("{SLOW}; select 2")), None, Some(&limit)).await.unwrap();
    assert!(t0.elapsed() < Duration::from_secs(20), "stopped, not left to run: {:?}", t0.elapsed());
    let why = |i: usize| out[i].error.as_ref().map(|e| (e.kind.clone(), e.code.clone(), e.message.clone()));
    let stopped = Some(("cancelled".to_string(), Some(crate::STOPPED.to_string()), limit.reason.clone()));
    assert_eq!(why(0), stopped);
    assert_eq!(why(1), stopped, "the statement it didn't get to");
    assert!(f.engine.running().is_empty(), "not running once the wait returns");
    let h = f.ws.list_history(&Default::default()).unwrap();
    assert_eq!((h[0].status, h[0].error.as_deref()), (RunStatus::Cancelled, Some(limit.reason.as_str())));
    // The tab is free for the next run.
    let out = f.engine.run_and_wait_within(&hub, ai("select 3 as y"), None, Some(&limit)).await.unwrap();
    assert_eq!(out[0].result.as_ref().map(|r| r.total_rows), Some(1));

    // No limit: still running well past it, until stopped.
    let token = CancellationToken::new();
    let waiting = {
        let (engine, t, r) = (f.engine.clone(), token.clone(), ai(SLOW));
        tokio::spawn(async move { engine.run_and_wait_within(&EventHub::new(Arc::new(CollectingSink::default())), r, Some(t), None).await })
    };
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(f.engine.running().len(), 1, "runs on without a limit");
    assert!(!waiting.is_finished());
    token.cancel();
    let out = tokio::time::timeout(Duration::from_secs(20), waiting).await.unwrap().unwrap().unwrap();
    assert_eq!(out[0].error.as_ref().map(|e| (e.kind.as_str(), e.code.is_none())), Some(("cancelled", true)));
}

/// Two engines on one workspace file (the app and the MCP server): a run
/// that lasts is published and listed by the other, which stops it through
/// the file; one that ends at once is never written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_process_lists_and_stops_a_run() {
    let dir = std::env::temp_dir().join(format!("databrain-qe-running-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("data.db");
    let open = |kind: &str| {
        let ws = Arc::new(Workspace::open(dir.join("workspace.db")).unwrap());
        let mut reg = ConnectorRegistry::new();
        reg.register(Arc::new(SqliteConnector));
        let sink = Arc::new(CollectingSink::default());
        let engine = QueryEngine::new(reg, ws.clone(), Arc::new(MemoryStore::default()), Arc::new(ResultStore::new()), sink.clone());
        engine.set_owner_kind(kind);
        engine.set_publish_interval(Duration::from_millis(50));
        (engine, ws, sink)
    };
    let (app, app_ws, app_sink) = open("app");
    let (mcp, _mcp_ws, mcp_sink) = open("mcp");
    assert!(app.owner().starts_with("app:") && mcp.owner().starts_with("mcp:"));
    let conn = app_ws
        .save_connection(ConnectionProfile {
            id: String::new(),
            name: "Local".into(),
            config: {
                let mut c = ConnectionConfig::new(ConnectorKind::Sqlite, AuthMethod::None);
                c.file_path = Some(db.to_string_lossy().into());
                c
            },
            color: None,
            env: EnvTag::None,
            folder_id: None,
            has_secret: false,
            ai_policy: Default::default(),
            created_at: 0,
            updated_at: 0,
        })
        .unwrap()
        .id;
    let run = |sql: &str| RunRequest {
        connection_id: conn.clone(),
        tab_id: "ai:mcp".into(),
        sql: sql.into(),
        base_offset: 0,
        row_limit: None,
        confirmed: true,
        origin: Origin::Mcp,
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
    // Over at once: the other engine never sees it.
    let quick = started(mcp.run(run("select 1")).unwrap());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!app.running_everywhere().iter().any(|r| r.id == quick));

    let mut r = run(SLOW);
    r.tab_id = "ai:mcp".into();
    let job = started(mcp.run(r).unwrap());
    let seen = until_listed(&app, &job).await;
    until_started(&mcp_sink, &job).await;
    assert!(seen.owner.starts_with("mcp:") && seen.place == databrain_workspace::RunPlace::Mcp, "{seen:?}");
    // The app asks; the MCP server's next publish stops it with the reason.
    assert!(app_ws.running_ask_stop(&job, "Stopped by the user in DataBrain (History)", now_ms()).unwrap());
    for _ in 0..500 {
        if !mcp.is_running(&job) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!mcp.is_running(&job), "stopped through the workspace");
    let h = app_ws.list_history(&Default::default()).unwrap();
    assert_eq!(h[0].error.as_deref(), Some("Stopped by the user in DataBrain (History)"));
    // And it leaves the list once its process published again.
    for _ in 0..100 {
        if !app.running_everywhere().iter().any(|r| r.id == job) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!app.running_everywhere().iter().any(|r| r.id == job));
    drop(app_sink);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A process that ends removes what it published, and its publisher writes
/// nothing after that (a tick that had its list before can't put it back).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ending_process_unpublishes_for_good() {
    let f = fixture(EnvTag::None);
    f.engine.set_owner_kind("cli");
    f.engine.set_publish_interval(Duration::from_millis(20));
    let job = started(f.engine.run(req(&f, SLOW)).unwrap());
    let other = |ws: &Workspace| ws.running_others("app:0:x", now_ms()).unwrap();
    for _ in 0..500 {
        if other(&f.ws).iter().any(|r| r.id == job) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(other(&f.ws).iter().any(|r| r.id == job), "published");
    f.engine.unpublish();
    assert!(other(&f.ws).is_empty());
    // Still running, ticks go on: nothing comes back.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(f.engine.is_running(&job) && other(&f.ws).is_empty());
    f.engine.cancel(&job);
    wait_job(&f, &job).await;
}

// ------------------------------------------------------------------ traces

/// The traces of a run's statements, from history, in run order.
fn traces(f: &Fixture) -> Vec<Option<crate::QueryTrace>> {
    let mut h = f.ws.list_history(&Default::default()).unwrap();
    h.reverse();
    h.iter().map(|e| f.ws.history_trace(e.id).unwrap().map(|t| serde_json::from_str(&t).expect("a trace"))).collect()
}

/// Each statement keeps its trace with its history row and sends it with
/// its event: the first one opens the session and carries the run's plan
/// time, the next ones find it open; a read says how many rows it fetched.
#[tokio::test]
async fn each_statement_keeps_its_trace() {
    use crate::trace::Phase;
    let f = fixture(EnvTag::None);
    let job = started(f.engine.run(req(&f, "create table t(a int); insert into t values (1), (2), (3); select a from t")).unwrap());
    let evs = wait_job(&f, &job).await;
    let t: Vec<crate::QueryTrace> = traces(&f).into_iter().map(|t| t.expect("traced by default")).collect();
    assert_eq!(t.len(), 3);
    assert!(t[0].plan_us.is_some() && t[1].plan_us.is_none(), "the plan time is the first statement's");
    assert_eq!(t[0].session.as_ref().map(|s| s.cached), Some(false), "{:?}", t[0]);
    assert!(t[0].session.as_ref().unwrap().connect_us.is_some());
    assert_eq!(t[2].session.as_ref().map(|s| s.cached), Some(true));
    for p in [Phase::Session, Phase::Submit, Phase::Server] {
        assert!(t[2].phase(p).is_some(), "{p:?}: {:?}", t[2].phases);
    }
    assert_eq!(t[2].fetch.as_ref().map(|x| x.rows), Some(3));
    // Phases begin in order, and inside the statement's time.
    let starts: Vec<u64> = t[2].phases.iter().map(|p| p.start_us).collect();
    assert!(starts.windows(2).all(|w| w[0] <= w[1]), "{:?}", t[2].phases);
    // The event carries the same trace.
    let sent: Vec<_> = evs.iter().filter_map(|e| if let JobEvent::StatementFinished { trace, .. } = e { trace.clone() } else { None }).collect();
    assert_eq!(sent.len(), 3);
    assert_eq!(*sent[2], t[2]);
    assert!(!t[0].confirmed, "nothing to confirm");
}

/// The live phases of statement `index` of a run's events, in order:
/// (phase, session step, µs from the statement's start).
fn live_phases(evs: &[JobEvent], index: usize) -> Vec<(crate::trace::Phase, Option<crate::trace::SessionStep>, u64)> {
    evs.iter()
        .filter_map(|e| match e {
            JobEvent::PhaseStarted { index: i, phase, step, at_us, .. } if *i == index => Some((*phase, *step, *at_us)),
            _ => None,
        })
        .collect()
}

/// Each phase is said as it begins, before the statement ends: opening the
/// session step by step, then sending, the server, the first rows, the
/// fetch and finishing; a session found open says no steps. The phases
/// said are those the trace then keeps.
#[tokio::test]
async fn a_running_statement_says_each_phase_as_it_begins() {
    use crate::trace::{Phase, SessionStep};
    let f = fixture(EnvTag::None);
    // Said from the start (by default only past `LIVE_AFTER`).
    f.engine.set_live_phases_after(Duration::ZERO);
    let job = started(f.engine.run(req(&f, "create table t(a int); insert into t values (1), (2), (3); select a from t")).unwrap());
    let evs = wait_job(&f, &job).await;
    let first = live_phases(&evs, 0);
    let phases: Vec<Phase> = first.iter().filter(|(_, s, _)| s.is_none()).map(|(p, _, _)| *p).collect();
    assert_eq!(phases[..3], [Phase::Session, Phase::Submit, Phase::Server], "{first:?}");
    let steps: Vec<SessionStep> = first.iter().filter_map(|(_, s, _)| *s).collect();
    assert_eq!(steps, [SessionStep::Prepare, SessionStep::Credentials, SessionStep::Connect], "{first:?}");
    assert!(first.iter().filter(|(_, s, _)| s.is_some()).all(|(p, _, _)| *p == Phase::Session));
    // In order, and each before the statement's end.
    for i in 0..3 {
        let l = live_phases(&evs, i);
        assert!(l.windows(2).all(|w| w[0].2 <= w[1].2), "{l:?}");
        let ended = evs.iter().position(|e| matches!(e, JobEvent::StatementFinished { index, .. } if *index == i)).unwrap();
        let last_said = evs.iter().rposition(|e| matches!(e, JobEvent::PhaseStarted { index, .. } if *index == i)).unwrap();
        assert!(last_said < ended, "statement {i}");
    }
    let read = live_phases(&evs, 2);
    assert!(read.iter().all(|(_, s, _)| s.is_none()), "the session was open: no steps {read:?}");
    let said: Vec<Phase> = read.iter().map(|(p, _, _)| *p).collect();
    assert_eq!(said, [Phase::Session, Phase::Submit, Phase::Server, Phase::FirstRow, Phase::Fetch, Phase::Finish]);
    // The trace keeps the same phases, beginning where they were said.
    let t = traces(&f).pop().flatten().unwrap();
    for (p, _, at) in &read {
        let kept = t.phase(*p).unwrap_or_else(|| panic!("{p:?} kept: {:?}", t.phases));
        assert!(kept.start_us.abs_diff(*at) < 2_000, "{p:?}: said at {at}, kept at {}", kept.start_us);
    }
}

/// A write on a manual-commit session that opens the session to send BEGIN
/// says BEGIN, then the session's steps, as they begin.
#[tokio::test]
async fn a_manual_commit_write_says_begin_and_the_session_it_opens() {
    use crate::trace::{Phase, SessionStep};
    let f = fixture(EnvTag::None);
    f.engine.set_live_phases_after(Duration::ZERO);
    f.engine.set_manual_commit("tab1", true);
    let job = started(f.engine.run(RunRequest { confirmed: true, ..req(&f, "create table t (a int)") }).unwrap());
    let evs = wait_job(&f, &job).await;
    let l = live_phases(&evs, 0);
    assert_eq!(l.first().map(|x| x.0), Some(Phase::Begin), "{l:?}");
    let begin_steps: Vec<SessionStep> = l.iter().take_while(|(p, s, _)| *p == Phase::Begin || s.is_some()).filter_map(|(_, s, _)| *s).collect();
    assert_eq!(begin_steps, [SessionStep::Prepare, SessionStep::Credentials, SessionStep::Connect], "{l:?}");
    // A read on it sends no BEGIN.
    let job = started(f.engine.run(req(&f, "select 1")).unwrap());
    let evs = wait_job(&f, &job).await;
    assert!(live_phases(&evs, 0).iter().all(|(p, _, _)| *p != Phase::Begin));
}

/// A quick statement says no phase live: only its trace comes, with its
/// result.
#[tokio::test]
async fn a_quick_statement_says_no_phase() {
    let f = fixture(EnvTag::None);
    let job = started(f.engine.run(req(&f, "select 1; select 2")).unwrap());
    let evs = wait_job(&f, &job).await;
    assert!(evs.iter().all(|e| !matches!(e, JobEvent::PhaseStarted { .. })), "{evs:?}");
    assert!(evs.iter().any(|e| matches!(e, JobEvent::StatementFinished { trace: Some(_), .. })));
}

/// A slow statement, once it has run `LIVE_AFTER`, says the phases so far
/// in order and that it is on the server while it is, and that it is
/// stopping once asked, before it ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_statement_says_where_it_is_while_it_runs() {
    use crate::trace::Phase;
    let f = fixture(EnvTag::None);
    let mut r = req(&f, SLOW);
    r.row_limit = None;
    let job = started(f.engine.run(r).unwrap());
    let said = |p: Phase| f.sink.0.lock().iter().any(|e| matches!(e, JobEvent::PhaseStarted { job_id, phase, .. } if *job_id == job && *phase == p));
    for _ in 0..500 {
        if said(Phase::Server) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(said(Phase::Server) && f.engine.is_running(&job), "on the server, said while it runs");
    assert!(!said(Phase::Stop));
    let so_far: Vec<Phase> = live_phases(&f.sink.0.lock().iter().filter(|e| e.job_id() == job).cloned().collect::<Vec<_>>(), 0)
        .iter()
        .filter(|(_, s, _)| s.is_none())
        .map(|(p, _, _)| *p)
        .collect();
    assert_eq!(so_far[..3], [Phase::Session, Phase::Submit, Phase::Server], "held, then said in order");
    assert!(f.engine.cancel(&job));
    let evs = wait_job(&f, &job).await;
    let stop = evs.iter().position(|e| matches!(e, JobEvent::PhaseStarted { phase: Phase::Stop, .. })).expect("stopping said");
    let failed = evs.iter().position(|e| matches!(e, JobEvent::StatementFailed { .. })).unwrap();
    assert!(stop < failed);
}

/// With traces off, a stopped statement says nothing live either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn traces_off_say_no_phase_when_stopped() {
    let f = fixture(EnvTag::None);
    f.ws.set_setting(databrain_workspace::TRACE_SETTING, &serde_json::json!(false)).unwrap();
    f.engine.set_live_phases_after(Duration::ZERO);
    let mut r = req(&f, SLOW);
    r.row_limit = None;
    let job = started(f.engine.run(r).unwrap());
    until_started(&f.sink, &job).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(f.engine.cancel(&job));
    let evs = wait_job(&f, &job).await;
    assert!(evs.iter().any(|e| matches!(e, JobEvent::StatementFailed { .. })));
    assert!(evs.iter().all(|e| !matches!(e, JobEvent::PhaseStarted { .. })));
}

/// With traces off nothing is kept or sent; History is as before.
#[tokio::test]
async fn traces_off_keep_nothing() {
    let f = fixture(EnvTag::None);
    f.ws.set_setting(databrain_workspace::TRACE_SETTING, &serde_json::json!(false)).unwrap();
    let job = started(f.engine.run(req(&f, "select 1; select nope")).unwrap());
    let evs = wait_job(&f, &job).await;
    assert_eq!(traces(&f), [None, None]);
    assert!(evs.iter().all(|e| !matches!(e, JobEvent::StatementFinished { trace: Some(_), .. } | JobEvent::StatementFailed { trace: Some(_), .. })));
    assert!(evs.iter().all(|e| !matches!(e, JobEvent::PhaseStarted { .. })), "no live phases either");
    let h = f.ws.list_history(&Default::default()).unwrap();
    assert_eq!(h.len(), 2);
    assert!(h[0].error.as_deref().is_some_and(|e| e.contains("nope")), "History keeps the error as before");
    // On again: kept again, once the setting is read again (at most a second later).
    f.ws.set_setting(databrain_workspace::TRACE_SETTING, &serde_json::json!(true)).unwrap();
    let job = started(f.engine.run(req(&f, "select 1")).unwrap());
    wait_job(&f, &job).await;
    assert!(traces(&f).last().unwrap().is_none(), "read at most once a second");
    *f.engine.trace_read.lock() = None;
    let job = started(f.engine.run(req(&f, "select 1")).unwrap());
    wait_job(&f, &job).await;
    assert!(traces(&f).last().unwrap().is_some());
}

/// Waiting for the session (here the credential store, as a keychain
/// prompt would) is the session's time, never the server's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waiting_for_the_session_is_not_server_time() {
    use crate::trace::Phase;
    struct Slow;
    impl SecretStore for Slow {
        fn get(&self, _: &databrain_auth::SecretRef) -> std::result::Result<Option<SecretString>, databrain_auth::AuthError> {
            std::thread::sleep(Duration::from_millis(600));
            Ok(None)
        }
        fn set(&self, _: &databrain_auth::SecretRef, _: &SecretString) -> std::result::Result<(), databrain_auth::AuthError> {
            Ok(())
        }
        fn delete(&self, _: &databrain_auth::SecretRef) -> std::result::Result<(), databrain_auth::AuthError> {
            Ok(())
        }
    }
    let f = fixture_with_store(EnvTag::None, Arc::new(Slow));
    let mut p = f.ws.get_connection(&f.conn_id).unwrap();
    p.config.auth = AuthMethod::Password { user: "u".into() };
    f.ws.save_connection(p).unwrap();
    let job = started(f.engine.run(req(&f, "select 1")).unwrap());
    wait_job(&f, &job).await;
    let t = traces(&f).pop().flatten().unwrap();
    let session = t.phase(Phase::Session).unwrap().us;
    let server = t.phase(Phase::Server).unwrap().us;
    assert!(session >= 500_000, "{t:?}");
    assert!(t.session.as_ref().unwrap().credentials_us.unwrap() >= 500_000, "{t:?}");
    assert!(server < 300_000, "the wait isn't the server's: {t:?}");
}

/// A stopped statement says who stopped it and how long it took to end:
/// from History, the time limit, a plain Stop.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stopped_statement_says_who_stopped_it() {
    use crate::trace::{Phase, StopBy};
    let f = fixture(EnvTag::None);
    let stop_of = |f: &Fixture| traces(f).pop().flatten().unwrap().stop.expect("stopped");
    // From History.
    let mut r = req(&f, SLOW);
    r.row_limit = None;
    let job = started(f.engine.run(r).unwrap());
    until_started(&f.sink, &job).await;
    assert!(f.engine.cancel_with(&job, StopBy::History, "Stopped by the user in DataBrain (History)"));
    wait_job(&f, &job).await;
    let s = stop_of(&f);
    assert_eq!(s.by, StopBy::History);
    assert!(s.stop_us.is_some());
    assert!(traces(&f).pop().flatten().unwrap().phase(Phase::Stop).is_some());
    // A plain Stop.
    let mut r = req(&f, SLOW);
    (r.row_limit, r.tab_id) = (None, "tab2".into());
    let job = started(f.engine.run(r).unwrap());
    until_started(&f.sink, &job).await;
    assert!(f.engine.cancel(&job));
    wait_job(&f, &job).await;
    assert_eq!(stop_of(&f).by, StopBy::Stop);
    // The time limit.
    let hub = EventHub::new(Arc::new(CollectingSink::default()));
    let limit = TimeLimit { after: Duration::from_millis(200), reason: "Stopped after 200 ms (the limit)".into() };
    let mut r = req(&f, SLOW);
    (r.row_limit, r.confirmed, r.tab_id, r.origin) = (None, true, "ai:chat".into(), Origin::Ai);
    f.engine.run_and_wait_within(&hub, r, None, Some(&limit)).await.unwrap();
    assert_eq!(stop_of(&f).by, StopBy::TimeLimit);
    // Its tab closed.
    let mut r = req(&f, SLOW);
    (r.row_limit, r.tab_id) = (None, "tab3".into());
    let job = started(f.engine.run(r).unwrap());
    until_started(&f.sink, &job).await;
    f.engine.close_tab("tab3");
    wait_job(&f, &job).await;
    assert_eq!(stop_of(&f).by, StopBy::TabClosed);
    // A statement that ended on its own wasn't stopped.
    let job = started(f.engine.run(req(&f, "select 1")).unwrap());
    wait_job(&f, &job).await;
    assert!(traces(&f).pop().flatten().unwrap().stop.is_none());
}

/// The trace holds numbers and DataBrain's codes, never the SQL, a secret
/// in it, or the error's text; History keeps its redacted error as before.
#[tokio::test]
async fn a_trace_holds_no_sql_or_error_text() {
    let f = fixture(EnvTag::None);
    let job = started(f.engine.run(req(&f, "CREATE USER u IDENTIFIED BY 'pw-secret-1'")).unwrap());
    wait_job(&f, &job).await;
    let h = f.ws.list_history(&Default::default()).unwrap();
    let raw = f.ws.history_trace(h[0].id).unwrap().expect("a failed statement is traced too");
    for leak in ["pw-secret-1", "CREATE", "USER", "syntax", "near"] {
        assert!(!raw.to_lowercase().contains(&leak.to_lowercase()), "{leak} in {raw}");
    }
    assert!(raw.contains("\"phases\"") && raw.contains("\"session\""), "{raw}");
    let error = h[0].error.as_deref().unwrap();
    assert!(!error.contains("pw-secret-1") && !h[0].sql.contains("pw-secret-1"), "History redacts as before: {error} / {}", h[0].sql);
}

/// A run that was confirmed says so on its first statement.
#[tokio::test]
async fn a_confirmed_run_says_so() {
    let f = fixture(EnvTag::Prod);
    let job = started(f.engine.run(req(&f, "select 1")).unwrap());
    wait_job(&f, &job).await;
    assert!(!traces(&f).pop().flatten().unwrap().confirmed, "a read on production isn't asked");
    let mut r = req(&f, "create table t(a int)");
    assert!(matches!(f.engine.run(r.clone()).unwrap(), RunResponse::NeedsConfirmation { .. }));
    r.confirmed = true;
    let job = started(f.engine.run(r).unwrap());
    wait_job(&f, &job).await;
    assert!(traces(&f).pop().flatten().unwrap().confirmed);
    // Confirmed where nothing asked (a caller that always confirms): not said.
    let mut r = req(&f, "select 2");
    r.confirmed = true;
    let job = started(f.engine.run(r).unwrap());
    wait_job(&f, &job).await;
    assert!(!traces(&f).pop().flatten().unwrap().confirmed);
}

/// What the server reports with the result goes into the trace, merged;
/// the report isn't the server's answer (its time ends at the first rows).
#[tokio::test]
async fn the_servers_report_goes_into_the_trace() {
    use crate::trace::{Clock, Phase};
    use databrain_connector_core::arrow::array::{Int64Array, RecordBatch};
    use databrain_connector_core::arrow::datatypes::{DataType, Field, Schema};
    use databrain_connector_core::{ExecSummary, QueryStream, ServerReport, ServerRetry, StreamEvent};
    let f = fixture(EnvTag::None);
    let r = req(&f, "select 1");
    let profile = f.ws.get_connection(&f.conn_id).unwrap();
    let stmt = f.engine.plan(&profile, "select 1").remove(0);
    let schema = Arc::new(Schema::new(vec![Field::new("a", DataType::Int64, true)]));
    let batch = RecordBatch::try_new(schema.clone(), vec![Arc::new(Int64Array::from(vec![1, 2]))]).unwrap();
    let (tx, stream) = QueryStream::channel(8);
    tokio::spawn(async move {
        tx.send(StreamEvent::Server(ServerReport::id("q-1"))).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        tx.send(StreamEvent::Server(ServerReport {
            bytes_scanned: Some(512),
            retries: vec![ServerRetry { what: "connect".into(), ms: 3 }],
            ..Default::default()
        }))
        .await;
        tx.send(StreamEvent::Schema(schema)).await;
        tx.send(StreamEvent::Batch(batch)).await;
        tx.send(StreamEvent::Done(ExecSummary::default())).await;
    });
    let mut clock = Clock::new(true, Instant::now());
    f.engine.collect_stream("rep", &r, &stmt, None, CancellationToken::new(), stream, &mut clock, Instant::now(), None, None).await.unwrap();
    let t = clock.finish().unwrap();
    let s = t.server.clone().expect("reported");
    assert_eq!((s.query_id.as_deref(), s.bytes_scanned, s.retries.len()), (Some("q-1"), Some(512), 1));
    assert!(t.phase(Phase::Server).unwrap().us >= 25_000, "the reports aren't the first answer: {:?}", t.phases);
}

/// "Find runs again on the server": off, no session's id is read; on, one
/// read per session (not per statement), and each statement's trace has
/// it; with traces off nothing is read. Server details' first click reads
/// it on request, once.
#[tokio::test]
async fn a_sessions_server_id_is_read_only_when_asked() {
    use std::sync::atomic::Ordering::Relaxed;
    let f = fixture(EnvTag::None);
    let reads = |f: &Fixture| f.engine.session_id_reads.load(Relaxed);
    let last = |f: &Fixture| traces(f).pop().flatten().unwrap();
    let job = started(f.engine.run(req(&f, "select 1; select 2")).unwrap());
    wait_job(&f, &job).await;
    assert_eq!(reads(&f), 0, "off by default");
    assert_eq!(last(&f).session_id, None);
    // On demand (Server details): read once, then kept.
    assert_eq!(f.engine.session_server_id(&f.conn_id, "tab1").await.unwrap().as_deref(), Some("4242"));
    assert_eq!(f.engine.session_server_id(&f.conn_id, "tab1").await.unwrap().as_deref(), Some("4242"));
    assert_eq!(reads(&f), 1);
    assert_eq!(f.engine.session_server_id(&f.conn_id, "no-such-tab").await.unwrap(), None, "no session open there");

    // On: read when a session opens, once for its statements.
    f.ws.set_setting(databrain_workspace::TRACE_SESSION_IDS_SETTING, &serde_json::json!(true)).unwrap();
    let mut r = req(&f, "select 1; select 2; select 3");
    r.tab_id = "tab2".into();
    let job = started(f.engine.run(r).unwrap());
    wait_job(&f, &job).await;
    assert_eq!(reads(&f), 2, "one read for the new session");
    assert_eq!(last(&f).session_id.as_deref(), Some("4242"));

    // Traces off: nothing read, even with the setting on.
    f.ws.set_setting(databrain_workspace::TRACE_SETTING, &serde_json::json!(false)).unwrap();
    *f.engine.trace_read.lock() = None;
    let mut r = req(&f, "select 1");
    r.tab_id = "tab3".into();
    let job = started(f.engine.run(r).unwrap());
    wait_job(&f, &job).await;
    assert_eq!(reads(&f), 2);
}

/// Server details' read never runs beside a statement in the same session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sessions_server_id_waits_for_its_statement() {
    let f = fixture(EnvTag::None);
    let mut r = req(&f, SLOW);
    r.row_limit = None;
    let job = started(f.engine.run(r).unwrap());
    until_started(&f.sink, &job).await;
    // The statement starts before its session is open (slow on Windows): wait for the session.
    let key = (f.conn_id.clone(), "tab1".to_string());
    for _ in 0..500 {
        if f.engine.sessions.lock().contains_key(&key) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let e = f.engine.session_server_id(&f.conn_id, "tab1").await.unwrap_err();
    assert!(e.message.contains("A query is running"), "{e:?}");
    assert_eq!(f.engine.session_id_reads.load(std::sync::atomic::Ordering::Relaxed), 0);
    f.engine.cancel(&job);
    wait_job(&f, &job).await;
    assert_eq!(f.engine.session_server_id(&f.conn_id, "tab1").await.unwrap().as_deref(), Some("4242"), "once it ended");
}

/// Running now says where a running statement is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn running_now_says_where_the_statement_is() {
    let f = fixture(EnvTag::None);
    let mut r = req(&f, SLOW);
    r.row_limit = None;
    let job = started(f.engine.run(r).unwrap());
    until_started(&f.sink, &job).await;
    let mut phase = None;
    for _ in 0..100 {
        phase = f.engine.running().into_iter().find(|q| q.id == job).and_then(|q| q.phase);
        if phase.as_deref() == Some("on_server") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(phase.as_deref(), Some("on_server"));
    f.engine.cancel(&job);
    wait_job(&f, &job).await;
}

/// A server whose sessions answer every statement with 4242 (their id on
/// the server) and record the runs Server details is asked about, with the
/// session that was asked.
struct DetailsServer(Arc<parking_lot::Mutex<Vec<(usize, databrain_connector_core::RunRef)>>>, Arc<std::sync::atomic::AtomicUsize>);
struct DetailsSession(usize, Arc<parking_lot::Mutex<Vec<(usize, databrain_connector_core::RunRef)>>>);

#[async_trait::async_trait]
impl databrain_connector_core::Connector for DetailsServer {
    fn info(&self) -> databrain_connector_core::ConnectorInfo {
        databrain_connector_core::ConnectorInfo {
            kind: ConnectorKind::Mysql,
            traits: ConnectorKind::Mysql.traits(),
            display_name: "MySQL (test)",
            default_port: None,
            uses_file: false,
            auth_methods: vec![],
            capabilities: databrain_connector_core::Capabilities { ssh: false },
            fields: vec![],
            note: None,
        }
    }
    async fn connect(&self, _: &ConnectionConfig, _: Arc<dyn CredentialSource>) -> databrain_connector_core::Result<Box<dyn Session>> {
        let n = self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Box::new(DetailsSession(n, self.0.clone())))
    }
}

#[async_trait::async_trait]
impl Session for DetailsSession {
    fn kind(&self) -> ConnectorKind {
        ConnectorKind::Mysql
    }
    async fn server_version(&self) -> databrain_connector_core::Result<String> {
        Ok("8.4".into())
    }
    async fn ping(&self) -> databrain_connector_core::Result<()> {
        Ok(())
    }
    async fn execute(
        &self,
        _: databrain_connector_core::Statement<'_>,
        _: ExecOptions,
    ) -> databrain_connector_core::Result<databrain_connector_core::QueryStream> {
        use databrain_connector_core::arrow::array::{Int64Array, RecordBatch};
        use databrain_connector_core::arrow::datatypes::{DataType, Field, Schema};
        use databrain_connector_core::{ExecSummary, QueryStream, StreamEvent};
        let schema = Arc::new(Schema::new(vec![Field::new("id", DataType::Int64, true)]));
        let batch = RecordBatch::try_new(schema.clone(), vec![Arc::new(Int64Array::from(vec![4242]))]).unwrap();
        let (tx, stream) = QueryStream::channel(4);
        tokio::spawn(async move {
            tx.send(StreamEvent::Schema(schema)).await;
            tx.send(StreamEvent::Batch(batch)).await;
            tx.send(StreamEvent::Done(ExecSummary::default())).await;
        });
        Ok(stream)
    }
    async fn list_schemas(&self) -> databrain_connector_core::Result<Vec<SchemaInfo>> {
        Ok(vec![])
    }
    async fn list_objects(&self, _: &str) -> databrain_connector_core::Result<Vec<DbObject>> {
        Ok(vec![])
    }
    async fn describe(&self, _: &str, _: &str) -> databrain_connector_core::Result<ObjectDetail> {
        Err(ConnectorError::query("no"))
    }
    async fn server_details(&self, run: &databrain_connector_core::RunRef) -> databrain_connector_core::Result<databrain_connector_core::ServerDetails> {
        self.1.lock().push((self.0, run.clone()));
        Ok(databrain_connector_core::ServerDetails::NotFound { message: "recorded".into() })
    }
}

/// Server details runs on the metadata session, never the tab's (nothing
/// runs there, not even a read of its id: matched by text without the
/// trace's id); the user is the connection's. A database with no server
/// answers without opening a session.
#[tokio::test]
async fn server_details_ask_the_metadata_session() {
    use crate::ServerDetailsRequest;
    let asked = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let opened = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut reg = ConnectorRegistry::new();
    reg.register(Arc::new(DetailsServer(asked.clone(), opened.clone())));
    let ws = Arc::new(Workspace::open_in_memory().unwrap());
    let p = ws
        .save_connection(ConnectionProfile {
            id: String::new(),
            name: "My".into(),
            config: ConnectionConfig::new(ConnectorKind::Mysql, AuthMethod::Password { user: "ann".into() }),
            color: None,
            env: EnvTag::None,
            folder_id: None,
            has_secret: false,
            ai_policy: Default::default(),
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    let engine = QueryEngine::new(reg, ws, Arc::new(MemoryStore::default()), Arc::new(ResultStore::new()), Arc::new(CollectingSink::default()));
    let req = |_: Option<&str>, sid: Option<&str>| ServerDetailsRequest {
        session_id: sid.map(str::to_string),
        query_id: None,
        sql: "select 1".into(),
        started_at_ms: 1,
        duration_ms: 2,
        confirmed: false,
    };
    // The tab's session open, its id not in the trace: not read there.
    let tab = engine.session(&p.id, "tab1").await.unwrap();
    engine.server_details(&p.id, req(Some("tab1"), None)).await.unwrap();
    // The trace's id: used as it is.
    engine.server_details(&p.id, req(Some("tab1"), Some("77"))).await.unwrap();
    let got = asked.lock().clone();
    assert_eq!(got.iter().map(|(_, r)| r.session_id.as_deref()).collect::<Vec<_>>(), [None, Some("77")]);
    assert!(got.iter().all(|(_, r)| r.user.as_deref() == Some("ann") && !r.redshift));
    // Every read on the one metadata session (opened after the tab's), not the tab's.
    assert!(got.iter().all(|(s, _)| *s == 1), "{:?}", got.iter().map(|(s, _)| s).collect::<Vec<_>>());
    drop(tab);

    // No server: answered without a session.
    let f = fixture(EnvTag::None);
    let d = f.engine.server_details(&f.conn_id, req(None, None)).await.unwrap();
    assert!(matches!(d, databrain_connector_core::ServerDetails::Unsupported { reason } if reason.contains("SQLite")));
    assert!(f.engine.sessions.lock().is_empty());
}

/// [`crate::blocking`] hands the worker over: with one worker thread, a
/// task waiting in blocking work for another task still sees it run.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn blocking_work_leaves_the_worker_to_other_tasks() {
    let (tx, rx) = std::sync::mpsc::channel();
    // On the one worker: without the hand-over, the task below never runs.
    let waiting = tokio::spawn(async move { crate::blocking(|| rx.recv_timeout(std::time::Duration::from_secs(10))) });
    tokio::task::yield_now().await;
    tokio::spawn(async move { tx.send(()).unwrap() });
    assert!(waiting.await.unwrap().is_ok(), "the other task didn't run while the blocking work waited");
}

/// On a single-thread runtime (a test's) the work just runs.
#[tokio::test]
async fn blocking_work_runs_on_a_single_thread_runtime() {
    assert_eq!(crate::blocking(|| 7), 7);
}
