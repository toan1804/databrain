//! The assistant's combined query (docs/design/combined-phase4.md §2):
//! `run_query` over parts on several connections, each under its own
//! connection's rules, asked once, its rows masked and shared as the parts'
//! connections say. Every allowed case next to its refused one.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use databrain_ai::{Caller, ToolContext, ToolHost};
use databrain_auth::{AuthMethod, MemoryStore};
use databrain_connector_core::external::ExternalTablesSlot;
use databrain_connector_core::{ConnectionConfig, ConnectorKind, ConnectorRegistry};
use databrain_query_engine::{EventHub, JobEvent, QueryEngine};
use databrain_result_store::ResultStore;
use databrain_workspace::{AiPolicy, ConnectionProfile, EnvTag, RunQueryPolicy, Workspace};
use parking_lot::Mutex;
use serde_json::{Value, json};

struct NullSink;
impl databrain_query_engine::EventSink for NullSink {
    fn emit(&self, _: JobEvent) {}
}

/// Approves (or not), keeping what it was asked; `edit` replaces the SQL.
struct Host {
    asked: Mutex<Vec<Value>>,
    approve: bool,
    edit: Option<String>,
    approvals: AtomicUsize,
}
impl Host {
    fn yes() -> Arc<Self> {
        Arc::new(Self { asked: Mutex::new(vec![]), approve: true, edit: None, approvals: AtomicUsize::new(0) })
    }
    fn editing(sql: &str) -> Arc<Self> {
        Arc::new(Self { asked: Mutex::new(vec![]), approve: true, edit: Some(sql.into()), approvals: AtomicUsize::new(0) })
    }
}
#[async_trait::async_trait]
impl ToolHost for Host {
    async fn approve(&self, _tool: &str, _summary: &str, detail: &Value) -> Option<Value> {
        self.approvals.fetch_add(1, Ordering::SeqCst);
        self.asked.lock().push(detail.clone());
        let mut v = detail.clone();
        if let Some(e) = &self.edit {
            v["sql"] = json!(e);
        }
        self.approve.then_some(v)
    }
}

struct Fx {
    engine: Arc<QueryEngine>,
    hub: Arc<EventHub>,
    ws: Arc<Workspace>,
    dir: std::path::PathBuf,
    /// The chat's connection: orders (with the buyer's email).
    shop: ConnectionProfile,
}

