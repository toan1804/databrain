//! Editing a result in the grid: pending changes become UPDATE / INSERT /
//! DELETE on the source table, applied all or nothing.

use std::sync::Arc;

use databrain_app::api::{self, AppState};
use databrain_auth::{AuthMethod, MemoryStore};
use databrain_connector_core::{ConnectionConfig, ConnectorKind};
use databrain_query_engine::edit::{CellValue, RowChange};
use databrain_query_engine::{EventSink, JobEvent, RunRequest};
use databrain_workspace::{ConnectionProfile, EnvTag, Workspace};

struct Quiet;
impl EventSink for Quiet {
    fn emit(&self, _: JobEvent) {}
}
struct NoUi;
impl databrain_app::ai_api::UiBridge for NoUi {
    fn emit(&self, _: &str, _: serde_json::Value) {}
    fn open_url(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

async fn run(st: &AppState, conn: &str, sql: &str) -> databrain_query_engine::StatementOutcomeView {
    let out = st
        .engine
        .run_and_wait(
            &st.hub,
            RunRequest {
                connection_id: conn.into(),
                tab_id: "t".into(),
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
            },
            None,
        )
        .await
        .unwrap();
    out.into_iter().next_back().unwrap()
}

async fn rows(st: &AppState, conn: &str, sql: &str) -> Vec<Vec<Option<String>>> {
    let r = run(st, conn, sql).await;
    let id = r.result.unwrap_or_else(|| panic!("{sql}: {:?}", r.error)).id;
    api::fetch_page(st, id, Default::default(), 0, 100).await.unwrap().rows
}

fn v(column: usize, value: Option<&str>) -> CellValue {
    CellValue { column, value: value.map(Into::into) }
}

#[tokio::test(flavor = "multi_thread")]
async fn edits_rows_of_a_single_table_result() {
    let st = AppState::new(Arc::new(Workspace::open_in_memory().unwrap()), Arc::new(MemoryStore::default()), Arc::new(Quiet), Arc::new(NoUi));
    let dir = tempfile::tempdir().unwrap();
    let mut c = ConnectionConfig::new(ConnectorKind::Sqlite, AuthMethod::None);
    c.file_path = Some(dir.path().join("e.db").to_string_lossy().into_owned());
    let profile = ConnectionProfile {
        id: String::new(),
        name: "e".into(),
        config: c,
        color: None,
        env: EnvTag::None,
        folder_id: None,
        has_secret: false,
        ai_policy: Default::default(),
        created_at: 0,
        updated_at: 0,
    };
    let conn = api::save_connection(&st, api::SaveConnectionArgs { profile, secret: None, clear_secret: false, extra_secrets: Default::default() }).unwrap().id;
    run(&st, &conn, "create table people (id integer primary key, name text, age integer, active boolean)").await;
    run(&st, &conn, "insert into people values (1, 'Ann', 30, 1), (2, 'Bob', 40, 0), (3, 'Cy', 50, 1)").await;

    let r = run(&st, &conn, "select id, name, age * 2 as double_age, age from people order by id").await;
    let info = r.result.unwrap();
    let t = api::edit_target(&st, &info.id).await.unwrap();
    assert_eq!((t.table.as_str(), t.key_columns.clone(), t.apply.as_str()), ("people", vec![0], "transaction"));
    assert_eq!(t.columns, vec![Some("id".into()), Some("name".into()), None, Some("age".into())], "expressions stay read-only");

    let changes = vec![
        RowChange::Update { key: vec![Some("1".into())], values: vec![v(1, Some("Ann O'Neil")), v(3, None)] },
        RowChange::Insert { values: vec![v(0, Some("4")), v(1, Some("Dee"))] },
        RowChange::Delete { key: vec![Some("2".into())] },
    ];
    let sql: Vec<String> = api::edit_preview(&st, &info.id, &t, &changes).unwrap().into_iter().map(|s| s.sql).collect();
    assert_eq!(
        sql,
        vec![
            r#"UPDATE "main"."people" SET "name" = 'Ann O''Neil', "age" = NULL WHERE "id" = 1"#,
            r#"INSERT INTO "main"."people" ("id", "name") VALUES (4, 'Dee')"#,
            r#"DELETE FROM "main"."people" WHERE "id" = 2"#,
        ]
    );
    // Typed text never becomes SQL: a "number" that isn't one is refused.
    let bad = vec![RowChange::Update { key: vec![Some("1".into())], values: vec![v(3, Some("1; drop table people"))] }];
    assert!(api::edit_preview(&st, &info.id, &t, &bad).unwrap_err().message.contains("not a number"));
    assert!(
        api::edit_preview(&st, &info.id, &t, &[RowChange::Update { key: vec![Some("1".into())], values: vec![v(2, Some("9"))] }]).is_err(),
        "read-only column"
    );

    let rep = api::apply_edits(&st, &info.id, changes).await.unwrap();
    assert_eq!((rep.statements, rep.rows, rep.in_open_transaction), (3, 3, false));
    assert_eq!(
        rows(&st, &conn, "select id, name, age from people order by id").await,
        vec![
            vec![Some("1".into()), Some("Ann O'Neil".into()), None],
            vec![Some("3".into()), Some("Cy".into()), Some("50".into())],
            vec![Some("4".into()), Some("Dee".into()), None],
        ]
    );

    // A row deleted meanwhile: nothing is saved (all or nothing).
    let stale = vec![
        RowChange::Update { key: vec![Some("3".into())], values: vec![v(1, Some("Cyrus"))] },
        RowChange::Update { key: vec![Some("2".into())], values: vec![v(1, Some("Ghost"))] },
    ];
    let e = api::apply_edits(&st, &info.id, stale.clone()).await.unwrap_err();
    assert!(e.message.contains("changed or deleted"), "{}", e.message);
    assert_eq!(rows(&st, &conn, "select name from people where id = 3").await[0][0].as_deref(), Some("Cy"), "rolled back");

    // Inside the user's open transaction: the changes join it.
    run(&st, &conn, "begin").await;
    let rep = api::apply_edits(&st, &info.id, vec![RowChange::Update { key: vec![Some("3".into())], values: vec![v(1, Some("Cyrus"))] }]).await.unwrap();
    assert!(rep.in_open_transaction);
    run(&st, &conn, "rollback").await;
    assert_eq!(rows(&st, &conn, "select name from people where id = 3").await[0][0].as_deref(), Some("Cy"));
    // In an open transaction, a conflict undoes this apply only (a
    // savepoint): the user's own change stays pending, and nothing of the
    // apply is kept.
    run(&st, &conn, "begin").await;
    run(&st, &conn, "update people set age = 77 where id = 4").await;
    let e = api::apply_edits(&st, &info.id, stale.clone()).await.unwrap_err();
    assert!(e.message.contains("changed or deleted") && e.message.contains("nothing was saved"), "{}", e.message);
    assert_eq!(rows(&st, &conn, "select name from people where id = 3").await[0][0].as_deref(), Some("Cy"), "the apply's first change undone");
    assert_eq!(rows(&st, &conn, "select age from people where id = 4").await[0][0].as_deref(), Some("77"), "the user's change still pending");
    run(&st, &conn, "rollback").await;
    assert_eq!(rows(&st, &conn, "select age from people where id = 4").await[0][0].as_deref(), None);

    // Not editable: joins, no key in the result, no primary key.
    let j = run(&st, &conn, "select p.name from people p join people q on p.id = q.id").await.result.unwrap();
    assert!(api::edit_target(&st, &j.id).await.unwrap_err().message.contains("one table"));
    let nk = run(&st, &conn, "select name from people").await.result.unwrap();
    assert!(api::edit_target(&st, &nk.id).await.unwrap_err().message.contains("key column id"));
    run(&st, &conn, "create table logs (msg text)").await;
    let np = run(&st, &conn, "select * from logs").await.result.unwrap();
    assert!(api::edit_target(&st, &np.id).await.unwrap_err().message.contains("no primary key"));
    // A view says so, not "not found" or "no primary key".
    run(&st, &conn, "create view adults as select * from people where age >= 18").await;
    let vw = run(&st, &conn, "select * from adults").await.result.unwrap();
    let e = api::edit_target(&st, &vw.id).await.unwrap_err().message;
    assert_eq!(e, "main.adults is a view: only tables can be edited");
    // What was read is kept like the explorer's cache: the next Edit asks
    // nothing (the view is gone from the database, the cache still knows it).
    // DDL run here (the tables and the view above) may have changed any
    // table, so the table is read once more first.
    let ws = st.engine.workspace();
    assert!(ws.meta_columns(&conn, "main", "people").unwrap().is_some_and(|c| c.stale), "DDL ran since");
    // (A read in the same millisecond as the change counts as before it.)
    tokio::time::sleep(std::time::Duration::from_millis(3)).await;
    api::edit_target(&st, &info.id).await.unwrap();
    assert!(ws.meta_columns(&conn, "main", "people").unwrap().is_some_and(|c| !c.stale && c.columns.iter().any(|c| c.is_primary_key)));
    run(&st, &conn, "drop view adults").await;
    assert_eq!(api::edit_target(&st, &vw.id).await.unwrap_err().message, "main.adults is a view: only tables can be edited");
    // Cached columns of the table serve the target too (same answer).
    let again = api::edit_target(&st, &info.id).await.unwrap();
    assert_eq!((again.table.as_str(), again.key_columns, again.columns), ("people", vec![0], t.columns.clone()));
}

#[tokio::test(flavor = "multi_thread")]
async fn follows_foreign_keys_both_ways() {
    let st = AppState::new(Arc::new(Workspace::open_in_memory().unwrap()), Arc::new(MemoryStore::default()), Arc::new(Quiet), Arc::new(NoUi));
    let dir = tempfile::tempdir().unwrap();
    let mut c = ConnectionConfig::new(ConnectorKind::Sqlite, AuthMethod::None);
    c.file_path = Some(dir.path().join("fk.db").to_string_lossy().into_owned());
    let profile = ConnectionProfile {
        id: String::new(),
        name: "fk".into(),
        config: c,
        color: None,
        env: EnvTag::None,
        folder_id: None,
        has_secret: false,
        ai_policy: Default::default(),
        created_at: 0,
        updated_at: 0,
    };
    let conn = api::save_connection(&st, api::SaveConnectionArgs { profile, secret: None, clear_secret: false, extra_secrets: Default::default() }).unwrap().id;
    run(&st, &conn, "create table customers (id integer primary key, name text)").await;
    run(&st, &conn, "create table orders (id integer primary key, customer_id integer references customers(id), amount real)").await;
    run(&st, &conn, "insert into customers values (1, 'Ann'), (2, 'Bob')").await;
    run(&st, &conn, "insert into orders values (10, 1, 5.0), (11, 1, 7.5), (12, 2, 1.0)").await;

    use databrain_query_engine::related::LinkDirection;
    // Orders → their customer.
    let o = run(&st, &conn, "select * from orders order by id").await.result.unwrap();
    let links = api::result_links(&st, &o.id).await.unwrap();
    let parent = links.iter().find(|l| l.direction == LinkDirection::Parent).expect("orders.customer_id → customers");
    assert_eq!((parent.table.as_str(), parent.columns.clone(), parent.target_columns.clone()), ("customers", vec![1], vec!["id".to_string()]));
    let sql = api::related_rows_sql(&st, &o.id, parent, &[vec![Some("1".into())], vec![Some("1".into())]]).unwrap();
    assert_eq!(rows(&st, &conn, &sql).await, vec![vec![Some("1".into()), Some("Ann".into())]]);

    // Customers ← their orders (the schema is read: no knowledge index here).
    let cu = run(&st, &conn, "select id, name from customers").await.result.unwrap();
    let links = api::result_links(&st, &cu.id).await.unwrap();
    let children = links.iter().find(|l| l.direction == LinkDirection::Children).expect("orders reference customers");
    assert_eq!((children.table.as_str(), children.columns.clone(), children.target_columns.clone()), ("orders", vec![0], vec!["customer_id".to_string()]));
    let sql = api::related_rows_sql(&st, &cu.id, children, &[vec![Some("1".into())]]).unwrap();
    assert_eq!(rows(&st, &conn, &format!("{sql} order by id")).await.len(), 2);

    // Not from one table: no links (and no error).
    let j = run(&st, &conn, "select count(*) from orders").await.result.unwrap();
    assert!(api::result_links(&st, &j.id).await.unwrap().is_empty());
}

async fn sqlite_state(file: &str) -> (AppState, String, tempfile::TempDir) {
    let st = AppState::new(Arc::new(Workspace::open_in_memory().unwrap()), Arc::new(MemoryStore::default()), Arc::new(Quiet), Arc::new(NoUi));
    let dir = tempfile::tempdir().unwrap();
    let mut c = ConnectionConfig::new(ConnectorKind::Sqlite, AuthMethod::None);
    c.file_path = Some(dir.path().join(file).to_string_lossy().into_owned());
    let profile = ConnectionProfile {
        id: String::new(),
        name: file.into(),
        config: c,
        color: None,
        env: EnvTag::None,
        folder_id: None,
        has_secret: false,
        ai_policy: Default::default(),
        created_at: 0,
        updated_at: 0,
    };
    let conn = api::save_connection(&st, api::SaveConnectionArgs { profile, secret: None, clear_secret: false, extra_secrets: Default::default() }).unwrap().id;
    (st, conn, dir)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_computed_column_named_like_a_table_column_is_read_only() {
    let (st, conn, _dir) = sqlite_state("c.db").await;
    run(&st, &conn, "create table products (id integer primary key, name text, price integer)").await;
    run(&st, &conn, "insert into products values (1, 'Pen', 5)").await;
    let r = run(&st, &conn, "select *, 0 as price from products").await.result.unwrap();
    let t = api::edit_target(&st, &r.id).await.unwrap();
    assert_eq!(t.columns, vec![Some("id".into()), Some("name".into()), Some("price".into()), None]);
    let wrong = vec![RowChange::Update { key: vec![Some("1".into())], values: vec![v(3, Some("9"))] }];
    assert!(api::edit_preview(&st, &r.id, &t, &wrong).is_err(), "the computed price writes nowhere");
    // The real price column is still editable.
    let right = vec![RowChange::Update { key: vec![Some("1".into())], values: vec![v(2, Some("9"))] }];
    api::apply_edits(&st, &r.id, right).await.unwrap();
    assert_eq!(rows(&st, &conn, "select price from products").await, vec![vec![Some("9".into())]]);
}

#[tokio::test(flavor = "multi_thread")]
async fn inserts_keep_explicit_nulls_and_all_default_rows() {
    let (st, conn, _dir) = sqlite_state("i.db").await;
    run(&st, &conn, "create table items (id integer primary key, name text default 'unnamed', qty integer default 1)").await;
    let r = run(&st, &conn, "select id, name, qty from items").await.result.unwrap();
    let t = api::edit_target(&st, &r.id).await.unwrap();
    let changes = vec![
        // name set to NULL: NULL, not its default; qty not given: its default.
        RowChange::Insert { values: vec![v(0, Some("1")), v(1, None)] },
        // Nothing given: every column at its default.
        RowChange::Insert { values: vec![] },
    ];
    let sql: Vec<String> = api::edit_preview(&st, &r.id, &t, &changes).unwrap().into_iter().map(|s| s.sql).collect();
    assert_eq!(sql, vec![r#"INSERT INTO "main"."items" ("id", "name") VALUES (1, NULL)"#, r#"INSERT INTO "main"."items" DEFAULT VALUES"#]);
    api::apply_edits(&st, &r.id, changes).await.unwrap();
    assert_eq!(
        rows(&st, &conn, "select id, name, qty from items order by id").await,
        vec![vec![Some("1".into()), None, Some("1".into())], vec![Some("2".into()), Some("unnamed".into()), Some("1".into())]]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_ending_in_a_newline_matches_its_row() {
    let (st, conn, _dir) = sqlite_state("n.db").await;
    run(&st, &conn, "create table notes (k text primary key, body text)").await;
    run(&st, &conn, "insert into notes values ('a' || char(10), 'x'), ('a', 'y')").await;
    let r = run(&st, &conn, "select k, body from notes order by body").await.result.unwrap();
    let key = rows(&st, &conn, "select k from notes order by body").await[0][0].clone();
    assert_eq!(key.as_deref(), Some("a\n"));
    let changes = vec![RowChange::Update { key: vec![key], values: vec![v(1, Some("two lines\n"))] }];
    api::apply_edits(&st, &r.id, changes).await.unwrap();
    assert_eq!(
        rows(&st, &conn, "select k, body from notes order by k").await,
        vec![vec![Some("a".into()), Some("y".into())], vec![Some("a\n".into()), Some("two lines\n".into())]],
        "the row keyed 'a\\n' changed, with its value as typed; 'a' did not"
    );
}
