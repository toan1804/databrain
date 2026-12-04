//! Live: Server details on real servers (docs/design/ai-and-query-trace.md
//! §4.3). `#[ignore]`d: run with `cargo test -- --ignored` (CI's live job).
//! Each database is skipped unless its `DATABRAIN_<DB>_HOST` is set. A
//! statement runs in a tab; Server details then reads what the server kept
//! of it, on the metadata session (found by its text: "Find runs again on
//! the server" is off), or says which privilege or setting is missing,
//! from the server's own error.

use std::sync::Arc;

use databrain_app::api::{self, AppState, SaveConnectionArgs};
use databrain_auth::{AuthMethod, MemoryStore};
use databrain_connector_core::{ConnectionConfig, ConnectorKind, ServerDetails};
use databrain_query_engine::{EventSink, JobEvent, RunRequest, ServerDetailsRequest};
use databrain_workspace::{ConnectionProfile, EnvTag, HistoryQuery, Workspace};

#[derive(Default)]
struct Events;
impl EventSink for Events {
    fn emit(&self, _: JobEvent) {}
}

struct NoUi;
impl databrain_app::ai_api::UiBridge for NoUi {
    fn emit(&self, _: &str, _: serde_json::Value) {}
    fn open_url(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

fn state() -> AppState {
    AppState::new(Arc::new(Workspace::open_in_memory().unwrap()), Arc::new(MemoryStore::default()), Arc::new(Events), Arc::new(NoUi))
}

fn var(env: &str, name: &str) -> Option<String> {
    std::env::var(format!("DATABRAIN_{env}_{name}")).ok().filter(|v| !v.is_empty())
}

/// A connection to the server `env` names, `None` when not set.
fn connect(st: &AppState, env: &str, kind: ConnectorKind, user: &str) -> Option<String> {
    let host = var(env, "HOST")?;
    let mut c = ConnectionConfig::new(kind, AuthMethod::Password { user: var(env, "USER").unwrap_or(user.into()) });
    c.host = Some(host);
    c.port = var(env, "PORT").and_then(|p| p.parse().ok());
    match kind {
        ConnectorKind::Mssql => drop(c.options.insert("trust_cert".into(), "true".into())),
        ConnectorKind::Oracle => drop(c.options.insert("service_name".into(), var(env, "SERVICE").unwrap_or_else(|| "FREEPDB1".into()))),
        ConnectorKind::Postgres => c.database = Some("postgres".into()),
        _ => {}
    }
    let password = var(env, "PASSWORD");
    let profile = ConnectionProfile {
        id: String::new(),
        name: env.into(),
        config: c,
        color: None,
        env: EnvTag::None,
        folder_id: None,
        has_secret: password.is_some(),
        ai_policy: Default::default(),
        created_at: 0,
        updated_at: 0,
    };
    Some(api::save_connection(st, SaveConnectionArgs { profile, secret: password, clear_secret: false, extra_secrets: Default::default() }).unwrap().id)
}

/// Run `sql` in tab `tab`; the request Server details gets for it (its
/// trace's ids, from History).
async fn ran(st: &AppState, conn: &str, tab: &str, sql: &str) -> ServerDetailsRequest {
    let r = RunRequest {
        connection_id: conn.into(),
        tab_id: tab.into(),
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
    let out = st.engine.run_and_wait(&st.hub, r, None).await.unwrap();
    if let Some(e) = out.iter().find_map(|o| o.error.as_ref()) {
        panic!("{}: {sql}", e.message);
    }
    let h = st.workspace.list_history(&HistoryQuery { connection_id: Some(conn.into()), limit: Some(1), ..Default::default() }).unwrap().remove(0);
    let trace = api::history_trace(st, h.id).unwrap().expect("traced");
    ServerDetailsRequest {
        query_id: trace.server.and_then(|s| s.query_id),
        session_id: trace.session_id,
        sql: h.sql,
        started_at_ms: h.started_at,
        duration_ms: h.duration_ms,
        confirmed: false,
    }
}

fn items(d: &ServerDetails) -> Vec<(String, String)> {
    match d {
        ServerDetails::Found { items, .. } => items.iter().map(|i| (i.label.clone(), i.value.clone())).collect(),
        other => panic!("not found: {other:?}"),
    }
}

#[ignore = "live: needs DATABRAIN_<DB>_HOST (cargo test -- --ignored)"]
#[tokio::test(flavor = "multi_thread")]
async fn server_details_on_real_servers() {
    let st = state();
    let mut tried = 0;

    // PostgreSQL: the CI image has no pg_stat_statements: said, with how to add it.
    if let Some(pg) = connect(&st, "PG", ConnectorKind::Postgres, "postgres") {
        tried += 1;
        let req = ran(&st, &pg, "tab-pg", "select 41 + 1 as answer").await;
        let d = api::server_details(&st, &pg, req).await.unwrap();
        match &d {
            ServerDetails::Missing { grant: Some(g), .. } => assert!(g.contains("CREATE EXTENSION pg_stat_statements"), "{d:?}"),
            // A server that has it: this text's totals.
            ServerDetails::Found { source, .. } => assert_eq!(source, "pg_stat_statements"),
            other => panic!("PostgreSQL: {other:?}"),
        }
    }

    // MySQL: performance_schema on by default; the run's own figures.
    if let Some(my) = connect(&st, "MYSQL", ConnectorKind::Mysql, "root") {
        tried += 1;
        let req = ran(&st, &my, "tab-my", "select table_name from information_schema.tables limit 3").await;
        assert_eq!(req.session_id, None, "not read with the setting off");
        let d = api::server_details(&st, &my, req).await.unwrap();
        let got = items(&d);
        assert!(got.iter().any(|(l, v)| l == "Rows sent" && v == "3"), "{got:?}");
    }

    // MariaDB: performance_schema is off by default: said, with the setting.
    if let Some(maria) = connect(&st, "MARIADB", ConnectorKind::Mysql, "root") {
        tried += 1;
        let req = ran(&st, &maria, "tab-maria", "select 1").await;
        let d = api::server_details(&st, &maria, req).await.unwrap();
        match &d {
            ServerDetails::Missing { grant: Some(g), .. } => assert!(g.contains("performance_schema=ON"), "{d:?}"),
            ServerDetails::Found { .. } => {}
            other => panic!("MariaDB: {other:?}"),
        }
    }

    // SQL Server: sa reads the plan cache's statistics (no literal: simple
    // parameterization would cache it under another text).
    if let Some(ms) = connect(&st, "MSSQL", ConnectorKind::Mssql, "sa") {
        tried += 1;
        let req = ran(&st, &ms, "tab-ms", "select name from sys.databases").await;
        let got = items(&api::server_details(&st, &ms, req).await.unwrap());
        assert!(got.iter().any(|(l, v)| l == "Last run: rows" && v.parse::<u64>().is_ok_and(|n| n >= 4)), "{got:?}");
    }

    // Oracle: system reads V$SQL.
    if let Some(ora) = connect(&st, "ORACLE", ConnectorKind::Oracle, "system") {
        tried += 1;
        let req = ran(&st, &ora, "tab-ora", "select 'server details' as x from dual").await;
        let got = items(&api::server_details(&st, &ora, req).await.unwrap());
        assert!(got.iter().any(|(l, _)| l == "Executions"), "{got:?}");
    }

    // ClickHouse: by the run's query id, once the log is flushed.
    if let Some(ch) = connect(&st, "CLICKHOUSE", ConnectorKind::Clickhouse, "default") {
        tried += 1;
        let req = ran(&st, &ch, "tab-ch", "select number from system.numbers limit 5").await;
        assert!(req.query_id.is_some(), "ClickHouse reports its query id");
        ran(&st, &ch, "tab-ch2", "SYSTEM FLUSH LOGS").await;
        let got = items(&api::server_details(&st, &ch, req).await.unwrap());
        assert!(got.iter().any(|(l, v)| l == "Rows returned" && v == "5"), "{got:?}");
    }

    // A user without the privilege: the server's refusal, mapped, with the grant.
    if let Some(my) = var("MYSQL", "HOST").and_then(|_| connect(&st, "MYSQL", ConnectorKind::Mysql, "root")) {
        let pw = "Dbr_details_1";
        ran(&st, &my, "tab-admin", "drop user if exists 'dbr_details'@'%'").await;
        ran(&st, &my, "tab-admin", &format!("create user 'dbr_details'@'%' identified by '{pw}'")).await;
        let mut c = ConnectionConfig::new(ConnectorKind::Mysql, AuthMethod::Password { user: "dbr_details".into() });
        c.host = var("MYSQL", "HOST");
        c.port = var("MYSQL", "PORT").and_then(|p| p.parse().ok());
        let profile = ConnectionProfile {
            id: String::new(),
            name: "limited".into(),
            config: c,
            color: None,
            env: EnvTag::None,
            folder_id: None,
            has_secret: true,
            ai_policy: Default::default(),
            created_at: 0,
            updated_at: 0,
        };
        let limited =
            api::save_connection(&st, SaveConnectionArgs { profile, secret: Some(pw.into()), clear_secret: false, extra_secrets: Default::default() })
                .unwrap()
                .id;
        let req = ran(&st, &limited, "tab-limited", "select 1").await;
        let d = api::server_details(&st, &limited, req).await.unwrap();
        ran(&st, &my, "tab-admin", "drop user if exists 'dbr_details'@'%'").await;
        assert!(matches!(&d, ServerDetails::Missing { grant: Some(g), .. } if g == "GRANT SELECT ON performance_schema.* TO 'dbr_details'@'%';"), "{d:?}");
    }
    eprintln!("server details checked on {tried} servers");
}