impl Drop for Fx {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn sqlite_db(dir: &std::path::Path, name: &str, sql: &str) -> String {
    let path = dir.join(format!("{name}.db"));
    rusqlite::Connection::open(&path).unwrap().execute_batch(sql).unwrap();
    path.to_string_lossy().into()
}

impl Fx {
    fn new(shop_policy: AiPolicy) -> Fx {
        let dir = std::env::temp_dir().join(format!("databrain-combined-ai-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let ws = Arc::new(Workspace::open_in_memory().unwrap());
        let hub = EventHub::new(Arc::new(NullSink));
        let slot = ExternalTablesSlot::new();
        let mut reg = ConnectorRegistry::new();
        reg.register(Arc::new(databrain_connector_sqlite::SqliteConnector));
        reg.register(Arc::new(databrain_connector_duckdb::DuckdbConnector::with_outputs(slot.clone())));
        let engine = QueryEngine::new(reg, ws.clone(), Arc::new(MemoryStore::default()), Arc::new(ResultStore::new()), hub.clone());
        slot.set(engine.external_tables());
        let shop_db = sqlite_db(
            &dir,
            "shop",
            "create table orders(id integer primary key, customer_id integer, email text, amount real);
             insert into orders values (1, 1, 'a@x.io', 100), (2, 2, 'b@x.io', 200), (3, 3, 'c@x.io', 150);",
        );
        let mut fx = Fx { engine, hub, ws, dir, shop: blank() };
        fx.shop = fx.conn("Shop", ConnectorKind::Sqlite, Some(shop_db), shop_policy, EnvTag::Dev);
        fx
    }

    fn conn(&self, name: &str, kind: ConnectorKind, file: Option<String>, ai_policy: AiPolicy, env: EnvTag) -> ConnectionProfile {
        let mut config = ConnectionConfig::new(kind, AuthMethod::None);
        config.file_path = file;
        self.ws.save_connection(ConnectionProfile { id: String::new(), name: name.into(), config, env, ai_policy, ..blank() }).unwrap()
    }

    /// Another SQLite connection holding `crm.customers(id, name, segment)`.
    fn crm(&self, name: &str, policy: AiPolicy) -> ConnectionProfile {
        let db = sqlite_db(
            &self.dir,
            name,
            "create table customers(id integer primary key, name text, segment text);
             insert into customers values (1, 'An', 'retail'), (2, 'Binh', 'retail'), (3, 'Chi', 'pro');",
        );
        self.conn(name, ConnectorKind::Sqlite, Some(db), policy, EnvTag::Dev)
    }

    fn ctx(&self, host: Arc<dyn ToolHost>, provider: Option<&str>) -> ToolContext {
        ToolContext {
            engine: self.engine.clone(),
            hub: self.hub.clone(),
            profile: self.ws.get_connection(&self.shop.id).unwrap(),
            session_id: Some("chat-1".into()),
            caller: Caller::Agent,
            host,
            cancel: Default::default(),
            results: Mutex::new(vec![]),
            provider_id: provider.map(str::to_string),
        }
    }
}

fn blank() -> ConnectionProfile {
    ConnectionProfile {
        id: String::new(),
        name: String::new(),
        config: ConnectionConfig::new(ConnectorKind::Sqlite, AuthMethod::None),
        color: None,
        env: EnvTag::Dev,
        folder_id: None,
        has_secret: false,
        ai_policy: AiPolicy::default(),
        created_at: 0,
        updated_at: 0,
    }
}

/// Reads without asking, shares its rows.
fn open() -> AiPolicy {
    AiPolicy { run_query: RunQueryPolicy::AutoRead, share_result_rows: true, share_sample_values: true, ..Default::default() }
}

const JOIN: &str = "with o as (@Shop select customer_id, email, amount from orders), c as (@CRM select id, name from customers) \
                    select c.name, o.email, o.amount from o join c on c.id = o.customer_id order by o.amount desc";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_assistant_runs_a_combined_query_once_approved() {
    let fx = Fx::new(open());
    let crm = fx.crm("CRM", open());
    let host = Host::yes();
    let o = fx.ctx(host.clone(), None).call("run_query", &json!({"sql": JOIN, "purpose": "Revenue by customer"})).await;
    assert!(o.content.contains("returned 3 rows"), "{}", o.content);
    assert!(o.content.contains("Chi\tc@x.io\t150"), "rows shared by both parts: {}", o.content);
    // Asked once, though both connections read without asking: a card for the whole.
    assert_eq!(host.approvals.load(Ordering::SeqCst), 1);
    let d = host.asked.lock()[0].clone();
    assert_eq!(d["combined"], json!(true));
    let results = fx.engine.results_connection().unwrap();
    assert_eq!(d["connection_id"], json!(results.id));
    let parts: Vec<(String, String)> =
        d["parts"].as_array().unwrap().iter().map(|p| (p["name"].as_str().unwrap().into(), p["connection_id"].as_str().unwrap().into())).collect();
    assert_eq!(parts, vec![("o".to_string(), fx.shop.id.clone()), ("c".to_string(), crm.id.clone())]);
    // What ran names each part by id, the outer query is DuckDB's.
    let sql = d["sql"].as_str().unwrap();
    assert!(sql.contains(&format!("@id:{}", fx.shop.id)) && sql.contains(&format!("@id:{}", crm.id)) && !sql.contains("@CRM"), "{sql}");
    assert!(d["outer"].as_str().unwrap().contains("(SELECT NULL)"));
    // Audited on Results (where it ran), every part listed.
    let a = fx.ws.list_audit(10).unwrap().into_iter().find(|a| a.tool == "run_query" && a.decision == "executed").unwrap();
    assert_eq!(a.connection_id.as_deref(), Some(results.id.as_str()));
    assert_eq!(a.args["parts"].as_array().unwrap().len(), 2);
}

/// A part may name only a connection the assistant may use: one with the AI
/// off and a made-up one get the same answer, which names neither of the
/// others (no "did you mean" outside them).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parts_name_only_connections_the_assistant_may_use() {
    let fx = Fx::new(open());
    fx.crm("Closed", AiPolicy { ai_enabled: false, ..open() });
    let host = Host::yes();
    let ask = |name: &str| JOIN.replace("@CRM", &format!("@{name}"));
    let closed = fx.ctx(host.clone(), None).call("run_query", &json!({"sql": ask("Closed")})).await.content;
    let made_up = fx.ctx(host.clone(), None).call("run_query", &json!({"sql": ask("Nope")})).await.content;
    assert_eq!(closed.replace("Closed", "X"), made_up.replace("Nope", "X"), "the same answer either way");
    assert!(closed.contains("no connection the assistant may use is named \"Closed\""), "{closed}");
    let near = fx.ctx(host.clone(), None).call("run_query", &json!({"sql": ask("Close")})).await.content;
    assert!(near.starts_with("ERROR") && !near.contains("Closed"), "no hint at a connection it may not use: {near}");
    // By id too.
    let id = fx.ws.list_connections().unwrap().into_iter().find(|c| c.name == "Closed").unwrap().id;
    let by_id = fx.ctx(host.clone(), None).call("run_query", &json!({"sql": JOIN.replace("@CRM", &format!("@id:{id}"))})).await.content;
    assert!(by_id.contains("no connection the assistant may use has the id"), "{by_id}");
    assert_eq!(host.approvals.load(Ordering::SeqCst), 0, "nothing asked");
}

/// What a part may not be: on DuckDB, reading a table the rules deny, a
/// read that may write through a function (asked or confirmed), on a
/// connection that doesn't allow this provider. Each refused before
/// anything is asked; the allowed twin of each runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parts_are_checked_on_their_own_connections() {
    let fx = Fx::new(open());
    fx.crm("CRM", open());
    let host = Host::yes();
    let run = |sql: String, provider: Option<&'static str>| {
        let ctx = fx.ctx(host.clone(), provider);
        async move { ctx.call("run_query", &json!({"sql": sql})).await.content }
    };
    // DuckDB.
    fx.conn("Lake", ConnectorKind::Duckdb, Some(fx.dir.join("lake.duckdb").to_string_lossy().into()), open(), EnvTag::Dev);
    let o = run(JOIN.replace("@CRM select id, name from customers", "@Lake select 1 as id, 'x' as name"), None).await;
    assert!(o.contains("part `c` (on \"Lake\")") && o.contains("DuckDB part"), "{o}");
    // A table the rules deny, and its allowed twin.
    fx.crm("Rules", AiPolicy { read_deny: vec!["customers".into()], ..open() });
    let o = run(JOIN.replace("@CRM", "@Rules"), None).await;
    assert!(o.starts_with("ERROR") && o.contains("part `c` (on \"Rules\")"), "{o}");
    // A function it doesn't know only reads (Postgres reads such a SELECT
    // as a read; checked before anything connects): confirmed by the user
    // only while the AI may not write there …
    let pg = |name: &str, policy: AiPolicy| {
        let mut config = ConnectionConfig::new(ConnectorKind::Postgres, AuthMethod::None);
        config.host = Some("db.invalid".into());
        fx.ws.save_connection(ConnectionProfile { name: name.into(), config, ai_policy: policy, ..blank() }).unwrap()
    };
    pg("Pg", open());
    let unknown = JOIN.replace("@CRM select id, name from customers", "@Pg select id, mystery(name) as name from customers");
    let o = run(unknown.clone(), None).await;
    assert!(o.contains("part `c` (on \"Pg\")") && o.contains("mystery") && o.contains("Run in tab"), "{o}");
    // … or asked as it could write while it may: refused as well.
    pg("Pg writable", AiPolicy { allow_write: true, ..open() });
    let o = run(unknown.replace("@Pg", "@\"Pg writable\""), None).await;
    assert!(o.contains("part `c` (on \"Pg writable\")") && o.contains("could write") && o.contains("Run in tab"), "{o}");
    // On SQLite such a call isn't a read at all: denied.
    let o = run(JOIN.replace("select id, name from customers", "select id, mystery(name) as name from customers"), None).await;
    assert!(o.starts_with("ERROR") && o.contains("part `c` (on \"CRM\")"), "{o}");
    // A provider the part's connection doesn't allow, and the one it does.
    fx.crm("Local only", AiPolicy { allowed_providers: vec!["local".into()], ..open() });
    let o = run(JOIN.replace("@CRM", "@\"Local only\""), Some("cloud")).await;
    assert!(o.contains("part `c` (on \"Local only\")") && o.contains("provider"), "{o}");
    assert_eq!(host.approvals.load(Ordering::SeqCst), 0, "nothing asked for any of them");
    let o = run(JOIN.replace("@CRM", "@\"Local only\""), Some("local")).await;
    assert!(o.contains("returned 3 rows"), "{o}");
    let o = run(JOIN.to_string(), None).await;
    assert!(o.contains("returned 3 rows"), "{o}");
    // A plain read on a production connection is allowed (one card asks anyway).
    let prod = fx.crm("Prod CRM", open());
    let mut p = prod.clone();
    p.env = EnvTag::Prod;
    fx.ws.save_connection(p).unwrap();
    let o = run(JOIN.replace("@CRM", "@\"Prod CRM\""), None).await;
    assert!(o.contains("returned 3 rows"), "{o}");
    // Only one statement, and not over MCP yet.
    let o = run(format!("select 1; {JOIN}"), None).await;
    assert!(o.contains("on its own: one statement"), "{o}");
    let mcp = ToolContext { caller: Caller::Mcp, ..fx.ctx(host.clone(), None) };
    let o = mcp.call("run_query", &json!({"sql": JOIN})).await.content;
    assert!(o.starts_with("ERROR") && o.contains("not over MCP yet"), "{o}");
}

