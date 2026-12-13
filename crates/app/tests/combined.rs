//! Combined queries: parts on other connections joined in DuckDB
//! (docs/design/cross-connection-queries.md, phase 1).

use std::collections::HashMap;
use std::sync::Arc;

use databrain_app::api::AppState;
use databrain_auth::{AuthMethod, MemoryStore};
use databrain_connector_core::sql::ParamValue;
use databrain_connector_core::{ConnectionConfig, ConnectorKind};
use databrain_query_engine::{EngineError, EventSink, JobEvent, RunRequest, StatementOutcomeView};
use databrain_workspace::{ConnectionProfile, EnvTag, SessionRole, Workspace};

/// Keeps every event.
#[derive(Default)]
struct Events(parking_lot::Mutex<Vec<JobEvent>>);
impl EventSink for Events {
    fn emit(&self, e: JobEvent) {
        self.0.lock().push(e);
    }
}
struct NoUi;
impl databrain_app::ai_api::UiBridge for NoUi {
    fn emit(&self, _: &str, _: serde_json::Value) {}
    fn open_url(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

struct Setup {
    st: AppState,
    events: Arc<Events>,
    sales: String,
    crm: String,
    _dir: tempfile::TempDir,
}

fn sqlite(ws: &Workspace, dir: &std::path::Path, name: &str, read_only: bool) -> String {
    let mut c = ConnectionConfig::new(ConnectorKind::Sqlite, AuthMethod::None);
    c.file_path = Some(dir.join(format!("{name}.db")).to_string_lossy().into());
    c.read_only = read_only;
    ws.save_connection(ConnectionProfile {
        id: String::new(),
        name: name.into(),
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
}

fn req(conn: &str, tab: &str, sql: &str) -> RunRequest {
    RunRequest {
        connection_id: conn.into(),
        tab_id: tab.into(),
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
    }
}

async fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let ws = Arc::new(Workspace::open_in_memory().unwrap());
    let sales = sqlite(&ws, dir.path(), "Sales DB", false);
    let crm = sqlite(&ws, dir.path(), "crm", true);
    let events = Arc::new(Events::default());
    let st = AppState::new(ws.clone(), Arc::new(MemoryStore::default()), events.clone(), Arc::new(NoUi));
    let s = Setup { st, events, sales, crm, _dir: dir };
    s.ok(&s.sales, "create table orders (id integer, customer_id integer, total real); insert into orders values (1, 10, 5.5), (2, 10, 4.5), (3, 20, 7)").await;
    // crm is read-only: its table is made before it is marked so.
    let mut p = s.st.workspace.get_connection(&s.crm).unwrap();
    p.config.read_only = false;
    s.st.workspace.save_connection(p.clone()).unwrap();
    s.ok(&s.crm, "create table customers (id integer, name text); insert into customers values (10, 'Ann'), (20, 'Bo'), (30, 'Cy')").await;
    p.config.read_only = true;
    s.st.workspace.save_connection(p).unwrap();
    s.st.engine.disconnect(&s.crm);
    s
}

impl Setup {
    async fn run(&self, r: RunRequest) -> Result<Vec<StatementOutcomeView>, EngineError> {
        self.st.engine.run_and_wait(&self.st.hub, r, None).await
    }

    async fn ok(&self, conn: &str, sql: &str) -> Vec<StatementOutcomeView> {
        let out = self.run(req(conn, "setup", sql)).await.unwrap();
        assert!(out.iter().all(|o| o.error.is_none()), "{:?}", out.iter().map(|o| &o.error).collect::<Vec<_>>());
        out
    }

    /// Rows of a result as text, `|` between values.
    fn rows(&self, o: &StatementOutcomeView) -> Vec<String> {
        let r = o.result.as_ref().expect("a result");
        let rs = self.st.engine.results().get(&r.id).unwrap();
        let mut g = rs.lock();
        let page = g.page(&databrain_result_store::ViewSpec::default(), 0, 1000).unwrap();
        page.rows.iter().map(|row| row.iter().map(|v| v.clone().unwrap_or_default()).collect::<Vec<_>>().join("|")).collect()
    }
}

const JOIN: &str = "with o as (@\"Sales DB\" select id, customer_id, total from orders),\n     c(cid, name) as (@crm select id, name from customers)\nselect c.name, sum(o.total) as total from o join c on c.cid = o.customer_id group by 1 order by 1";

#[tokio::test(flavor = "multi_thread")]
async fn parts_on_two_connections_are_joined() {
    let s = setup().await;
    // From a tab on either connection, or on neither (the Results one).
    for tab_conn in [s.sales.clone(), s.crm.clone(), s.st.engine.results_connection().unwrap().id] {
        let out = s.run(req(&tab_conn, "t1", JOIN)).await.unwrap();
        assert!(out[0].error.is_none(), "{:?}", out[0].error);
        assert_eq!(s.rows(&out[0]), vec!["Ann|10.0", "Bo|7.0"]);
    }
    // Each part's rows are a result of the tab, from its connection.
    let parts: Vec<(String, String, usize)> = s
        .events
        .0
        .lock()
        .iter()
        .filter_map(|e| match e {
            JobEvent::PartFinished { part, connection_name, output, .. } => Some((part.clone(), connection_name.clone(), output.rows)),
            _ => None,
        })
        .collect();
    assert!(parts.contains(&("o".into(), "Sales DB".into(), 3)) && parts.contains(&("c".into(), "crm".into(), 3)), "{parts:?}");
    let outputs = s.st.engine.outputs().list();
    let of_tab: Vec<_> = outputs.iter().filter(|o| o.tab_id == "t1" && o.active).collect();
    assert_eq!(of_tab.len(), 3, "the join and its two parts");
    assert!(of_tab.iter().any(|o| o.connection_id == s.crm && o.sql == "select id, name from customers"));
    // Each part is in its connection's history; the join in Results'.
    let hist = s.st.workspace.list_history(&Default::default()).unwrap();
    assert!(hist.iter().any(|h| h.connection_id.as_deref() == Some(s.crm.as_str()) && h.sql == "select id, name from customers"));
}

#[tokio::test(flavor = "multi_thread")]
async fn parameters_and_scripts() {
    let s = setup().await;
    let mut r = req(
        &s.sales,
        "t2",
        "select count(*) from orders;\nwith o as (@\"Sales DB\" select * from orders where total > :min) select count(*) as n from o where total > :min",
    );
    r.params = HashMap::from([("min".to_string(), ParamValue { value: "5".into(), raw: false, typed: None })]);
    let out = s.run(r).await.unwrap();
    assert_eq!(s.rows(&out[0]), vec!["3"]);
    assert_eq!(s.rows(&out[1]), vec!["2"]);
    // A missing value is asked for, as for any statement.
    let e = s.run(req(&s.sales, "t2", "with o as (@\"Sales DB\" select * from orders where id = :id) select * from o")).await.unwrap_err();
    assert_eq!(e.code.as_deref(), Some("missing_parameters"), "{e:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn only_reads_run_and_nothing_runs_when_one_part_is_refused() {
    let s = setup().await;
    let refused = |sql: &str| {
        let s = &s;
        let sql = sql.to_string();
        async move { s.run(req(&s.sales, "t3", &sql)).await.unwrap_err() }
    };
    // A part that writes, even on a writable connection.
    let e = refused("with a as (@\"Sales DB\" delete from orders returning id), b as (@crm select 1) select * from a").await;
    assert!(e.message.contains("Part `a` (on \"Sales DB\") must be a query that only reads"), "{}", e.message);
    // The outer query, in DuckDB.
    let e = refused("with a as (@crm select 1 as x) insert into t select * from a").await;
    assert!(e.message.contains("The query that reads the parts must only read"), "{}", e.message);
    // An outer query with a syntax error (`union all b` for `union all
    // select * from b`): the syntax error, where it is written, not "must
    // only read"; nothing runs. Written right, it runs.
    let typo = "with a as (@crm select 1 as a_1), b as (@\"Sales DB\" select 1 from orders) select * from a union all b";
    let e = refused(typo).await;
    assert!(e.message.starts_with("Syntax error in the query that reads the parts: ") && e.message.contains("found: b"), "{}", e.message);
    assert!(!e.message.contains("must only read"), "{}", e.message);
    assert_eq!((e.code.as_deref(), e.position), (Some("syntax"), Some(typo.len() as u32)), "at the last `b`: {e:?}");
    let fixed = typo.replace("union all b", "union all select * from b");
    let out = s.ok(&s.sales, &fixed).await;
    assert_eq!(s.rows(&out[0]).len(), 4, "a's row and b's three");
    // A syntax error after the parts, in a statement of its own text: where it is written.
    let early = "with a as (@crm select 1 as x), b as (@crm select 2 as y) select * fro a, b";
    let e = refused(early).await;
    assert_eq!(e.position, Some(early.find("fro").unwrap() as u32 + 1), "{e:?}");
    // An unknown connection: the close names, never another connection.
    let e = refused("with a as (@cmr select 1) select * from a").await;
    assert!(e.message.contains("Part `a`: no connection named \"cmr\"; did you mean \"crm\"?"), "{}", e.message);
    assert_eq!(e.position, Some(12));
    // Nothing ran: the orders are all there.
    let out = s.ok(&s.sales, "select count(*) from orders").await;
    assert_eq!(s.rows(&out[0]), vec!["3"]);
    // Not from the assistant yet.
    let mut r = req(&s.sales, "t3", JOIN);
    r.origin = databrain_workspace::Origin::Ai;
    assert_eq!(s.run(r).await.unwrap_err().kind, "unsupported");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_part_past_the_row_limit_fails_instead_of_being_cut() {
    let s = setup().await;
    let mut r = req(&s.sales, "t4", JOIN);
    r.part_rows = Some(2);
    let out = s.run(r).await.unwrap();
    let e = out[0].error.as_ref().expect("refused");
    assert_eq!(e.code.as_deref(), Some(databrain_query_engine::PART_TOO_LARGE));
    assert!(e.message.contains("has more than 2 rows, and a part is read whole"), "{}", e.message);
    assert!(out[0].result.is_none());
    // "Run again without the limit".
    let mut r = req(&s.sales, "t4", JOIN);
    r.part_rows = Some(0);
    let out = s.run(r).await.unwrap();
    assert_eq!(s.rows(&out[0]), vec!["Ann|10.0", "Bo|7.0"]);
    // The tab's row limit is the join's only.
    let mut r = req(&s.sales, "t4", "with o as (@\"Sales DB\" select * from orders) select count(*) from o");
    r.row_limit = Some(1);
    assert_eq!(s.rows(&s.run(r).await.unwrap()[0]), vec!["3"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_part_names_itself_and_where_it_is() {
    let s = setup().await;
    let sql = "with a as (@crm select nope from customers) select * from a";
    let out = s.run(req(&s.sales, "t5", sql)).await.unwrap();
    let e = out[0].error.as_ref().expect("failed");
    assert!(e.message.starts_with("Part `a` (on \"crm\"): "), "{}", e.message);
    // In the statement, at or after the part's SQL.
    assert!(e.position.is_some_and(|p| p as usize > sql.find("select nope").unwrap()), "{e:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_part_on_the_tabs_connection_waits_for_its_transaction() {
    let s = setup().await;
    s.run(req(&s.sales, "t6", "begin")).await.unwrap();
    s.run(req(&s.sales, "t6", "insert into orders values (4, 30, 1)")).await.unwrap();
    let e = s.run(req(&s.sales, "t6", JOIN)).await.unwrap_err();
    assert!(e.message.contains("wouldn't see this tab's open transaction"), "{}", e.message);
    // Another tab, or after the commit: it runs.
    assert!(s.run(req(&s.sales, "t7", JOIN)).await.unwrap()[0].error.is_none());
    s.run(req(&s.sales, "t6", "commit")).await.unwrap();
    let out = s.run(req(&s.sales, "t6", JOIN)).await.unwrap();
    assert_eq!(s.rows(&out[0]), vec!["Ann|10.0", "Bo|7.0", "Cy|1.0"]);
}

/// The join's output is the SQL that ran, reading each part as
/// `results.<handle>`: what reads the join later (the assistant's policy and
/// masks, which follow `results.<name>` to the parts' connections; an export
/// of every row) traces it to the parts.
#[tokio::test(flavor = "multi_thread")]
async fn the_joins_output_reads_the_parts_outputs() {
    let s = setup().await;
    let out = s.run(req(&s.sales, "t8", JOIN)).await.unwrap();
    let join = s.st.engine.outputs().list().into_iter().find(|o| o.result_id == out[0].result.as_ref().unwrap().id).unwrap();
    assert!(!join.sql.contains('@') && join.sql.contains("results.r"), "{}", join.sql);
    let inputs = s.st.engine.outputs().referenced(&join.sql);
    let mut conns: Vec<&str> = inputs.iter().map(|o| o.connection_name.as_str()).collect();
    conns.sort();
    assert_eq!(conns, ["Sales DB", "crm"]);
    // Every row again, from the outputs (a cut join can be exported whole).
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("j.csv");
    let n = databrain_app::api::export_full_result(
        &s.st,
        &out[0].result.as_ref().unwrap().id,
        databrain_export::ExportOptions::new(databrain_export::ExportFormat::Csv),
        path.to_string_lossy().into_owned(),
        "x1",
    )
    .await
    .unwrap();
    assert_eq!(n, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn who_and_where_may_run_one() {
    let s = setup().await;
    // Not the assistant or MCP: refused before any connection is
    // looked up, so the refusal names none.
    for origin in [databrain_workspace::Origin::Ai, databrain_workspace::Origin::Mcp] {
        // A part that doesn't parse (an unclosed parenthesis) answers the
        // same, whether its name is a connection or not.
        for sql in [
            "with a as (@cmr select 1) select * from a",
            "with a as (@cmr select (1) select * from a",
            "with a as (@crm select (1) select * from a",
            "with a as (@nothing_like_it select (1) select * from a",
        ] {
            let mut r = req(&s.sales, "t9", sql);
            r.origin = origin;
            let e = s.run(r).await.unwrap_err();
            assert_eq!(e.kind, "unsupported", "{origin:?} {sql}");
            assert!(!e.message.contains("crm") && !e.message.contains("Sales") && !e.message.contains("parenthesis"), "{}", e.message);
        }
    }
    // Two parts of one name.
    let e = s.run(req(&s.sales, "t9", "with a as (@crm select 1), A as (@crm select 2) select * from a")).await.unwrap_err();
    assert!(e.message.contains("Two parts are named `A`"), "{}", e.message);
    // Not in a dashboard (a chart pins one connection); in a notebook cell, yes.
    let e = s.run(req(&s.sales, "dash:d1:c1", JOIN)).await.unwrap_err();
    assert_eq!(e.kind, "unsupported");
    assert!(e.message.contains("not from a dashboard"), "{}", e.message);
    let mut cell = req(&s.sales, "nb:n1:c1", JOIN);
    cell.session_key = Some("nb:n1".into());
    assert_eq!(s.rows(&s.run(cell).await.unwrap()[0]), vec!["Ann|10.0", "Bo|7.0"]);
    // The assistant's ordinary WITH query with `@` in it is no part of this.
    let mut r = req(&s.st.engine.results_connection().unwrap().id, "t9", "with a as (select 1 as x) select x from a where '@pg' <> ''");
    r.origin = databrain_workspace::Origin::Ai;
    assert!(s.run(r).await.unwrap()[0].error.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_outer_query_and_every_part_only_read() {
    let s = setup().await;
    for (sql, why) in [
        ("with a as (@crm select 1 as x) select * from a; copy (select 1) to '/tmp/x.csv'", "statement"),
        ("with a as (@crm select 1 as x) copy (select * from a) to '/tmp/x.csv'", "must only read"),
        ("with a as (@\"Sales DB\" vacuum) select * from a", "must be a query that only reads"),
        ("with a as (@crm select 1; delete from customers) select * from a", "must be a query that only reads"),
    ] {
        match s.run(req(&s.sales, "t10", sql)).await {
            Err(e) => assert!(e.message.contains(why) || e.kind == "invalid", "{sql}: {e:?}"),
            Ok(out) => assert!(out.iter().any(|o| o.error.is_some()), "{sql} ran"),
        }
    }
    let out = s.ok(&s.crm, "select count(*) from customers").await;
    assert_eq!(s.rows(&out[0]), vec!["3"]);
    // A production connection's reads need no confirmation, as in a tab.
    let mut p = s.st.workspace.get_connection(&s.sales).unwrap();
    p.env = EnvTag::Prod;
    s.st.workspace.save_connection(p).unwrap();
    let mut r = req(&s.crm, "t10", JOIN);
    r.confirmed = false;
    assert_eq!(s.rows(&s.run(r).await.unwrap()[0]), vec!["Ann|10.0", "Bo|7.0"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn many_parts_and_a_transaction_opened_in_the_same_script() {
    let s = setup().await;
    // More parts than run at once.
    let parts: Vec<String> = (0..6).map(|i| format!("p{i} as (@crm select {i} as n)")).collect();
    let union = (0..6).map(|i| format!("select n from p{i}")).collect::<Vec<_>>().join(" union all ");
    let sql = format!("with {} select sum(n) from ({union})", parts.join(", "));
    assert_eq!(s.rows(&s.run(req(&s.sales, "t11", &sql)).await.unwrap()[0]), vec!["15"]);
    // BEGIN in the same run: the part is refused when it comes to run.
    let out = s.run(req(&s.sales, "t12", &format!("begin; {JOIN}"))).await.unwrap();
    let e = out[1].error.as_ref().expect("refused");
    assert!(e.message.contains("open transaction"), "{e:?}");
    s.run(req(&s.sales, "t12", "rollback")).await.unwrap();
}

/// Pushdown (phase 2): a filter of the outer query is also sent to the part's
/// server, which then sends fewer rows; the answer is the same either way.
#[tokio::test(flavor = "multi_thread")]
async fn pushdown_asks_for_less_and_changes_no_answer() {
    let s = setup().await;
    let q = "with o as (@\"Sales DB\" select * from orders) select id, total from o where id > 1 and total > 5 order by id";
    let on = s.run(req(&s.sales, "p1", q)).await.unwrap();
    assert_eq!(s.rows(&on[0]), vec!["3|7.0"]);
    let part = s
        .events
        .0
        .lock()
        .iter()
        .rev()
        .find_map(|e| match e {
            JobEvent::PartFinished { tab_id, pushed, output, .. } if tab_id == "p1" => Some((pushed.clone(), output.sql.clone(), output.rows)),
            _ => None,
        })
        .unwrap();
    // The integer filter goes to the server; the float one (SQLite REAL) stays in DuckDB.
    assert!(part.0.iter().any(|w| w == "\"id\" > 1") && !part.0.iter().any(|w| w.contains("total >")), "{:?}", part.0);
    assert!(part.1.contains("databrain_part") && part.1.contains("WHERE \"id\" > 1"), "{}", part.1);
    assert_eq!(part.2, 2, "the server sent only the rows that pass");
    // The part's columns are kept for completion (by connection and its SQL), never asked again for it.
    assert_eq!(s.st.engine.kept_part_columns(&s.sales, "select * from orders"), vec!["id", "customer_id", "total"]);
    assert!(s.st.engine.kept_part_columns(&s.crm, "select * from orders").is_empty(), "another connection's");
    assert!(s.st.engine.kept_part_columns(&s.sales, "select id from orders").is_empty(), "other SQL");
    // The same rows with it off, the part as written.
    let queries = [
        q,
        JOIN,
        "with o as (@\"Sales DB\" select * from orders), c as (@crm select * from customers) select c.name, o.id from c left join o on o.customer_id = c.id where o.id is null order by 1",
        "with o as (@\"Sales DB\" select * from orders), c as (@crm select * from customers) select c.name, o.total from o join c on c.id = o.customer_id and c.name in ('Ann', 'Cy') where o.total between 4 and 6 order by 2",
        "with c as (@crm select * from customers) select name from c where name = 'Bo' or id = 30 order by 1",
        "with o as (@\"Sales DB\" select * from orders) select id from o where id <> 2 limit 1",
    ];
    for q in queries {
        let mut off = req(&s.sales, "p2", q);
        off.pushdown = Some(false);
        let a = s.rows(&s.run(req(&s.sales, "p1", q)).await.unwrap()[0]);
        let b = s.rows(&s.run(off).await.unwrap()[0]);
        assert_eq!(a, b, "{q}");
    }
    // The left join's IS NULL on the nullable side: Cy has no order.
    let mut off = req(&s.sales, "p2", queries[2]);
    off.pushdown = Some(false);
    assert_eq!(s.rows(&s.run(off).await.unwrap()[0]), vec!["Cy|"]);
}

/// Part outputs say they are parts: a kept join refreshed stays kept (a part
/// never takes its place), and the parts aren't statements of their own.
#[tokio::test(flavor = "multi_thread")]
async fn parts_are_marked_as_parts() {
    let s = setup().await;
    let out = s.run(req(&s.sales, "k1", JOIN)).await.unwrap();
    let rid = out[0].result.as_ref().unwrap().id.clone();
    let of_tab = || s.st.engine.outputs().list().into_iter().filter(|o| o.tab_id == "k1" && o.active).collect::<Vec<_>>();
    let join = of_tab().into_iter().find(|o| o.result_id == rid).unwrap();
    assert!(join.part.is_none());
    let mut names: Vec<String> = of_tab().into_iter().filter_map(|o| o.part).collect();
    names.sort();
    assert_eq!(names, ["c", "o"]);
    s.st.engine.outputs().set_kept(&join.handle, true).unwrap();
    let started = s.st.engine.rerun_output(req(&s.sales, "k1", JOIN), &join.handle).unwrap();
    let databrain_query_engine::RunResponse::Started { job_id, .. } = started else { panic!("not started") };
    while s.st.engine.is_running(&job_id) {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let now = of_tab();
    let new_join = now.iter().find(|o| o.part.is_none() && o.handle != join.handle).expect("a new join result");
    assert!(new_join.kept, "the refreshed join is kept");
    assert!(now.iter().filter(|o| o.part.is_some()).all(|o| !o.kept), "no part took the keep");
}

/// Errors point where they are in the editor: a refusal before the run
/// names its statement (bytes here; the app gives the UI UTF-16), and a
/// server's position counts in the text as written, not as bound.
#[tokio::test(flavor = "multi_thread")]
async fn errors_point_where_they_are_written() {
    let s = setup().await;
    // A part that writes, in the second statement of a script.
    let script = "select 1;\nwith a as (@\"Sales DB\" delete from orders returning id) select * from a";
    let e = s.run(req(&s.sales, "t9", script)).await.unwrap_err();
    let at = e.statement.expect("its statement");
    assert_eq!((at.index, &script[at.start..at.end]), (1, &script[10..]));
    assert_eq!(e.position, Some(script[10..].find("delete").unwrap() as u32 + 1));
    // A read-only connection's refusal names its statement too.
    let ro = "select 1;\ndelete from customers";
    let e = s.run(req(&s.crm, "t9", ro)).await.unwrap_err();
    let at = e.statement.expect("its statement");
    assert_eq!((at.index, &ro[at.start..at.end]), (1, "delete from customers"), "{e:?}");
    // An unknown connection: the part's statement and where its name is.
    let unknown = "select 1;\nwith a as (@nope select 1) select * from a";
    let e = s.run(req(&s.sales, "t9", unknown)).await.unwrap_err();
    assert_eq!(e.statement.map(|a| a.index), Some(1), "{e:?}");
    assert_eq!(e.position, Some(unknown[10..].find("@nope").unwrap() as u32 + 1));
    // A value longer than its `:name` before the error: the position is the written one.
    let long = HashMap::from([("v".to_string(), ParamValue { value: "a much longer value than the name".into(), raw: false, typed: None })]);
    let plain = "select :v, nope from orders";
    let mut r = req(&s.sales, "t9", plain);
    r.params = long.clone();
    let out = s.run(r).await.unwrap();
    assert_eq!(out[0].error.as_ref().and_then(|e| e.position), Some(plain.find("nope").unwrap() as u32 + 1), "{:?}", out[0].error);
    // The same in a part (it runs as bound: nothing to push).
    let part = "with a as (@crm select :v, nope from customers) select * from a";
    let mut r = req(&s.sales, "t9", part);
    r.params = long;
    let out = s.run(r).await.unwrap();
    assert_eq!(out[0].error.as_ref().and_then(|e| e.position), Some(part.find("nope").unwrap() as u32 + 1), "{:?}", out[0].error);
}

/// Two combined statements of one run, each with a part of the same name:
/// each part keeps its own result (their ids carry the statement and the
/// part's place, not its name), and each join reads its own part.
#[tokio::test(flavor = "multi_thread")]
async fn parts_of_one_name_in_two_statements_keep_their_own_rows() {
    let s = setup().await;
    let script = "with o as (@\"Sales DB\" select id from orders where id = 1) select id from o;\n\
                  with o as (@\"Sales DB\" select id from orders where id = 3) select id from o";
    let out = s.run(req(&s.sales, "k2", script)).await.unwrap();
    assert_eq!(out.len(), 2);
    assert_eq!(s.rows(&out[0]), ["1"]);
    assert_eq!(s.rows(&out[1]), ["3"]);
    let parts: Vec<(String, String)> =
        s.st.engine.outputs().list().into_iter().filter(|o| o.tab_id == "k2" && o.part.is_some()).map(|o| (o.result_id.clone(), o.sql.clone())).collect();
    assert_eq!(parts.len(), 2, "{parts:?}");
    assert_ne!(parts[0].0, parts[1].0, "two results, not one replaced");
    for (rid, sql) in &parts {
        let rs = s.st.engine.results().get(rid).unwrap();
        let mut g = rs.lock();
        let page = g.page(&databrain_result_store::ViewSpec::default(), 0, 10).unwrap();
        let want = if sql.contains("id = 1") { "1" } else { "3" };
        assert_eq!(page.rows.iter().map(|r| r[0].clone().unwrap_or_default()).collect::<Vec<_>>(), [want], "{sql}");
    }
}

/// A limit pushed with a WHERE, which a server may read more loosely
/// (here SQLite's `COLLATE NOCASE`): when its rows were all taken by ones the
/// query then dropped, the part is read again without the limit, and the
/// answer is the one without pushdown.
#[tokio::test(flavor = "multi_thread")]
async fn a_limit_filled_by_rows_the_query_drops_is_read_again() {
    let s = setup().await;
    s.ok(&s.sales, "create table people (id integer, name text collate nocase); insert into people values (1, 'Ann'), (2, 'ANN'), (3, 'ann'), (4, 'Bo')").await;
    let q = "with p as (@\"Sales DB\" select * from people) select id from p where name = 'ann' limit 2";
    let on = s.run(req(&s.sales, "l1", q)).await.unwrap();
    let mut off_req = req(&s.sales, "l1", q);
    off_req.pushdown = Some(false);
    let off = s.run(off_req).await.unwrap();
    assert_eq!(s.rows(&on[0]), s.rows(&off[0]));
    assert_eq!(s.rows(&on[0]), ["3"]);
    assert!(on[0].notices.iter().any(|n| n.contains("read again without the limit")), "{:?}", on[0].notices);
    // A filter the server reads as DuckDB does: the limit holds, nothing is read again.
    let exact = s.run(req(&s.sales, "l1", "with p as (@\"Sales DB\" select * from people) select id from p where id > 1 limit 2")).await.unwrap();
    assert_eq!(s.rows(&exact[0]).len(), 2);
    assert!(exact[0].notices.is_empty(), "{:?}", exact[0].notices);
    let sent: Vec<String> = s
        .events
        .0
        .lock()
        .iter()
        .filter_map(|e| match e {
            JobEvent::PartFinished { output, .. } => Some(output.sql.clone()),
            _ => None,
        })
        .collect();
    assert!(sent.iter().any(|x| x.contains("\"id\" > 1") && x.contains("LIMIT 2")), "{sent:?}");
}

/// A part's column types are read once and kept: a later run uses them,
/// and one whose part arrives with other types (the table changed behind
/// DataBrain's back) is run again with them read anew, to the same rows as
/// without pushdown.
#[tokio::test(flavor = "multi_thread")]
async fn kept_part_types_that_changed_are_read_again() {
    let s = setup().await;
    let q = "with o as (@\"Sales DB\" select * from orders) select id from o where customer_id = 10 order by id";
    let first = s.run(req(&s.sales, "c1", q)).await.unwrap();
    assert_eq!(s.rows(&first[0]), ["1", "2"]);
    assert!(first[0].notices.is_empty());
    // Changed behind the run loop: customer_id is text now.
    let sess = s.st.engine.session_for_tests(&s.sales).await.unwrap();
    for stmt in [
        "drop table orders",
        "create table orders (id integer, customer_id text, total real)",
        "insert into orders values (1, '10', 5.5), (2, '10', 4.5), (3, '20', 7)",
    ] {
        sess.execute(databrain_connector_core::Statement::internal(stmt), Default::default()).await.unwrap().collect().await.unwrap();
    }
    let again = s.run(req(&s.sales, "c1", q)).await.unwrap();
    assert!(again[0].error.is_none(), "{:?}", again[0].error);
    let mut off_req = req(&s.sales, "c1", q);
    off_req.pushdown = Some(false);
    let off = s.run(off_req).await.unwrap();
    assert_eq!(s.rows(&again[0]), s.rows(&off[0]), "{:?}", again[0].error);
    assert!(again[0].notices.iter().any(|n| n.contains("column types had changed")), "{:?}", again[0].notices);
}

/// A combined statement's parts share its memory: two that each fit but
/// not together are both read whole, one of them on disk, and the join's
/// rows and types are the ones it has with a large budget.
#[tokio::test(flavor = "multi_thread")]
async fn parts_share_the_statements_memory() {
    let s = setup().await;
    s.ok(
        &s.sales,
        "create table wide (id integer, s text, amount numeric(12,2), at text); \
         with recursive n(i) as (select 1 union all select i + 1 from n where i < 30000) \
         insert into wide select i, hex(randomblob(40)), i / 100.0, datetime('2024-01-01', '+' || i || ' seconds') from n",
    )
    .await;
    let q = "with a as (@\"Sales DB\" select id, s, amount from wide), b as (@\"Sales DB\" select id, s, at from wide) \
             select count(*), round(sum(a.amount), 2), min(b.at) from a join b using (id)";
    let mut off = req(&s.sales, "m1", q);
    off.pushdown = Some(false);
    let large = s.run(off.clone()).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    databrain_app::api::set_results_spill(&s.st.engine, dir.path());
    // The parts spill a few MB: not refused because this machine's disk is
    // below the app's free-space floor (1 to 4 GB), which other tests check.
    s.st.engine.outputs().set_free_disk_probe(None, 0);
    s.st.engine.outputs().set_budget(0); // the 16 MB floor: 8 MB a statement
    let small = s.run(off).await.unwrap();
    // One part alone fits in the statement's memory.
    let alone = "with a as (@\"Sales DB\" select id, s, amount from wide) select count(*) from a";
    let mut one = req(&s.sales, "m2", alone);
    one.pushdown = Some(false);
    s.run(one).await.unwrap();
    let single: Vec<_> = s.st.engine.outputs().list().into_iter().filter(|o| o.tab_id == "m2" && o.part.is_some() && o.active).collect();
    assert_eq!(single.iter().filter(|o| o.spilled).count(), 0, "{:?}", single.iter().map(|o| (o.bytes, o.spilled)).collect::<Vec<_>>());
    assert!(small[0].error.is_none(), "{:?}", small[0].error);
    assert_eq!(s.rows(&small[0]), s.rows(&large[0]));
    assert_eq!(small[0].result.as_ref().unwrap().columns, large[0].result.as_ref().unwrap().columns);
    let parts: Vec<_> = s.st.engine.outputs().list().into_iter().filter(|o| o.tab_id == "m1" && o.part.is_some() && o.active).collect();
    assert_eq!(parts.len(), 2);
    // On disk: one alone fits (above), together they don't (both may go
    // when they pass the cap at once).
    assert!(parts.iter().any(|o| o.spilled), "{:?}", parts.iter().map(|o| (o.bytes, o.spilled)).collect::<Vec<_>>());
    assert!(parts.iter().all(|o| !o.truncated));
}

/// A CTE that names its columns reads a part's columns by place: kept types
/// whose names come in another order now (the table was made again) are
/// old, and the run is done again with them read anew.
#[tokio::test(flavor = "multi_thread")]
async fn kept_types_in_another_order_are_read_again() {
    let s = setup().await;
    s.ok(&s.sales, "create table pair (a integer, b integer); insert into pair values (1, 5), (2, 6)").await;
    let q = "with p(x, y) as (@\"Sales DB\" select * from pair) select x from p where y = 5";
    assert_eq!(s.rows(&s.run(req(&s.sales, "r1", q)).await.unwrap()[0]), ["1"]);
    let sess = s.st.engine.session_for_tests(&s.sales).await.unwrap();
    for stmt in ["drop table pair", "create table pair (b integer, a integer)", "insert into pair values (5, 1), (6, 2)"] {
        sess.execute(databrain_connector_core::Statement::internal(stmt), Default::default()).await.unwrap().collect().await.unwrap();
    }
    let again = s.run(req(&s.sales, "r1", q)).await.unwrap();
    let mut off = req(&s.sales, "r1", q);
    off.pushdown = Some(false);
    assert_eq!(s.rows(&again[0]), s.rows(&s.run(off).await.unwrap()[0]), "{:?}", again[0].error);

    // `dbr --csv` prints the tapped rows as they are read: with the kept
    // types old again, what it is handed is exactly the stored result, never
    // the rows of an attempt that was then done again.
    let sess = s.st.engine.session_for_tests(&s.sales).await.unwrap();
    for stmt in ["drop table pair", "create table pair (a integer, b integer)", "insert into pair values (1, 5), (2, 6), (3, 5)"] {
        sess.execute(databrain_connector_core::Statement::internal(stmt), Default::default()).await.unwrap().collect().await.unwrap();
    }
    assert_eq!(s.rows(&s.run(req(&s.sales, "r1", q)).await.unwrap()[0]), ["1", "3"], "kept types for this order");
    for stmt in ["drop table pair", "create table pair (b integer, a integer)", "insert into pair values (5, 1), (6, 2), (5, 3), (1, 5), (9, 5)"] {
        sess.execute(databrain_connector_core::Statement::internal(stmt), Default::default()).await.unwrap().collect().await.unwrap();
    }
    let (tap, mut rx) = s.st.engine.tap_rows("r1");
    let run = {
        let (engine, hub, r) = (s.st.engine.clone(), s.st.hub.clone(), req(&s.sales, "r1", q));
        tokio::spawn(async move { engine.run_and_wait(&hub, r, None).await })
    };
    let mut tapped = Vec::new();
    let mut run = std::pin::pin!(run);
    let out = loop {
        tokio::select! {
            b = rx.recv() => tapped.extend(b),
            out = &mut run => break out.unwrap().unwrap(),
        }
    };
    while let Ok(b) = rx.try_recv() {
        tapped.push(b);
    }
    drop(tap);
    assert!(out[0].error.is_none(), "{:?}", out[0].error);
    let stored = s.rows(&out[0]);
    let mut off = req(&s.sales, "r2", q);
    off.pushdown = Some(false);
    assert_eq!(stored, s.rows(&s.run(off).await.unwrap()[0]));
    assert_eq!(stored, ["1", "9"], "x is b now (columns by place), y = a = 5");
    assert!(tapped.iter().all(|b| b.index == 0));
    let schema = tapped.first().map(|b| b.batch.schema()).expect("rows were tapped");
    let mut rs = databrain_result_store::ResultSet::new("tapped", schema);
    for b in tapped {
        rs.push(b.batch);
    }
    rs.finish(false);
    let page = rs.page(&databrain_result_store::ViewSpec::default(), 0, 1000).unwrap();
    let printed: Vec<String> = page.rows.iter().map(|row| row.iter().map(|v| v.clone().unwrap_or_default()).collect::<Vec<_>>().join("|")).collect();
    assert_eq!(printed, stored, "dbr prints what the result holds");
}

/// "Run this part" (docs/design/combined-phase3.md §5): one part alone on
/// its connection, as the tab's result, read whole up to the part cap; the
/// other parts and the join don't run.
#[tokio::test(flavor = "multi_thread")]
async fn a_part_runs_alone_as_the_tabs_result() {
    let s = setup().await;
    let mut r = req(&s.sales, "t-part", JOIN);
    r.only_part = Some("C".into());
    r.row_limit = Some(1);
    let out = s.run(r).await.unwrap();
    assert!(out[0].error.is_none(), "{:?}", out[0].error);
    // Read whole, not cut at the tab's row limit.
    assert_eq!(s.rows(&out[0]), vec!["10|Ann", "20|Bo", "30|Cy"]);
    let of_tab: Vec<_> = s.st.engine.outputs().list().into_iter().filter(|o| o.tab_id == "t-part" && o.active).collect();
    assert_eq!(of_tab.len(), 1, "only the part ran: {of_tab:?}");
    let o = &of_tab[0];
    assert_eq!(
        (o.part_of.as_deref(), o.part.as_deref(), o.connection_id.as_str(), o.sql.as_str()),
        (Some("c"), None, s.crm.as_str(), "select id, name from customers")
    );
    assert_eq!(o.row_limit, None);
    assert!(!s.events.0.lock().iter().any(|e| matches!(e, JobEvent::PartFinished { tab_id, .. } if tab_id == "t-part")));
    let hist = s.st.workspace.list_history(&Default::default()).unwrap();
    assert!(hist.iter().any(|h| h.connection_id.as_deref() == Some(s.crm.as_str())
        && h.sql == "select id, name from customers"
        && h.output_handle.as_deref() == Some(o.handle.as_str())));

    // Past the part cap it fails, as a part does.
    let mut r = req(&s.sales, "t-part", JOIN);
    r.only_part = Some("o".into());
    r.part_rows = Some(2);
    let e = s.run(r).await.unwrap()[0].error.clone().expect("too large");
    assert_eq!(e.code.as_deref(), Some(databrain_query_engine::PART_TOO_LARGE));
    assert!(e.message.starts_with("Part `o` (on \"Sales DB\"): it has more than 2 rows"), "{}", e.message);

    // Its error is marked in the part.
    let sql = "with a as (@crm select nope from customers), b as (@\"Sales DB\" select 1) select * from a, b";
    let mut r = req(&s.sales, "t-part", sql);
    r.only_part = Some("a".into());
    let e = s.run(r).await.unwrap()[0].error.clone().expect("failed");
    assert!(e.message.starts_with("Part `a` (on \"crm\"): "), "{}", e.message);
    assert!(e.position.is_some_and(|p| p as usize > sql.find("select nope").unwrap()), "{e:?}");

    // Refused: no such part, or not one combined statement; and the whole
    // statement is checked (a part that writes refuses the others too).
    let mut r = req(&s.sales, "t-part", JOIN);
    r.only_part = Some("x".into());
    let hist = s.st.workspace.list_history(&Default::default()).unwrap().len();
    let e = s.run(r).await.unwrap_err();
    assert!(e.message.contains("no part named `x`") && e.statement.is_some(), "{e:?}");
    assert_eq!(s.st.workspace.list_history(&Default::default()).unwrap().len(), hist, "nothing ran, no history");
    let mut r = req(&s.sales, "t-part", &format!("select 1;\n{JOIN}"));
    r.only_part = Some("c".into());
    assert!(s.run(r).await.unwrap_err().message.contains("A part runs alone from its combined statement"));
    let mut r = req(&s.sales, "t-part", "select 1");
    r.only_part = Some("c".into());
    assert!(s.run(r).await.is_err());
    let mut r = req(&s.sales, "t-part", "with a as (@\"Sales DB\" delete from orders returning id), c as (@crm select 1) select * from c");
    r.only_part = Some("c".into());
    assert!(s.run(r).await.unwrap_err().message.contains("must be a query that only reads"));
    let out = s.ok(&s.sales, "select count(*) from orders").await;
    assert_eq!(s.rows(&out[0]), vec!["3"]);
}

/// A part run alone is refused wherever its statement is: from the
/// assistant or MCP, in a dashboard, past the tab's open transaction, or
/// beside a part that writes. Nothing of it runs. In a notebook cell it runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_part_alone_is_refused_where_its_statement_is() {
    let s = setup().await;
    let alone = |tab: &str, sql: &str, part: &str| {
        let mut r = req(&s.sales, tab, sql);
        r.only_part = Some(part.into());
        r
    };
    let ran = |tab: &str| s.st.engine.outputs().list().into_iter().filter(|o| o.tab_id == tab).count();
    for origin in [databrain_workspace::Origin::Ai, databrain_workspace::Origin::Mcp] {
        let mut r = alone("t-ref", JOIN, "c");
        r.origin = origin;
        assert_eq!(s.run(r).await.unwrap_err().kind, "unsupported", "{origin:?}");
    }
    assert_eq!(s.run(alone("dash:d1:c1", JOIN, "c")).await.unwrap_err().kind, "unsupported");
    assert_eq!(ran("dash:d1:c1"), 0);
    let mut cell = alone("nb:n1:c1", JOIN, "c");
    cell.session_key = Some("nb:n1".into());
    let out = s.run(cell).await.unwrap();
    assert_eq!(s.rows(&out[0]), vec!["10|Ann", "20|Bo", "30|Cy"]);
    // The tab's transaction: refused for the part on its connection, and for
    // the other part too (the statement is checked as a whole).
    s.run(req(&s.sales, "t-ref", "begin")).await.unwrap();
    for part in ["o", "c"] {
        let e = s.run(alone("t-ref", JOIN, part)).await.unwrap_err();
        assert!(e.message.contains("wouldn't see this tab's open transaction"), "{part}: {}", e.message);
    }
    s.run(req(&s.sales, "t-ref", "rollback")).await.unwrap();
    // A part writing to the read-only connection refuses the part that reads.
    let e = s
        .run(alone("t-ref", "with w as (@crm delete from customers returning id), o as (@\"Sales DB\" select 1 as x) select * from o, w", "o"))
        .await
        .unwrap_err();
    assert!(e.message.contains("must be a query that only reads"), "{}", e.message);
    assert_eq!(ran("t-ref"), 0);
    let out = s.ok(&s.crm, "select count(*) from customers").await;
    assert_eq!(s.rows(&out[0]), vec!["3"]);
    // Allowed once out of the transaction, on the tab.
    let out = s.run(alone("t-ref", JOIN, "c")).await.unwrap();
    assert!(out[0].error.is_none(), "{:?}", out[0].error);
}

/// A part that fails when run alone is in its connection's history with
/// what it sent, as a part that succeeds is; not in the Results one's.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_part_alone_is_its_connections_history() {
    let s = setup().await;
    let sql = "with a as (@crm select nope from customers), b as (@\"Sales DB\" select 1 as x) select * from a, b";
    let mut r = req(&s.sales, "t-hist", sql);
    r.only_part = Some("a".into());
    assert!(s.run(r).await.unwrap()[0].error.is_some());
    let hist = s.st.workspace.list_history(&Default::default()).unwrap();
    let row = hist.iter().find(|h| h.sql == "select nope from customers").expect("the part's history row");
    assert_eq!(row.connection_id.as_deref(), Some(s.crm.as_str()));
    assert!(row.error.is_some());
    assert!(!hist.iter().any(|h| h.sql == sql), "the whole statement isn't the history of a part run alone");
}

/// "Run the join only" (docs/design/combined-phase3.md §5): a part this tab
/// read already, and that nothing DataBrain ran has written since, isn't
/// read again; one whose database was written (on this connection or
/// another to the same file), whose SQL changed, or another tab's, is.
#[tokio::test(flavor = "multi_thread")]
async fn the_join_runs_again_on_the_parts_it_read() {
    let s = setup().await;
    let history = |s: &Setup| s.st.workspace.list_history(&Default::default()).unwrap().len();
    let first = s.run(req(&s.sales, "t-reuse", JOIN)).await.unwrap();
    assert_eq!(s.rows(&first[0]), vec!["Ann|10.0", "Bo|7.0"]);
    s.events.0.lock().clear();

    // Nothing written since: both parts reused, no history row for them.
    let before = history(&s);
    let out = s.run(join_only(&s.sales, "t-reuse", JOIN)).await.unwrap();
    assert_eq!(s.rows(&out[0]), vec!["Ann|10.0", "Bo|7.0"]);
    assert_eq!(parts_run(&s, "t-reuse"), vec![("o".to_string(), true), ("c".to_string(), true)]);
    assert!(out[0].notices.iter().any(|n| n.contains("Reused this tab's rows of `o` (read ") && n.contains("outside DataBrain")), "{:?}", out[0].notices);
    assert_eq!(history(&s), before + 1, "only the join's");
    // Reused parts are the tab's results again (not freed as old ones).
    let active: Vec<_> = s.st.engine.outputs().list().into_iter().filter(|o| o.tab_id == "t-reuse" && o.active).collect();
    assert_eq!(active.iter().filter(|o| o.part.is_some()).count(), 2, "{active:?}");

    // A write on Sales DB (another tab): its part is read again, crm's isn't.
    s.ok(&s.sales, "insert into orders values (4, 30, 1)").await;
    s.events.0.lock().clear();
    let out = s.run(join_only(&s.sales, "t-reuse", JOIN)).await.unwrap();
    assert_eq!(s.rows(&out[0]), vec!["Ann|10.0", "Bo|7.0", "Cy|1.0"]);
    assert_eq!(parts_run(&s, "t-reuse"), vec![("c".to_string(), true), ("o".to_string(), false)]);

    // Another connection to the same file writes: the same.
    let copy = s.st.workspace.get_connection(&s.sales).unwrap();
    let copy = s.st.workspace.save_connection(ConnectionProfile { id: String::new(), name: "Sales copy".into(), ..copy }).unwrap();
    s.ok(&copy.id, "update orders set total = 2 where id = 4").await;
    s.events.0.lock().clear();
    let out = s.run(join_only(&s.sales, "t-reuse", JOIN)).await.unwrap();
    assert_eq!(s.rows(&out[0]), vec!["Ann|10.0", "Bo|7.0", "Cy|2.0"]);
    assert!(parts_run(&s, "t-reuse").contains(&("o".to_string(), false)));

    // A read doesn't count as a write; another tab, or a part whose SQL
    // changed, reads again.
    s.ok(&s.sales, "select count(*) from orders").await;
    s.events.0.lock().clear();
    s.run(join_only(&s.sales, "t-other", JOIN)).await.unwrap();
    let mut other = parts_run(&s, "t-other");
    other.sort();
    assert_eq!(other, vec![("c".to_string(), false), ("o".to_string(), false)]);
    s.events.0.lock().clear();
    let out =
        s.run(join_only(&s.sales, "t-reuse", &JOIN.replace("select id, name from customers", "select id, upper(name) as name from customers"))).await.unwrap();
    assert_eq!(s.rows(&out[0]), vec!["ANN|10.0", "BO|7.0", "CY|2.0"]);
    assert_eq!(parts_run(&s, "t-reuse").iter().filter(|(p, reused)| p == "c" && !reused).count(), 1);
}

/// A "Run the join only" request.
fn join_only(conn: &str, tab: &str, sql: &str) -> RunRequest {
    let mut r = req(conn, tab, sql);
    r.reuse_parts = true;
    r
}

/// The parts of `tab`'s runs (since the events were last cleared), and
/// whether each was reused.
fn parts_run(s: &Setup, tab: &str) -> Vec<(String, bool)> {
    s.events
        .0
        .lock()
        .iter()
        .filter_map(|e| match e {
            JobEvent::PartFinished { tab_id, part, reused, .. } if tab_id == tab => Some((part.clone(), *reused)),
            _ => None,
        })
        .collect()
}

/// What is never reused: a part read while a write went on there (another
/// process's, through the workspace file), one read before the
/// connection's settings changed, one whose rows change with the time, a
/// DuckDB part. A part run alone ("Run this part") is reused like a join's.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_join_doesnt_reuse() {
    let s = setup().await;
    let reused = |s: &Setup, tab: &str| parts_run(s, tab).into_iter().filter(|(_, r)| *r).map(|(p, _)| p).collect::<Vec<_>>();
    // A write going on in another process: parts read meanwhile aren't
    // reused, even once it ended; the ones read after are.
    let now = databrain_workspace::now_ms();
    let open = s.st.workspace.begin_write(std::slice::from_ref(&s.crm), now).unwrap();
    s.run(req(&s.sales, "t-n1", JOIN)).await.unwrap();
    s.events.0.lock().clear();
    s.run(join_only(&s.sales, "t-n1", JOIN)).await.unwrap();
    assert_eq!(reused(&s, "t-n1"), ["o"], "crm's part was read during the write");
    s.st.workspace.end_write(std::slice::from_ref(&s.crm), &open).unwrap();
    s.events.0.lock().clear();
    s.run(join_only(&s.sales, "t-n1", JOIN)).await.unwrap();
    assert_eq!(reused(&s, "t-n1"), ["o"], "nor after it ended");
    s.events.0.lock().clear();
    s.run(join_only(&s.sales, "t-n1", JOIN)).await.unwrap();
    assert_eq!(reused(&s, "t-n1"), ["o", "c"]);

    // The connection's settings changed (another user or database): read again.
    let p = s.st.workspace.get_connection(&s.crm).unwrap();
    let mut changed = p.clone();
    changed.config.options.insert("note".into(), "x".into());
    databrain_app::api::save_connection(
        &s.st,
        databrain_app::api::SaveConnectionArgs { profile: changed, secret: None, clear_secret: false, extra_secrets: Default::default() },
    )
    .unwrap();
    s.events.0.lock().clear();
    s.run(join_only(&s.sales, "t-n1", JOIN)).await.unwrap();
    assert_eq!(reused(&s, "t-n1"), ["o"]);

    // Rows that change with the time; a DuckDB part.
    let timed = "with o as (@\"Sales DB\" select id, current_timestamp as at from orders), c as (@crm select id from customers) select count(*) from o, c";
    let out = s.run(req(&s.sales, "t-n2", timed)).await.unwrap();
    assert!(out[0].error.is_none(), "{:?}", out[0].error);
    s.events.0.lock().clear();
    s.run(join_only(&s.sales, "t-n2", timed)).await.unwrap();
    assert_eq!(reused(&s, "t-n2"), ["c"]);
    let results = s.st.engine.results_connection().unwrap().name;
    let duck = format!("with d as (@\"{results}\" select 1 as x), c as (@crm select id from customers) select count(*) from d, c");
    let out = s.run(req(&s.sales, "t-n3", &duck)).await.unwrap();
    assert!(out[0].error.is_none(), "{:?}", out[0].error);
    assert!(parts_run(&s, "t-n3").contains(&("d".to_string(), false)), "the DuckDB part ran");
    s.events.0.lock().clear();
    s.run(join_only(&s.sales, "t-n3", &duck)).await.unwrap();
    assert_eq!(reused(&s, "t-n3"), ["c"]);

    // A part run alone, then the join only: that part isn't read again.
    let mut r = req(&s.sales, "t-n4", JOIN);
    r.only_part = Some("c".into());
    s.run(r).await.unwrap();
    s.events.0.lock().clear();
    s.run(join_only(&s.sales, "t-n4", JOIN)).await.unwrap();
    assert_eq!(parts_run(&s, "t-n4"), vec![("c".to_string(), true), ("o".to_string(), false)]);
}

/// What DataBrain runs that may write moves the write count of every
/// connection to that server, however it ends: DML, DDL, a failed write,
/// a Commit, saved grid edits. Reads don't (on SQLite a function can't
/// write; `what_may_write` in the engine covers the other dialects), and
/// nothing counts as going on once it ended.
#[tokio::test(flavor = "multi_thread")]
async fn writes_mark_the_database_and_reads_dont() {
    let s = setup().await;
    let at = |id: &str| s.st.workspace.write_state(id, databrain_workspace::now_ms()).unwrap();
    let crm = at(&s.crm);
    s.ok(&s.sales, "select * from orders").await;
    let sales = at(&s.sales);
    s.ok(&s.sales, "select * from orders").await;
    assert_eq!(at(&s.sales), sales, "a read is no write");
    // A function called from a SQLite query can't write: no mark.
    let _ = s.run(req(&s.sales, "t-w", "select lower('x'), abs(-1)")).await;
    assert_eq!(at(&s.sales), sales, "built-in functions in a read are no write");
    for sql in ["delete from orders where id = 99", "create table t2 (x int)", "insert into nope values (1)"] {
        let before = at(&s.sales).0;
        let _ = s.run(req(&s.sales, "t-w", sql)).await;
        let (after, writing) = at(&s.sales);
        assert!(after > before && !writing, "{sql}: {before} -> {after}");
    }
    // The Commit button.
    s.run(req(&s.sales, "t-tx", "begin")).await.unwrap();
    s.run(req(&s.sales, "t-tx", "insert into orders values (9, 9, 9)")).await.unwrap();
    let before = at(&s.sales).0;
    databrain_app::api::end_transaction(&s.st, &s.sales, "t-tx", true).await.unwrap();
    assert!(at(&s.sales).0 > before);
    // Saved grid edits.
    let target = databrain_query_engine::edit::EditTarget {
        connection_id: s.sales.clone(),
        schema: "main".into(),
        table: "orders".into(),
        key_columns: vec![0],
        columns: vec![Some("id".into()), Some("customer_id".into()), Some("total".into())],
        apply: "transaction".into(),
    };
    let before = at(&s.sales).0;
    let edit = [databrain_query_engine::edit::EditStatement { sql: "UPDATE orders SET total = 8 WHERE id = 9".into(), expect_rows: Some(1) }];
    s.st.engine.apply_edits(&target, "t-e", &edit).await.unwrap();
    assert!(at(&s.sales).0 > before);
    assert!(!at(&s.sales).1);
    assert_eq!(at(&s.crm), crm, "another database");
}

/// Notebook cells (docs/design/combined-phase3.md §7): a cell may be a
/// combined query. Its parts run on sessions of the cell's run key (two
/// cells' parts of one name never share one), released when the cell
/// closes, never on the notebook's shared session. A transaction another
/// cell began on a part's connection refuses the part (it wouldn't see it),
/// as one a query tab began on a connection it then switched from does.
#[tokio::test(flavor = "multi_thread")]
async fn notebook_cells_run_combined_queries() {
    let s = setup().await;
    let cell = |conn: &str, c: &str, sql: &str| {
        let mut r = req(conn, &format!("nb:n1:{c}"), sql);
        r.session_key = Some("nb:n1".into());
        r
    };
    // The part sessions on a connection: (owner, part name).
    let parts_on = |conn: &str| -> Vec<(String, String)> {
        s.st.engine
            .session_keys(conn)
            .iter()
            .filter_map(|k| match SessionRole::parse(k) {
                SessionRole::Part { tab, name } => Some((tab, name)),
                _ => None,
            })
            .collect()
    };
    for c in ["c1", "c2"] {
        let out = s.run(cell(&s.sales, c, JOIN)).await.unwrap();
        assert_eq!(s.rows(&out[0]), vec!["Ann|10.0", "Bo|7.0"], "{c}");
    }
    assert_eq!(parts_on(&s.crm), vec![("nb:n1:c1".to_string(), "c".to_string()), ("nb:n1:c2".to_string(), "c".to_string())]);
    // The parts are the cell's outputs, read on the notebook's session later.
    let outs: Vec<_> = s.st.engine.outputs().list().into_iter().filter(|o| o.tab_id == "nb:n1:c1" && o.part.is_some()).collect();
    assert_eq!(outs.len(), 2, "{outs:?}");
    assert!(outs.iter().all(|o| o.session() == "nb:n1"), "{outs:?}");
    // Closing a cell releases its parts' sessions, not another cell's.
    s.st.engine.close_tab("nb:n1:c1");
    assert_eq!(parts_on(&s.crm), vec![("nb:n1:c2".to_string(), "c".to_string())]);
    // Closing the notebook's shared session leaves the cells' (the UI closes each cell).
    s.st.engine.close_tab("nb:n1");
    assert_eq!(parts_on(&s.crm), vec![("nb:n1:c2".to_string(), "c".to_string())]);
    s.st.engine.close_tab("nb:n1:c2");
    assert!(parts_on(&s.crm).is_empty() && parts_on(&s.sales).is_empty());

    // What a tab refuses, a cell refuses: the assistant and MCP, before any
    // connection is named, and a part that writes.
    for origin in [databrain_workspace::Origin::Ai, databrain_workspace::Origin::Mcp] {
        let mut r = cell(&s.sales, "c9", JOIN);
        r.origin = origin;
        let e = s.run(r).await.unwrap_err();
        assert_eq!(e.kind, "unsupported", "{origin:?}");
        assert!(!e.message.contains("crm") && !e.message.contains("Sales"), "{}", e.message);
    }
    let e = s.run(cell(&s.sales, "c9", "with w as (@crm delete from customers returning id) select * from w")).await.unwrap_err();
    assert!(e.message.contains("must be a query that only reads"), "{}", e.message);
    assert!(!s.st.engine.outputs().list().iter().any(|o| o.tab_id == "nb:n1:c9"));
    assert_eq!(s.rows(&s.ok(&s.crm, "select count(*) from customers").await[0]), vec!["3"]);

    // Cell c3 begins a transaction on Sales DB (the notebook's session there):
    // cell c4 on crm, whose part `o` is on Sales DB, is refused; nothing runs.
    s.run(cell(&s.sales, "c3", "begin")).await.unwrap();
    let e = s.run(cell(&s.crm, "c4", JOIN)).await.unwrap_err();
    assert!(e.message.contains("Part `o`") && e.message.contains("wouldn't see this notebook's open transaction"), "{}", e.message);
    assert!(!s.st.engine.outputs().list().iter().any(|o| o.tab_id == "nb:n1:c4"));
    // Another notebook, or a query tab, has no transaction there: it runs.
    let mut other = req(&s.crm, "nb:n2:c1", JOIN);
    other.session_key = Some("nb:n2".into());
    assert!(s.run(other).await.unwrap()[0].error.is_none());
    assert!(s.run(req(&s.crm, "t-nb", JOIN)).await.unwrap()[0].error.is_none());
    // Once it is rolled back, the cell runs.
    s.run(cell(&s.sales, "c3", "rollback")).await.unwrap();
    assert_eq!(s.rows(&s.run(cell(&s.crm, "c4", JOIN)).await.unwrap()[0]), vec!["Ann|10.0", "Bo|7.0"]);

    // A query tab that began a transaction on Sales DB and switched to crm:
    // its part on Sales DB is refused too, not only one on the tab's connection.
    s.run(req(&s.sales, "t-switch", "begin")).await.unwrap();
    let e = s.run(req(&s.crm, "t-switch", JOIN)).await.unwrap_err();
    assert!(e.message.contains("Part `o`") && e.message.contains("wouldn't see this tab's open transaction"), "{}", e.message);
    s.run(req(&s.sales, "t-switch", "rollback")).await.unwrap();
    assert!(s.run(req(&s.crm, "t-switch", JOIN)).await.unwrap()[0].error.is_none());
}

/// MongoDB parts (docs/design/combined-phase3.md §8): a read that gives
/// rows to join (find, aggregate without $out or $merge, countDocuments,
/// distinct), without `:name` parameters, is let through; anything else is
/// refused before anything runs. No server here: a part that passes fails
/// only when it connects.
#[tokio::test(flavor = "multi_thread")]
async fn mongodb_parts_only_read_rows() {
    let s = setup().await;
    let mut c = ConnectionConfig::new(ConnectorKind::Mongodb, AuthMethod::None);
    c.host = Some("db.invalid".into());
    s.st.workspace
        .save_connection(ConnectionProfile {
            id: String::new(),
            name: "mongo".into(),
            config: c,
            color: None,
            env: EnvTag::None,
            folder_id: None,
            has_secret: false,
            ai_policy: Default::default(),
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    let with = |part: &str| format!("with m as (@mongo {part}), c as (@crm select id, name from customers) select * from m join c on true");
    for (part, why) in [
        ("db.orders.deleteMany({a: 1})", "must be a query that only reads"),
        ("db.orders.aggregate([{$match: {}}, {$merge: 'copy'}])", "must be a query that only reads"),
        ("db.runCommand({find: 'orders'})", "must be find, aggregate, countDocuments or distinct"),
        ("db.orders.findOne({})", "must be find, aggregate, countDocuments or distinct"),
        (r#"{"explain": {"find": "orders"}}"#, "as a JSON command a MongoDB part must be find or aggregate"),
        ("db.orders.find({at: {$gt: :since}})", "parameters aren't bound in MongoDB parts yet (:since)"),
    ] {
        let e = s.run(req(&s.sales, "t-mongo", &with(part))).await.unwrap_err();
        assert!(e.message.contains("Part `m` (on \"mongo\")") && e.message.contains(why), "{part}: {}", e.message);
        assert!(!s.st.engine.outputs().list().iter().any(|o| o.tab_id == "t-mongo"), "{part}: nothing ran");
    }
    // Allowed: it gets as far as connecting (and the other part's rows aren't the join's).
    for part in
        ["db.orders.find({status: 'paid', at: '10:30'}, {_id: 0})", "db.orders.countDocuments({})", r#"{"aggregate": "orders", "pipeline": [], "cursor": {}}"#]
    {
        let out = s.run(req(&s.sales, "t-mongo2", &with(part))).await;
        let e = match out {
            Err(e) => e,
            Ok(o) => o[0].error.clone().expect("no server: the part fails"),
        };
        // Refused by nothing: it fails only reaching the server.
        assert_eq!(e.kind, "connection", "{part}: {e:?}");
    }
}

// ----------------------------------------------------- the assistant's combined run

/// `JOIN` with each part naming its connection by id, as the assistant runs it.
fn by_id(s: &Setup) -> String {
    JOIN.replace("@\"Sales DB\"", &format!("@id:{}", s.sales)).replace("@crm", &format!("@id:{}", s.crm))
}

/// The assistant's run: on Results, its parts in `scope`, each part's
/// masks from `masks`.
fn ai_req(
    s: &Setup,
    sql: &str,
    scope: Vec<String>,
    masks: impl Fn(&databrain_query_engine::OutputInfo) -> Result<Vec<String>, String> + Send + Sync + 'static,
) -> RunRequest {
    let mut r = req(&s.st.engine.results_connection().unwrap().id, "ai:chat-1", sql);
    r.origin = databrain_workspace::Origin::Ai;
    r.pushdown = Some(false);
    r.ai_parts = Some(Arc::new(databrain_query_engine::AiParts { scope, masks: Box::new(masks) }));
    r
}

/// With a scope, the assistant's parts run when each names an id in it;
/// the outer query reads each part with the masks it was given (asked for
/// every part, once its rows are an output).
#[tokio::test(flavor = "multi_thread")]
async fn the_assistants_parts_run_within_its_scope_masked() {
    let s = setup().await;
    let asked = Arc::new(parking_lot::Mutex::new(Vec::<(Option<String>, String)>::new()));
    let seen = asked.clone();
    let r = ai_req(&s, &by_id(&s), vec![s.sales.clone(), s.crm.clone()], move |o| {
        seen.lock().push((o.part.clone(), o.connection_id.clone()));
        // `name` of the customers part is sensitive.
        Ok(if o.part.as_deref() == Some("c") { vec!["name".into()] } else { vec![] })
    });
    let out = s.run(r).await.unwrap();
    assert!(out[0].error.is_none(), "{:?}", out[0].error);
    assert_eq!(s.rows(&out[0]), vec!["***|17.0"], "both customers' names masked, one group");
    let mut got = asked.lock().clone();
    got.sort();
    assert_eq!(got, vec![(Some("c".into()), s.crm.clone()), (Some("o".into()), s.sales.clone())]);
}

/// Refused before any lookup: a part named by name, or by an id outside the
/// scope (the same answer, naming no connection); without a scope, refused
/// as before. MCP's origin the same, and with a scope it runs.
#[tokio::test(flavor = "multi_thread")]
async fn the_assistants_parts_outside_its_scope_are_refused() {
    let s = setup().await;
    let named = s.run(ai_req(&s, JOIN, vec![s.sales.clone(), s.crm.clone()], |_| Ok(vec![]))).await.unwrap_err();
    let outside = s.run(ai_req(&s, &by_id(&s), vec![s.sales.clone()], |_| Ok(vec![]))).await.unwrap_err();
    for e in [&named, &outside] {
        assert_eq!(e.kind, "unsupported", "{}", e.message);
        assert!(!e.message.contains("crm") && !e.message.contains("Sales"), "{}", e.message);
    }
    assert_eq!(named.message, outside.message);
    let mut plain = req(&s.st.engine.results_connection().unwrap().id, "ai:chat-1", &by_id(&s));
    plain.origin = databrain_workspace::Origin::Ai;
    assert!(s.run(plain).await.unwrap_err().message.contains("not from ai"));
    // MCP (phase 4 §3): the same, refused without a scope and outside it …
    let mut plain = req(&s.st.engine.results_connection().unwrap().id, "ai:mcp", &by_id(&s));
    plain.origin = databrain_workspace::Origin::Mcp;
    assert!(s.run(plain).await.unwrap_err().message.contains("not from mcp"));
    for (sql, scope) in [(JOIN.to_string(), vec![s.sales.clone(), s.crm.clone()]), (by_id(&s), vec![s.sales.clone()])] {
        let mut mcp = ai_req(&s, &sql, scope, |_| Ok(vec![]));
        mcp.origin = databrain_workspace::Origin::Mcp;
        assert_eq!(s.run(mcp).await.unwrap_err().message, named.message);
    }
    // … and run within it, masked.
    let mut mcp =
        ai_req(&s, &by_id(&s), vec![s.sales.clone(), s.crm.clone()], |o| Ok(if o.part.as_deref() == Some("c") { vec!["name".into()] } else { vec![] }));
    mcp.origin = databrain_workspace::Origin::Mcp;
    let out = s.run(mcp).await.unwrap();
    assert!(out[0].error.is_none(), "{:?}", out[0].error);
    assert_eq!(s.rows(&out[0]), vec!["***|17.0"]);
}

/// The masks fail closed: an error or a panic for a part's output stops the
/// statement before the outer query reads any part.
#[tokio::test(flavor = "multi_thread")]
async fn the_assistants_masks_fail_closed() {
    let s = setup().await;
    let scope = vec![s.sales.clone(), s.crm.clone()];
    for fail in [true, false] {
        let r = ai_req(&s, &by_id(&s), scope.clone(), move |o| {
            if o.part.as_deref() != Some("c") {
                return Ok(vec![]);
            }
            if fail { Err("the rules couldn't be read".into()) } else { panic!("boom") }
        });
        let out = s.run(r).await.unwrap();
        let e = out[0].error.as_ref().expect("refused");
        assert!(e.message.contains("Part `c` (on \"crm\")") && e.message.contains("nothing was read through it"), "{}", e.message);
        assert!(out[0].result.is_none());
    }
}

/// `ai_parts` comes only from the code: a request from the UI that names it
/// gets none.
#[test]
fn the_ui_cant_give_a_scope() {
    let r: RunRequest = serde_json::from_value(serde_json::json!({
        "connection_id": "c", "tab_id": "t", "sql": "select 1",
        "ai_parts": {"scope": ["c"]},
    }))
    .unwrap();
    assert!(r.ai_parts.is_none());
}

/// The assistant's outer query failing in DuckDB is marked so (its message
/// may quote the parts' rows); DataBrain's refusal of SQL built from text
/// keeps its own code; the user's run is as before.
#[tokio::test(flavor = "multi_thread")]
async fn the_assistants_outer_failures_are_marked() {
    let s = setup().await;
    let scope = vec![s.sales.clone(), s.crm.clone()];
    let failing =
        by_id(&s).replace("select c.name, sum(o.total) as total", "select error(string_agg(c.name, ',')) as boom").replace(" group by 1 order by 1", "");
    let out = s.run(ai_req(&s, &failing, scope.clone(), |_| Ok(vec![]))).await.unwrap();
    assert_eq!(out[0].error.as_ref().and_then(|e| e.code.as_deref()), Some(databrain_query_engine::OUTER_FAILED));
    let built = by_id(&s).replace("from o join c", "from query('select 1') q, o join c");
    let out = s.run(ai_req(&s, &built, scope, |_| Ok(vec![]))).await.unwrap();
    assert_eq!(out[0].error.as_ref().and_then(|e| e.code.as_deref()), Some(databrain_connector_core::REFUSED_FOR_AI));
    // The user's own: no mark.
    let user = s
        .run(req(&s.sales, "t-user", &failing.replace(&format!("@id:{}", s.sales), "@\"Sales DB\"").replace(&format!("@id:{}", s.crm), "@crm")))
        .await
        .unwrap();
    let e = user[0].error.as_ref().expect("fails");
    assert_ne!(e.code.as_deref(), Some(databrain_query_engine::OUTER_FAILED));
    assert!(e.message.contains("Ann"), "the user reads their own error: {}", e.message);
}

/// History of a combined statement (docs/design/combined-phase4.md §4): its
/// join and the parts it ran are one group (`{job}:{index}`); another
/// statement of the script, a part run alone, an attempt that was read
/// again and reused parts aren't in it. A connection filter keeps the whole
/// group when one of its entries is on that connection.
#[tokio::test(flavor = "multi_thread")]
async fn a_combined_statement_is_one_group_in_history() {
    let s = setup().await;
    let results = s.st.engine.results_connection().unwrap().id;
    let hist = |s: &Setup| s.st.workspace.list_history(&Default::default()).unwrap();
    let group_of = |s: &Setup, sql: &str| hist(s).into_iter().find(|h| h.sql == sql).and_then(|h| h.group_id);

    // A script: a plain statement, then the combined one (index 1).
    let out = s.run(req(&s.sales, "g1", &format!("select 1 as one;\n{JOIN}"))).await.unwrap();
    assert!(out.iter().all(|o| o.error.is_none()), "{:?}", out.iter().map(|o| &o.error).collect::<Vec<_>>());
    let group = group_of(&s, JOIN).expect("the join has a group");
    assert!(group.ends_with(":1"), "{group}");
    assert_eq!(group_of(&s, "select 1 as one"), None, "a plain statement has none");
    let members = s.st.workspace.history_groups(std::slice::from_ref(&group)).unwrap();
    // Each part on its connection, with what it sent (pushdown may narrow it).
    let on = |conn: &str| members.iter().filter(|h| h.connection_id.as_deref() == Some(conn)).map(|h| h.sql.clone()).collect::<Vec<_>>();
    assert_eq!(members.len(), 3, "{members:?}");
    assert!(matches!(&on(&s.sales)[..], [sql] if sql.contains("from orders")), "{members:?}");
    assert_eq!(on(&s.crm), vec!["select id, name from customers".to_string()]);
    assert_eq!(on(&results), vec![JOIN.to_string()]);
    assert!(members.iter().all(|h| h.group_join == (h.sql == JOIN)), "only the join is marked as the join: {members:?}");
    assert_eq!(members.last().map(|h| h.sql.as_str()), Some(JOIN), "the join is written after its parts");

    // Filtered on crm (one part's connection): the whole group, nothing else.
    let crm = s.st.workspace.list_history(&databrain_workspace::HistoryQuery { connection_id: Some(s.crm.clone()), ..Default::default() }).unwrap();
    let crm_ids: Vec<i64> = crm.iter().map(|h| h.id).collect();
    for m in &members {
        assert!(crm_ids.contains(&m.id), "{} is kept with its group: {crm:?}", m.sql);
    }
    assert!(crm.iter().all(|h| h.group_id.as_deref() == Some(group.as_str()) || h.connection_id.as_deref() == Some(s.crm.as_str())), "{crm:?}");
    assert!(!crm.iter().any(|h| h.sql == "select 1 as one"));
    assert!(s.st.workspace.history_groups(&[]).unwrap().is_empty());

    // A failing part: its row and the join's error are the group.
    let failing = "with a as (@crm select nope from customers), b as (@\"Sales DB\" select 1 as x) select * from a, b";
    assert!(s.run(req(&s.sales, "g2", failing)).await.unwrap()[0].error.is_some());
    let g = group_of(&s, failing).expect("a failed join has its group");
    let m = s.st.workspace.history_groups(std::slice::from_ref(&g)).unwrap();
    assert!(m.iter().any(|h| h.sql == "select nope from customers" && h.error.is_some()), "{m:?}");
    assert!(m.iter().all(|h| h.group_id.as_deref() == Some(g.as_str())));

    // A part run alone is no group.
    let mut alone = req(&s.sales, "g3", JOIN);
    alone.only_part = Some("c".into());
    let before = hist(&s).len();
    assert!(s.run(alone).await.unwrap()[0].error.is_none());
    let new: Vec<_> = hist(&s).into_iter().take(hist(&s).len() - before).collect();
    assert_eq!(new.len(), 1, "{new:?}");
    assert_eq!(new[0].group_id, None);

    // Reused parts write nothing: the group is the join alone.
    s.run(req(&s.sales, "g4", JOIN)).await.unwrap();
    let mut join = req(&s.sales, "g4", JOIN);
    join.reuse_parts = true;
    s.run(join).await.unwrap();
    let latest = hist(&s).into_iter().next().unwrap();
    assert_eq!(latest.sql, JOIN);
    let m = s.st.workspace.history_groups(&[latest.group_id.clone().unwrap()]).unwrap();
    assert_eq!(m.len(), 1, "{m:?}");

    // An attempt read again (a pushed limit DuckDB's filter emptied): only
    // the final attempt's part is written.
    s.ok(&s.sales, "create table people (id integer, name text collate nocase); insert into people values (1, 'Ann'), (2, 'ANN'), (3, 'ann'), (4, 'Bo')").await;
    let q = "with p as (@\"Sales DB\" select * from people) select id from p where name = 'ann' limit 2";
    let out = s.run(req(&s.sales, "g5", q)).await.unwrap();
    assert!(out[0].notices.iter().any(|n| n.contains("read again without the limit")), "{:?}", out[0].notices);
    let g = group_of(&s, q).unwrap();
    let m = s.st.workspace.history_groups(std::slice::from_ref(&g)).unwrap();
    assert_eq!(m.len(), 2, "the join and its final part only: {m:?}");
    assert!(!m.iter().any(|h| h.sql.contains("LIMIT 2")), "the discarded attempt's limited read isn't written: {m:?}");

    // Filtered on crm: that Sales-only group isn't kept.
    let crm = s.st.workspace.list_history(&databrain_workspace::HistoryQuery { connection_id: Some(s.crm.clone()), ..Default::default() }).unwrap();
    assert!(!crm.iter().any(|h| h.group_id.as_deref() == Some(g.as_str())), "{crm:?}");

    // Kept part types that changed (an attempt read again): the final attempt's part only.
    let k = "with o as (@\"Sales DB\" select * from orders) select id from o where customer_id = 10 order by id";
    s.run(req(&s.sales, "g6", k)).await.unwrap();
    let sess = s.st.engine.session_for_tests(&s.sales).await.unwrap();
    for stmt in [
        "drop table orders",
        "create table orders (id integer, customer_id text, total real)",
        "insert into orders values (1, '10', 5.5), (2, '10', 4.5), (3, '20', 7)",
    ] {
        sess.execute(databrain_connector_core::Statement::internal(stmt), Default::default()).await.unwrap().collect().await.unwrap();
    }
    let again = s.run(req(&s.sales, "g6", k)).await.unwrap();
    assert!(again[0].notices.iter().any(|n| n.contains("column types had changed")), "{:?}", again[0].notices);
    let latest = hist(&s).into_iter().find(|h| h.sql == k).unwrap();
    let m = s.st.workspace.history_groups(&[latest.group_id.clone().unwrap()]).unwrap();
    assert_eq!(m.len(), 2, "the join and the final attempt's part: {m:?}");

    // A part run alone by a name the statement doesn't have: refused before it runs, nothing written.
    let mut bad = req(&s.sales, "g7", JOIN);
    bad.only_part = Some("nope".into());
    let before = hist(&s).len();
    assert!(s.run(bad).await.is_err_and(|e| e.message.contains("nope")));
    assert_eq!(hist(&s).len(), before);
    // One that fails on its server: its row, in no group.
    let mut failed = req(&s.sales, "g7", failing);
    failed.only_part = Some("a".into());
    assert!(s.run(failed).await.unwrap()[0].error.is_some());
    assert_eq!(hist(&s).len(), before + 1);
    assert_eq!((hist(&s)[0].sql.as_str(), hist(&s)[0].group_id.as_deref()), ("select nope from customers", None));

    // Deleting a group deletes its join and parts, nothing else.
    let n = hist(&s).len();
    s.st.workspace.delete_history_group(&group).unwrap();
    assert!(s.st.workspace.history_groups(std::slice::from_ref(&group)).unwrap().is_empty());
    assert_eq!(hist(&s).len(), n - 3);
    assert!(hist(&s).iter().any(|h| h.sql == "select 1 as one"));
}

/// Each part keeps its own trace with its history row; the join's says how
/// many parts it had and where its time went (the parts, then the join).
#[tokio::test(flavor = "multi_thread")]
async fn parts_and_the_join_keep_their_traces() {
    use databrain_query_engine::trace::Phase;
    let s = setup().await;
    s.st.engine.set_live_phases_after(std::time::Duration::ZERO);
    let out = s.run(req(&s.sales, "t1", JOIN)).await.unwrap();
    assert!(out[0].error.is_none(), "{:?}", out[0].error);
    let ws = &s.st.workspace;
    let hist = ws.list_history(&Default::default()).unwrap();
    let trace = |id: i64| -> databrain_query_engine::QueryTrace { serde_json::from_str(&ws.history_trace(id).unwrap().expect("traced")).unwrap() };
    let join = hist.iter().find(|h| h.group_join).expect("the join's row");
    let t = trace(join.id);
    assert_eq!(t.combined.as_ref().map(|c| (c.parts, c.reused)), Some((2, 0)), "{t:?}");
    let (parts, joined) = (t.phase(Phase::Parts).unwrap(), t.phase(Phase::Join).unwrap());
    assert!(joined.start_us >= parts.start_us + parts.us, "the join after its parts: {:?}", t.phases);
    for part in hist.iter().filter(|h| h.group_id == join.group_id && !h.group_join) {
        let p = trace(part.id);
        assert_eq!(p.fetch.as_ref().map(|f| f.rows), Some(3), "{p:?}");
        assert!(p.combined.is_none());
    }
    assert_eq!(hist.iter().filter(|h| h.group_id == join.group_id).count(), 3);
    // While it ran, the statement said its parts, then the join (and the
    // join's own phases); its parts' phases aren't the statement's.
    let said: Vec<Phase> = s
        .events
        .0
        .lock()
        .iter()
        .filter_map(|e| match e {
            JobEvent::PhaseStarted { tab_id, phase, step: None, .. } if tab_id == "t1" => Some(*phase),
            _ => None,
        })
        .collect();
    assert_eq!(said.first(), Some(&Phase::Parts), "{said:?}");
    assert_eq!(said.iter().filter(|p| **p == Phase::Parts).count(), 1, "{said:?}");
    let join_at = said.iter().position(|p| *p == Phase::Join).expect("the join said");
    assert!(said[join_at..].contains(&Phase::Server), "{said:?}");
}

/// A part stopped because another part failed says so in its trace (not "Stop").
#[tokio::test(flavor = "multi_thread")]
async fn a_part_stopped_by_another_ones_failure_says_so() {
    use databrain_query_engine::StopBy;
    let s = setup().await;
    let slow = "with recursive n(x) as (select 1 union all select x + 1 from n) select count(*) as c from n";
    let sql = format!("with a as (@crm select nope from customers), b as (@\"Sales DB\" {slow}) select * from a, b");
    let out = s.run(req(&s.sales, "t-fail", &sql)).await.unwrap();
    assert!(out[0].error.as_ref().is_some_and(|e| e.message.contains("Part `a`")), "{:?}", out[0].error);
    let ws = &s.st.workspace;
    let hist = ws.list_history(&Default::default()).unwrap();
    let b = hist.iter().find(|h| h.sql == slow).expect("the stopped part's row");
    let t: databrain_query_engine::QueryTrace = serde_json::from_str(&ws.history_trace(b.id).unwrap().unwrap()).unwrap();
    assert_eq!(t.stop.map(|x| x.by), Some(StopBy::PartFailed));
}