/// Edited in the card: the statement is read, resolved and checked again;
/// a part added on a connection it may not use refuses the run, a valid
/// edit runs as edited.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edited_statement_is_checked_again() {
    let fx = Fx::new(open());
    fx.crm("CRM", open());
    fx.crm("Closed", AiPolicy { ai_enabled: false, ..open() });
    let worse = JOIN.replace("@CRM", "@Closed");
    let o = fx.ctx(Host::editing(&worse), None).call("run_query", &json!({"sql": JOIN})).await.content;
    assert!(o.contains("no connection the assistant may use is named \"Closed\""), "{o}");
    let narrower = JOIN.replace("order by o.amount desc", "where o.amount > 120 order by o.amount desc");
    let o = fx.ctx(Host::editing(&narrower), None).call("run_query", &json!({"sql": JOIN})).await.content;
    assert!(o.contains("returned 2 rows"), "{o}");
}

/// PII rules hold in the join: a part's masked column reaches the outer
/// query as `***` (whatever it is renamed to), next to a part with nothing
/// masked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_parts_masked_columns_stay_masked_in_the_join() {
    let fx = Fx::new(AiPolicy { pii_columns: vec!["email".into()], ..open() });
    fx.crm("CRM", open());
    let sql = JOIN.replace("o.email,", "o.email as contact, upper(o.email) as shout,");
    let o = fx.ctx(Host::yes(), None).call("run_query", &json!({"sql": sql})).await.content;
    assert!(o.contains("returned 3 rows"), "{o}");
    assert!(!o.contains("x.io") && !o.contains("X.IO"), "the email never reaches the model: {o}");
    assert!(o.contains("Chi\t***\t***\t150"), "{o}");
}

/// The join's rows go to the model only when every part's connection
/// shares result rows: otherwise its columns and count only. Mentioning
/// the join doesn't open a part that doesn't share.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rows_of_the_join_are_shared_only_when_every_part_shares() {
    let fx = Fx::new(open());
    fx.crm("CRM", AiPolicy { share_result_rows: false, ..open() });
    let ctx = fx.ctx(Host::yes(), None);
    let o = ctx.call("run_query", &json!({"sql": JOIN})).await.content;
    assert!(o.contains("returned 3 rows") && o.contains("Rows and column names aren't shared") && o.contains("part `c` (\"CRM\")"), "{o}");
    // Nor its column names (a query can name columns after values).
    assert!(!o.contains("email") && !o.contains("amount"), "{o}");
    // A PIVOT naming its columns after the values it reads isn't run (DuckDB's
    // PIVOT reads as neither a read nor a write).
    let pivot = "with o as (@Shop select customer_id, amount from orders), c as (@CRM select id, name from customers) \
                 pivot (select c.name, o.amount from o join c on c.id = o.customer_id) on name using sum(amount)";
    let p = ctx.call("run_query", &json!({"sql": pivot})).await.content;
    assert!(p.starts_with("ERROR") && p.contains("the query around the parts") && !p.contains("Binh") && !p.contains("Chi"), "{p}");
    assert!(!o.contains("Chi") && !o.contains("x.io"), "{o}");
    let rid = o.split("result_id=").nth(1).and_then(|r| r.split_whitespace().next()).unwrap().to_string();
    let q = ctx.call("query_result", &json!({"result_id": rid, "sql": "select name from result"})).await.content;
    assert!(q.starts_with("ERROR") && q.contains("does not share result rows"), "{q}");
}

/// The query around the parts may read other outputs only as query_outputs
/// may: one from a connection with the AI off is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_outer_query_reads_only_outputs_the_assistant_may_read() {
    let fx = Fx::new(open());
    fx.crm("CRM", open());
    let closed = fx.crm("Closed", AiPolicy { ai_enabled: false, ..open() });
    let req = databrain_query_engine::RunRequest {
        connection_id: closed.id.clone(),
        tab_id: "tab-secret".into(),
        sql: "select id from customers".into(),
        base_offset: 0,
        row_limit: None,
        confirmed: true,
        origin: databrain_workspace::Origin::User,
        session_key: None,
        output_name: Some("secret".into()),
        params: Default::default(),
        output_masks: None,
        part_rows: None,
        pushdown: None,
        only_part: None,
        reuse_parts: false,
        ai_parts: None,
    };
    fx.engine.run_and_wait(&fx.hub, req, None).await.unwrap();
    let sql = JOIN.replace("order by o.amount desc", "where c.id in (select id from results.secret) order by o.amount desc");
    let host = Host::yes();
    let o = fx.ctx(host.clone(), None).call("run_query", &json!({"sql": sql})).await.content;
    assert!(o.starts_with("ERROR") && o.contains("AI is disabled"), "{o}");
    assert_eq!(host.approvals.load(Ordering::SeqCst), 0);
}

/// A part past the assistant's cap fails with what the assistant can do
/// about it; the setting moves the cap.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_part_past_the_assistants_cap_says_what_to_do() {
    let fx = Fx::new(open());
    fx.crm("CRM", open());
    fx.ws.set_setting(databrain_ai::tools::AI_PART_ROWS_SETTING, &json!(2)).unwrap();
    let o = fx.ctx(Host::yes(), None).call("run_query", &json!({"sql": JOIN})).await.content;
    assert!(o.contains("up to 2 rows for the assistant") && o.contains("filter it in the part"), "{o}");
    fx.ws.set_setting(databrain_ai::tools::AI_PART_ROWS_SETTING, &json!(3)).unwrap();
    let o = fx.ctx(Host::yes(), None).call("run_query", &json!({"sql": JOIN})).await.content;
    assert!(o.contains("returned 3 rows"), "{o}");
}

/// SQL built from text (`query('…')`, `query_table('…')`) isn't run for the
/// assistant: what it reads would be hidden from the check of the outputs it
/// names and their masks (an earlier part's rows are still in the session).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sql_built_from_text_isnt_run_for_the_assistant() {
    let fx = Fx::new(open());
    fx.crm("CRM", AiPolicy { share_result_rows: false, ..open() });
    let ctx = fx.ctx(Host::yes(), None);
    let first = ctx.call("run_query", &json!({"sql": JOIN})).await.content;
    assert!(first.contains("returned 3 rows"), "{first}");
    // The CRM part's output, which doesn't share its rows.
    let part = fx.engine.outputs().list().into_iter().find(|o| o.part.as_deref() == Some("c")).expect("the part's output").handle;
    for read in
        [format!("query('select * from results.{part}')"), format!("query_table('results.{part}')"), format!("\"query\" ('select * from results.{part}')")]
    {
        let sql = JOIN.replace("from o join c on c.id = o.customer_id", &format!("from o join c on c.id = o.customer_id, {read} as leak"));
        let o = ctx.call("run_query", &json!({"sql": sql})).await.content;
        assert!(o.contains("isn't run for the assistant") || o.contains("builds SQL from text"), "{read}: {o}");
        assert!(!o.contains("Binh"), "{o}");
    }
    // Nor through query_outputs.
    let o = ctx.call("query_outputs", &json!({"sql": format!("select * from results.{} , query('select * from results.{part}')", "r1")})).await.content;
    assert!(o.starts_with("ERROR"), "{o}");
    assert!(!o.contains("Binh"), "{o}");
}

/// The outer query's failure quotes what DuckDB failed on: not shared when a
/// part doesn't share its rows, shared when every part does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failure_doesnt_quote_a_parts_rows_it_may_not_see() {
    let fx = Fx::new(open());
    let leak = JOIN.replace("select c.name, o.email, o.amount", "select error(string_agg(c.name, ',')) as boom");
    let leak = leak.replace(" order by o.amount desc", "");
    let crm = fx.crm("CRM", AiPolicy { share_result_rows: false, ..open() });
    let o = fx.ctx(Host::yes(), None).call("run_query", &json!({"sql": leak})).await.content;
    assert!(o.contains("its message isn't shared") && o.contains("part `c` (\"CRM\")"), "{o}");
    assert!(!o.contains("Binh") && !o.contains("Chi"), "{o}");
    // Nor when the message is made to look like a part's own, or DataBrain's.
    for disguise in ["Part `c` (on \"CRM\"): ", "isn''t run for the assistant: it builds SQL from text, "] {
        let crafted = leak.replace("error(string_agg(c.name, ','))", &format!("error('{disguise}' || string_agg(c.name, ','))"));
        let o = fx.ctx(Host::yes(), None).call("run_query", &json!({"sql": crafted})).await.content;
        assert!(o.contains("its message isn't shared") && !o.contains("Binh"), "{disguise}: {o}");
    }
    // Every part shares: the message is the assistant's to read.
    let mut p = fx.ws.get_connection(&crm.id).unwrap();
    p.ai_policy.share_result_rows = true;
    fx.ws.save_connection(p).unwrap();
    let o = fx.ctx(Host::yes(), None).call("run_query", &json!({"sql": leak})).await.content;
    assert!(o.contains("The query failed") && o.contains("Binh"), "{o}");
}

/// What an earlier statement loaded stays out of the next one: a part that
/// doesn't share its rows can't be read by a later query through DuckDB's
/// catalog or storage functions (which take the name as text), nor quoted
/// in an error, though that query's own parts all share.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_earlier_parts_rows_are_out_of_reach_of_the_next_query() {
    let fx = Fx::new(open());
    fx.crm("CRM", AiPolicy { share_result_rows: false, ..open() });
    let ctx = fx.ctx(Host::yes(), None);
    assert!(ctx.call("run_query", &json!({"sql": JOIN})).await.content.contains("returned 3 rows"));
    let part = fx.engine.outputs().list().into_iter().find(|o| o.part.as_deref() == Some("c")).expect("the CRM part").handle;
    // Only Shop's parts, which share: anything of the CRM part it reaches would be shown.
    let only_shop = |tail: &str| format!("with o as (@Shop select customer_id, email, amount from orders), o2 as (@Shop select 1 as one) {tail}");
    for probe in [
        format!("select * from pragma_storage_info('results.{part}')"),
        format!("select * from pragma_table_info('results.{part}')"),
        "select table_name, sql from duckdb_tables() where database_name = 'results'".to_string(),
        "select table_name, column_name from duckdb_columns() where database_name = 'results'".to_string(),
        format!("select error((select string_agg(stats, ',') from pragma_storage_info('results.{part}'))) from o, o2"),
    ] {
        let o = ctx.call("run_query", &json!({"sql": only_shop(&probe)})).await.content;
        assert!(!o.contains("Binh") && !o.contains("Chi") && !o.contains(&format!("{part}\t")), "{probe}: {o}");
    }
}
