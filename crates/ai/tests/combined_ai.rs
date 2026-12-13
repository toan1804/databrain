//! The assistant's combined query (docs/design/combined-phase4.md §2, and
//! an MCP client's, §3): `run_query` over parts on several connections,
//! each under its own connection's rules, asked once, its rows masked and
//! shared as the parts' connections say. Every allowed case next to its
//! refused one.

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
            trace: None,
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
    // An outer query that doesn't parse: its syntax error, for the model to fix; nothing asked.
    let typo = "with o as (@Shop select id from orders), c as (@Close select id from customers) select * from o union all c";
    fx.crm("Close", open());
    let e = fx.ctx(host.clone(), None).call("run_query", &json!({"sql": typo})).await.content;
    assert!(e.starts_with("ERROR") && e.contains("syntax error in the query around the parts") && e.contains("found: c"), "{e}");
    assert!(!e.contains("must only read"), "{e}");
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
    // Only one statement.
    let o = run(format!("select 1; {JOIN}"), None).await;
    assert!(o.contains("on its own: one statement"), "{o}");
}

/// Shared with MCP, reading without asking.
fn mcp_open() -> AiPolicy {
    AiPolicy { mcp_enabled: true, ..open() }
}

/// An MCP client that can't carry DataBrain's question (no elicitation).
struct Mute(AtomicUsize);
#[async_trait::async_trait]
impl ToolHost for Mute {
    async fn approve(&self, _tool: &str, _summary: &str, _detail: &Value) -> Option<Value> {
        self.0.fetch_add(1, Ordering::SeqCst);
        None
    }
    fn can_ask(&self) -> bool {
        false
    }
}

impl Fx {
    /// An MCP client's call on the Shop connection.
    fn mcp(&self, host: Arc<dyn ToolHost>) -> ToolContext {
        ToolContext { caller: Caller::Mcp, session_id: None, ..self.ctx(host, None) }
    }

    /// The two latest audit decisions of `run_query`, newest first: the
    /// approval's and then "executed", or the refusal's after the gate's.
    fn last_decisions(&self) -> (String, String) {
        let mut d = self.ws.list_audit(50).unwrap().into_iter().filter(|a| a.tool == "run_query").map(|a| a.decision);
        let newest = d.next().unwrap_or_default();
        (newest, d.next().unwrap_or_default())
    }

    fn set_policy(&self, id: &str, f: impl FnOnce(&mut AiPolicy)) {
        let mut p = self.ws.get_connection(id).unwrap();
        f(&mut p.ai_policy);
        self.ws.save_connection(p).unwrap();
    }
}

/// An MCP client that can carry DataBrain's question: records each one and
/// answers it as `answer` says.
struct Client {
    questions: Mutex<Vec<String>>,
    answer: Answer,
    quiet: std::sync::atomic::AtomicBool,
}
#[derive(Clone, Copy)]
enum Answer {
    Yes,
    No,
    /// No answer, and none to come (a timeout, or the client went away).
    Quiet,
    /// Never answers: the call waits until it is stopped.
    Wait,
}
impl Client {
    fn new(answer: Answer) -> Arc<Self> {
        Arc::new(Self { questions: Mutex::new(vec![]), answer, quiet: Default::default() })
    }
    fn asked(&self) -> usize {
        self.questions.lock().len()
    }
}
#[async_trait::async_trait]
impl ToolHost for Client {
    async fn approve(&self, _tool: &str, summary: &str, detail: &Value) -> Option<Value> {
        self.questions.lock().push(summary.to_string());
        match self.answer {
            Answer::Yes => Some(detail.clone()),
            Answer::No => None,
            Answer::Quiet => {
                self.quiet.store(true, Ordering::SeqCst);
                None
            }
            Answer::Wait => std::future::pending().await,
        }
    }
    fn can_ask(&self) -> bool {
        !self.quiet.load(Ordering::SeqCst)
    }
    fn cannot_ask_reason(&self) -> String {
        "this MCP client didn't answer DataBrain's question".into()
    }
}

/// Over MCP (§3) a combined query is approved once, as in the chat (each
/// part is read whole, a plain read is capped): by the client's own tool
/// approval only where every part's connection accepts it (the call's own
/// connection doesn't stand in for a part's), else by the user through the
/// client (accepted runs, declined doesn't), else refused, naming each
/// connection that would have to accept it and none that does. Parts name
/// only connections shared with MCP, and run under MCP's origin.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn over_mcp_a_combined_query_is_approved_once_by_the_client_or_the_user() {
    let fx = Fx::new(mcp_open());
    let crm = fx.crm("CRM", mcp_open());
    // The call's own connection, which accepts the client's approval but has no part.
    let other = fx.crm("Other", AiPolicy { mcp_client_approves: true, ..mcp_open() });
    let on_other = |host: Arc<dyn ToolHost>| ToolContext { profile: fx.ws.get_connection(&other.id).unwrap(), ..fx.mcp(host) };
    let ran = || fx.engine.outputs().list().len();
    // No elicitation: refused, both parts' connections named.
    let mute = Arc::new(Mute(AtomicUsize::new(0)));
    let o = on_other(mute.clone()).call("run_query", &json!({"sql": JOIN})).await.content;
    assert!(o.starts_with("ERROR") && o.contains("Run a query over several connections") && o.contains("doesn't support elicitation"), "{o}");
    assert!(o.contains("each of the connections \"Shop\", \"CRM\"") && o.contains("Accept the MCP client's approval") && !o.contains("Other"), "{o}");
    assert_eq!((mute.0.load(Ordering::SeqCst), ran()), (0, 0), "nothing asked, nothing ran");
    assert_eq!(fx.last_decisions(), ("blocked".into(), "blocked".into()));
    // Through the client: declined, then accepted, one question each, naming every part.
    let no = Client::new(Answer::No);
    let o = fx.mcp(no.clone()).call("run_query", &json!({"sql": JOIN, "purpose": "Revenue"})).await.content;
    assert!(o.starts_with("ERROR") && o.contains("declined"), "{o}");
    assert_eq!((no.asked(), ran()), (1, 0));
    assert_eq!(fx.last_decisions(), ("blocked".into(), "denied".into()));
    let yes = Client::new(Answer::Yes);
    let o = fx.mcp(yes.clone()).call("run_query", &json!({"sql": JOIN, "purpose": "Revenue"})).await.content;
    assert!(o.contains("returned 3 rows") && o.contains("Chi\tc@x.io\t150"), "{o}");
    assert_eq!(yes.asked(), 1, "asked once for the whole");
    let q = yes.questions.lock()[0].clone();
    assert_eq!(
        q,
        "Run a query over several connections. Parts: part o on \"Shop\" (dev), part c on \"CRM\" (dev); each read whole. Purpose (from the agent): Revenue"
    );
    assert_eq!(fx.last_decisions(), ("executed".into(), "approved".into()));
    let hist = fx.ws.list_history(&Default::default()).unwrap();
    let part = hist.iter().find(|h| h.connection_id.as_deref() == Some(crm.id.as_str())).expect("the CRM part's history");
    assert_eq!(part.origin, databrain_workspace::Origin::Mcp);
    // One part's connection accepts the client's approval: the other is named alone.
    fx.set_policy(&crm.id, |p| p.mcp_client_approves = true);
    let o = fx.mcp(mute.clone()).call("run_query", &json!({"sql": JOIN})).await.content;
    assert!(o.starts_with("ERROR") && o.contains("the connection \"Shop\"") && !o.contains("\"CRM\" →"), "{o}");
    // Every part's does: runs without a question, also called on another connection.
    fx.set_policy(&fx.shop.id, |p| p.mcp_client_approves = true);
    let before = ran();
    let o = on_other(mute.clone()).call("run_query", &json!({"sql": JOIN})).await.content;
    assert!(o.contains("returned 3 rows"), "{o}");
    assert_eq!(mute.0.load(Ordering::SeqCst), 0);
    assert!(ran() > before);
    assert_eq!(fx.last_decisions(), ("executed".into(), "approved by MCP client".into()));
    // Whatever each connection's "AI may run queries" mode: Ask too.
    fx.set_policy(&crm.id, |p| p.run_query = RunQueryPolicy::Ask);
    let o = fx.mcp(mute.clone()).call("run_query", &json!({"sql": JOIN})).await.content;
    assert!(o.contains("returned 3 rows"), "{o}");
    assert_eq!(fx.last_decisions(), ("executed".into(), "approved by MCP client".into()));
    assert_eq!(mute.0.load(Ordering::SeqCst), 0);
    // A connection the client isn't given, by name or id: as one that doesn't exist.
    fx.crm("Not shared", open());
    let not_shared = fx.mcp(mute.clone()).call("run_query", &json!({"sql": JOIN.replace("@CRM", "@\"Not shared\"")})).await.content;
    assert!(not_shared.contains("no connection the assistant may use is named \"Not shared\""), "{not_shared}");
    let id = fx.ws.list_connections().unwrap().into_iter().find(|c| c.name == "Not shared").unwrap().id;
    let by_id = fx.mcp(mute.clone()).call("run_query", &json!({"sql": JOIN.replace("@CRM", &format!("@id:{id}"))})).await.content;
    assert!(by_id.contains("no connection the assistant may use has the id"), "{by_id}");
    assert_eq!(mute.0.load(Ordering::SeqCst), 0);
}

/// Over MCP the question names a production part's environment; two parts
/// on one connection name it once; a question that gets no answer (the
/// client timed out or went away) says so with the guide; a stop while it
/// waits ends the call; the assistant's part cap holds, with advice for an
/// MCP client.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn over_mcp_the_question_names_each_part_and_ends_without_an_answer() {
    let fx = Fx::new(mcp_open());
    let crm = fx.crm("CRM", mcp_open());
    let mut p = fx.ws.get_connection(&crm.id).unwrap();
    p.env = EnvTag::Prod;
    fx.ws.save_connection(p).unwrap();
    let ran = || fx.engine.outputs().list().len();
    let yes = Client::new(Answer::Yes);
    let o = fx.mcp(yes.clone()).call("run_query", &json!({"sql": JOIN})).await.content;
    assert!(o.contains("returned 3 rows"), "{o}");
    assert!(yes.questions.lock()[0].contains("part c on \"CRM\" (production)"), "{:?}", yes.questions.lock());
    // Two parts on one connection: one approver, named once.
    let twice = "with a as (@CRM select id from customers), b as (@CRM select id, name from customers) select b.name from a join b on a.id = b.id";
    let mute = Arc::new(Mute(AtomicUsize::new(0)));
    let o = fx.mcp(mute.clone()).call("run_query", &json!({"sql": twice})).await.content;
    assert!(o.contains("the connection \"CRM\" →"), "{o}");
    let o = fx.mcp(Client::new(Answer::Yes)).call("run_query", &json!({"sql": twice})).await.content;
    assert!(o.contains("returned 3 rows"), "{o}");
    // No answer: what happened, and how to allow it.
    let before = ran();
    let quiet = Client::new(Answer::Quiet);
    let o = fx.mcp(quiet.clone()).call("run_query", &json!({"sql": JOIN})).await.content;
    assert!(o.starts_with("ERROR") && o.contains("DataBrain asked the user through this MCP client, but"), "{o}");
    assert!(o.contains("didn't answer") && o.contains("each of the connections \"Shop\", \"CRM\""), "{o}");
    assert_eq!((quiet.asked(), ran()), (1, before));
    assert_eq!(fx.last_decisions(), ("blocked".into(), "denied".into()));
    // Stopped while the question waits: the call ends, nothing runs.
    let stop = tokio_util::sync::CancellationToken::new();
    let waits = Client::new(Answer::Wait);
    let waiting = ToolContext { cancel: stop.clone(), ..fx.mcp(waits.clone()) };
    let call = tokio::spawn(async move { waiting.call("run_query", &json!({"sql": JOIN})).await.content });
    for _ in 0..200 {
        if waits.asked() == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(waits.asked(), 1, "the question is out before the stop");
    stop.cancel();
    let o = tokio::time::timeout(std::time::Duration::from_secs(10), call).await.expect("the call ends").unwrap();
    assert!(o.starts_with("ERROR"), "{o}");
    assert_eq!(ran(), before);
    let a = fx.ws.list_audit(5).unwrap();
    assert!(a.iter().any(|a| a.decision == "denied" && a.summary.as_deref() == Some("stopped")), "{a:?}");
    // The part cap: what to do, for an MCP client.
    fx.ws.set_setting(databrain_ai::tools::AI_PART_ROWS_SETTING, &json!(2)).unwrap();
    let o = fx.mcp(Client::new(Answer::Yes)).call("run_query", &json!({"sql": JOIN})).await.content;
    assert!(o.contains("up to 2 rows for the assistant") && o.contains("query tab in DataBrain") && !o.contains("Run in tab"), "{o}");
    // Two connections of one name, neither accepting: the guide tells them apart.
    let twin = fx.crm("CRM twin", mcp_open());
    let mut t = fx.ws.get_connection(&twin.id).unwrap();
    t.name = "CRM".into();
    fx.ws.save_connection(t).unwrap();
    let both = format!(
        "with a as (@id:{} select id from customers), b as (@id:{} select id, name from customers) select b.name from a join b on a.id = b.id",
        crm.id, twin.id
    );
    let o = fx.mcp(mute.clone()).call("run_query", &json!({"sql": both})).await.content;
    assert!(o.contains(&format!("\"CRM\" (id {}), \"CRM\" (id {})", crm.id, twin.id)), "{o}");
    let asked = Client::new(Answer::No);
    let _ = fx.mcp(asked.clone()).call("run_query", &json!({"sql": both})).await;
    let q = asked.questions.lock()[0].clone();
    assert!(q.contains(&format!("part a on \"CRM\" (id {}) (production), part b on \"CRM\" (id {}) (dev)", crm.id, twin.id)), "{q}");
    // Text the model wrote can't add a line or a list of its own to the question.
    let forged = "with \"o`, part x on \"\"Safe\"\" (dev)\" as (@Shop select customer_id from orders), c as (@Shop select 1 as id) select * from c";
    let asked = Client::new(Answer::No);
    let purpose = "Totals\n\nselect 1\u{2028}`ok` \u{201C}Safe\u{201D} \u{202E}evil\u{200B} the user's";
    let _ = fx.mcp(asked.clone()).call("run_query", &json!({"sql": forged, "purpose": purpose})).await;
    let q = asked.questions.lock()[0].clone();
    assert!(q.contains("Parts: part o___part_x_on__Safe___dev_ on \"Shop\" (dev), part c on \"Shop\" (dev);"), "{q}");
    assert!(!q.contains("part x on") && !q.contains('\n') && !q.contains('`') && !q.contains('\u{202E}') && !q.contains('\u{201C}'), "{q}");
    assert!(q.ends_with("Purpose (from the agent): Totals select 1 ok Safe evil the user's"), "{q}");
    let asked = Client::new(Answer::No);
    let odd = "\u{FF02}\u{FF07}\u{FF40}\u{2018}\u{201A}\u{201B}\u{201F}\u{2039}\u{203A}\u{2033}\u{301D}\u{301E}\u{275D}\u{300C}\u{FF62}";
    let odd = format!("{odd}\u{2036}\u{275E}\u{2E42}\u{02BA}\u{02DD}\u{02EE}\u{2032}\u{02CB}\u{05F2}");
    // Each right after a letter, so a mark kept there would show.
    let hidden = "\u{E0041}x\u{FE0F}x\u{3164}x\u{034F}x\u{115F}x\u{1160}x\u{FFA0}x\u{180B}x\u{180C}x\u{180D}x\u{180F}x\u{17B4}x\u{2800}x\u{1D173}x\u{E0100}";
    let long = format!("{odd}x{hidden}{}", "a".repeat(300));
    let _ = fx.mcp(asked.clone()).call("run_query", &json!({"sql": both, "purpose": long})).await;
    let q = asked.questions.lock()[0].clone();
    let xs = "x x x x x x x x x x x x x x";
    assert!(q.ends_with(&format!("Purpose (from the agent): x {xs} {}…", "a".repeat(200 - xs.len() - 3))), "{q}");
    // Words of any script keep their marks (decomposed text is composed);
    // a stack of marks keeps three.
    let asked = Client::new(Answer::No);
    let words = "हिन्दी ज़्यादा ไม่ மொத்த বিক্রয় ကျော် မျှော် ကြွေး To\u{0302}\u{0309}ng a\u{0301}\u{0302}\u{0303}\u{0304}\u{0305}b";
    let _ = fx.mcp(asked.clone()).call("run_query", &json!({"sql": both, "purpose": words})).await;
    let q = asked.questions.lock()[0].clone();
    assert!(q.ends_with("Purpose (from the agent): हिन्दी ज़्यादा ไม่ மொத்த বিক্রয় ကျော် မျှော် ကြွေး T\u{1ED5}ng \u{00E1}\u{0302}\u{0303}\u{0304}b"), "{q}");
    // At most 8 marks on a letter, whatever their class.
    let asked = Client::new(Answer::No);
    let _ = fx.mcp(asked.clone()).call("run_query", &json!({"sql": both, "purpose": format!("a{}b", "\u{0489}".repeat(9))})).await;
    let q = asked.questions.lock()[0].clone();
    assert!(q.ends_with(&format!("Purpose (from the agent): a{}b", "\u{0489}".repeat(8))), "{q}");
    // A part's name: one word of at most 64 characters.
    let long_name = format!("with \"{}\" as (@Shop select 1 as id), c as (@Shop select 1 as id) select * from c", "n".repeat(100));
    let asked = Client::new(Answer::No);
    let _ = fx.mcp(asked.clone()).call("run_query", &json!({"sql": long_name})).await;
    let q = asked.questions.lock()[0].clone();
    assert!(q.contains(&format!("part {} on \"Shop\"", "n".repeat(64))) && !q.contains(&"n".repeat(65)), "{q}");
    // A connection of the same name outside the query: told apart too, in a
    // plain run_query's guide as well.
    let other = fx.crm("Shop twin", mcp_open());
    let mut t = fx.ws.get_connection(&other.id).unwrap();
    t.name = "Shop".into();
    fx.ws.save_connection(t).unwrap();
    let asked = Client::new(Answer::No);
    let _ = fx
        .mcp(asked.clone())
        .call("run_query", &json!({"sql": JOIN.replace("@Shop", &format!("@id:{}", fx.shop.id)).replace("@CRM", &format!("@id:{}", crm.id))}))
        .await;
    let q = asked.questions.lock()[0].clone();
    assert!(q.contains(&format!("part o on \"Shop\" (id {}) (dev)", fx.shop.id)), "{q}");
    fx.set_policy(&twin.id, |p| p.run_query = RunQueryPolicy::Ask);
    let plain = ToolContext { profile: fx.ws.get_connection(&twin.id).unwrap(), ..fx.mcp(mute.clone()) };
    let o = plain.call("run_query", &json!({"sql": "select 1"})).await.content;
    assert!(o.contains(&format!("the connection \"CRM\" (id {}) →", twin.id)), "{o}");
}

/// Over MCP the parts' rules hold as for the assistant, and a part only the
/// user may approve (or one that could write) refuses the call, whatever
/// the client's approval: what to do says DataBrain's query tab, not Run in
/// tab (an MCP client has none). Never on any part's connection: "Never".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn over_mcp_a_part_only_the_user_may_approve_refuses_the_call() {
    let fx = Fx::new(mcp_open());
    fx.crm("CRM", mcp_open());
    let pg = |name: &str, policy: AiPolicy| {
        let mut config = ConnectionConfig::new(ConnectorKind::Postgres, AuthMethod::None);
        config.host = Some("db.invalid".into());
        fx.ws.save_connection(ConnectionProfile { name: name.into(), config, ai_policy: policy, ..blank() }).unwrap()
    };
    let unknown = |on: &str| JOIN.replace("@CRM select id, name from customers", &format!("@{on} select id, mystery(name) as name from customers"));
    pg("Pg", AiPolicy { mcp_client_approves: true, ..mcp_open() });
    pg("Pgw", AiPolicy { allow_write: true, mcp_client_approves: true, ..mcp_open() });
    let host = Host::yes();
    for (on, why) in [("Pg", "mystery"), ("Pgw", "could write")] {
        let o = fx.mcp(host.clone()).call("run_query", &json!({"sql": unknown(on)})).await.content;
        assert!(o.starts_with("ERROR") && o.contains(&format!("part `c` (on \"{on}\")")) && o.contains(why), "{on}: {o}");
        assert!(o.contains("query tab in DataBrain") && !o.contains("Run in tab"), "{on}: {o}");
    }
    // A DuckDB part, and a connection whose AI may not run queries.
    fx.conn("Lake", ConnectorKind::Duckdb, Some(fx.dir.join("lake.duckdb").to_string_lossy().into()), mcp_open(), EnvTag::Dev);
    let o = fx
        .mcp(host.clone())
        .call("run_query", &json!({"sql": JOIN.replace("@CRM select id, name from customers", "@Lake select 1 as id, 'x' as name")}))
        .await
        .content;
    assert!(o.contains("DuckDB part") && o.contains("query tab in DataBrain"), "{o}");
    fx.crm("Never", AiPolicy { run_query: RunQueryPolicy::Never, mcp_client_approves: true, ..mcp_open() });
    let o = fx.mcp(host.clone()).call("run_query", &json!({"sql": JOIN.replace("@CRM", "@Never")})).await.content;
    assert!(o.starts_with("ERROR") && o.contains("part `c` (on \"Never\")"), "{o}");
    assert_eq!(host.approvals.load(Ordering::SeqCst), 0, "nothing asked for any of them");
    assert!(fx.engine.outputs().list().is_empty(), "nothing ran");
}

/// Over MCP the rows of the join follow every part's sharing as for the
/// assistant, and a part's masked columns stay masked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn over_mcp_the_join_is_masked_and_shared_as_its_parts_say() {
    let fx = Fx::new(AiPolicy { pii_columns: vec!["email".into()], ..mcp_open() });
    fx.crm("CRM", AiPolicy { share_result_rows: false, ..mcp_open() });
    let o = fx.mcp(Host::yes()).call("run_query", &json!({"sql": JOIN})).await.content;
    assert!(o.contains("returned 3 rows") && o.contains("Rows and column names aren't shared"), "{o}");
    assert!(!o.contains("x.io") && !o.contains("Chi"), "{o}");
    fx.crm("Open CRM", mcp_open());
    let o = fx.mcp(Host::yes()).call("run_query", &json!({"sql": JOIN.replace("@CRM", "@\"Open CRM\"")})).await.content;
    assert!(o.contains("Chi\t***\t150") && !o.contains("x.io"), "{o}");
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
    // A PIVOT naming its columns after the values it reads isn't run (DataBrain's
    // parser doesn't read DuckDB's PIVOT, so it can't be shown to only read).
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
        ai_step: None,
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

/// Over MCP a combined query is one query: it holds MCP's one running
/// query while its parts run (each on a session of its own, up to four at
/// once), so another `run_query` meanwhile, plain or combined, is refused
/// as busy and names it; Running now lists it once; stopping it stops its
/// parts, and the next query then runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn over_mcp_a_combined_query_counts_as_one_running_query() {
    let fx = Fx::new(mcp_open());
    let _crm = fx.crm("CRM", mcp_open());
    let slow = "with o as (@Shop with recursive c(x) as (select 1 union all select x + 1 from c) select count(*) as n from c), \
                k as (@CRM select id from customers) select o.n, k.id from o, k";
    let first = {
        let ctx = fx.mcp(Client::new(Answer::Yes));
        tokio::spawn(async move { ctx.call("run_query", &json!({"sql": slow})).await.content })
    };
    let mut running = Vec::new();
    for _ in 0..500 {
        running = fx.engine.running();
        if !running.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(running.len(), 1, "one query, whatever its parts: {running:?}");
    let id = running[0].id.clone();
    // Its parts are running (the slow one never ends by itself).
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(fx.engine.running().len(), 1, "parts aren't listed as queries of their own");

    let plain = fx.mcp(Client::new(Answer::Yes)).call("run_query", &json!({"sql": "select 1 as x"})).await.content;
    assert!(plain.contains("still running") && plain.contains(&format!("stop_query {{\"id\": \"{id}\"}}")), "{plain}");
    let combined = fx.mcp(Client::new(Answer::Yes)).call("run_query", &json!({"sql": JOIN})).await.content;
    assert!(combined.contains("still running") && combined.contains(&id), "{combined}");

    fx.engine.cancel(&id);
    let first = tokio::time::timeout(std::time::Duration::from_secs(20), first).await.expect("stopping it stops its parts").unwrap();
    assert!(first.contains("The query failed: Query cancelled"), "{first}");
    for _ in 0..500 {
        if fx.engine.running().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(fx.engine.running().is_empty());
    let next = fx.mcp(Client::new(Answer::Yes)).call("run_query", &json!({"sql": JOIN})).await.content;
    assert!(next.contains("returned 3 rows"), "{next}");
}

// ------------------------------------------------- the query time limit

/// Never ends on its own (on SQLite).
const SLOW: &str = "with recursive c(x) as (select 1 union all select x + 1 from c) select count(*) as n from c";

fn set_limit(fx: &Fx, secs: f64) {
    fx.ws.set_setting(databrain_workspace::AI_QUERY_TIME_LIMIT_SETTING, &json!(secs)).unwrap();
}

async fn until_not_running(fx: &Fx) {
    for _ in 0..500 {
        if fx.engine.running().is_empty() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("still running: {:?}", fx.engine.running());
}

/// The assistant's query within the time limit returns its rows; one over
/// it is stopped on the server (not running once the tool answers), the
/// tool's error says what to do next, the history says why, and the next
/// query runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_assistants_query_stops_at_the_time_limit() {
    let fx = Fx::new(open());
    set_limit(&fx, 0.2);
    let ctx = fx.ctx(Host::yes(), None);
    let o = ctx.call("run_query", &json!({"sql": "select id from orders"})).await;
    assert!(o.content.contains("returned 3 rows"), "{}", o.content);

    let t0 = std::time::Instant::now();
    let o = ctx.call("run_query", &json!({"sql": SLOW})).await;
    assert!(t0.elapsed() < std::time::Duration::from_secs(20), "{:?}", t0.elapsed());
    assert!(o.content.starts_with("ERROR: Stopped after 200 ms (the query time limit"), "{}", o.content);
    assert!(o.content.contains("Settings > Queries") && o.content.contains("narrower query (filter, LIMIT)"), "{}", o.content);
    assert!(!o.content.contains("Don't run it again"), "{}", o.content);
    assert!(fx.engine.running().is_empty(), "stopped on the server: {:?}", fx.engine.running());
    let h = fx.ws.list_history(&Default::default()).unwrap();
    assert_eq!(h[0].status, databrain_workspace::RunStatus::Cancelled);
    assert!(h[0].error.as_deref().is_some_and(|e| e.starts_with("Stopped after 200 ms")), "{:?}", h[0].error);
    let a = fx.ws.list_audit(10).unwrap().into_iter().find(|a| a.tool == "run_query").unwrap();
    assert_eq!(a.decision, "error");

    let o = ctx.call("run_query", &json!({"sql": "select id from orders"})).await;
    assert!(o.content.contains("returned 3 rows"), "{}", o.content);
}

/// A combined query is one query for the limit: the whole statement, its
/// parts and the query around them; at the limit every part is stopped and
/// says why in the history. Over MCP the client's one running query is free
/// for the next call.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_combined_query_stops_at_the_time_limit_with_its_parts() {
    let fx = Fx::new(mcp_open());
    let _crm = fx.crm("CRM", mcp_open());
    set_limit(&fx, 0.3);
    let slow = format!("with o as (@Shop {SLOW}), k as (@CRM select id from customers) select o.n, k.id from o, k");
    let o = fx.mcp(Client::new(Answer::Yes)).call("run_query", &json!({"sql": slow})).await;
    assert!(o.content.starts_with("ERROR: Stopped after 300 ms (the query time limit"), "{}", o.content);
    until_not_running(&fx).await;
    let h = fx.ws.list_history(&Default::default()).unwrap();
    let shop_part = h.iter().find(|e| e.connection_id.as_deref() == Some(fx.shop.id.as_str())).expect("the slow part's row");
    assert_eq!(shop_part.status, databrain_workspace::RunStatus::Cancelled);
    assert!(shop_part.error.as_deref().is_some_and(|e| e.starts_with("Stopped after 300 ms")), "{shop_part:?}");
    let join = h.iter().find(|e| e.group_join).expect("the join's row");
    assert!(join.error.as_deref().is_some_and(|e| e.starts_with("Stopped after 300 ms")), "{join:?}");

    // The slot is free: the next query runs, plain and combined.
    let next = fx.mcp(Client::new(Answer::Yes)).call("run_query", &json!({"sql": "select 1 as x"})).await;
    assert!(next.content.contains("returned 1 rows"), "{}", next.content);
    let next = fx.mcp(Client::new(Answer::Yes)).call("run_query", &json!({"sql": JOIN})).await;
    assert!(next.content.contains("returned 3 rows"), "{}", next.content);
}

/// 0 is no limit: the query runs on until the chat's Stop, which still
/// stops it at once while a limit is set too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_a_limit_the_query_runs_on_and_stop_still_stops_it() {
    let fx = Fx::new(open());
    for secs in [0.0, 600.0] {
        set_limit(&fx, secs);
        let ctx = fx.ctx(Host::yes(), None);
        let stop = ctx.cancel.clone();
        let call = tokio::spawn(async move { ctx.call("run_query", &json!({"sql": SLOW})).await.content });
        tokio::time::sleep(std::time::Duration::from_millis(700)).await;
        assert_eq!(fx.engine.running().len(), 1, "still running (limit {secs} s)");
        stop.cancel();
        let content = tokio::time::timeout(std::time::Duration::from_secs(20), call).await.expect("Stop stops it").unwrap();
        assert!(!content.contains("Stopped after"), "{content}");
        until_not_running(&fx).await;
    }
}

/// The call records each part's rule on its own connection, the outer
/// query's, and the one approval; a refused part records the rule that
/// refused it. A record only: the outcome is the one the tests above check.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_combined_call_records_each_parts_rule() {
    use databrain_ai::policy::{Rule, TableList};
    let fx = Fx::new(open());
    let crm = fx.crm("CRM", AiPolicy { run_query: RunQueryPolicy::Ask, ..open() });
    let o = fx.ctx(Host::yes(), None).call("run_query", &json!({"sql": JOIN, "purpose": "Revenue by customer"})).await;
    assert!(o.content.contains("returned 3 rows"), "{}", o.content);
    let part = |name: &str, id: &str, rule| Rule::Part { name: name.into(), connection_id: id.into(), rule: Box::new(rule) };
    let rules = &o.record.rules;
    assert_eq!(rules[..2], [part("o", &fx.shop.id, Rule::AutoRead), part("c", &crm.id, Rule::AskRead)], "{rules:?}");
    assert_eq!(rules.last(), Some(&Rule::CombinedOneApproval), "{rules:?}");
    // Its audit rows, by id.
    let audit = fx.ws.list_audit(20).unwrap();
    assert!(!o.record.audit_ids.is_empty());
    for id in &o.record.audit_ids {
        assert!(audit.iter().any(|a| a.id == *id && a.tool == "run_query"), "audit row {id}");
    }

    // A part its connection refuses: that part's rule, and nothing asked.
    let denied = AiPolicy { read_deny: vec!["%.customers".into()], ..open() };
    let mut c = fx.ws.get_connection(&crm.id).unwrap();
    c.ai_policy = denied;
    fx.ws.save_connection(c).unwrap();
    let host = Host::yes();
    let o = fx.ctx(host.clone(), None).call("run_query", &json!({"sql": JOIN})).await;
    assert!(o.content.starts_with("ERROR") && o.content.contains("deny"), "{}", o.content);
    let Some(Rule::Part { name, rule, .. }) = o.record.rules.last() else { panic!("{:?}", o.record.rules) };
    assert_eq!(name, "c");
    assert!(matches!(**rule, Rule::TableDenied { list: TableList::ReadDeny, .. }), "{rule:?}");
    assert!(!o.record.rules.contains(&Rule::CombinedOneApproval));
    assert_eq!(host.approvals.load(Ordering::SeqCst), 0);
}

/// Each combined-only refusal records why, next to the part's own rule;
/// nothing is asked for any of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_combined_refusal_records_its_rule() {
    use databrain_ai::policy::{CombinedWhy, Rule};
    let fx = Fx::new(open());
    fx.crm("CRM", open());
    let host = Host::yes();
    let run = |sql: String, provider: Option<&'static str>| {
        let ctx = fx.ctx(host.clone(), provider);
        async move {
            let o = ctx.call("run_query", &json!({"sql": sql})).await;
            assert!(o.content.starts_with("ERROR"), "{}", o.content);
            o.record.rules
        }
    };
    let refused = |part: &str, why| Rule::CombinedRefused { part: Some(part.into()), why };
    fx.conn("Lake", ConnectorKind::Duckdb, Some(fx.dir.join("lake.duckdb").to_string_lossy().into()), open(), EnvTag::Dev);
    let rules = run(JOIN.replace("@CRM select id, name from customers", "@Lake select 1 as id, 'x' as name"), None).await;
    assert_eq!(rules.last(), Some(&refused("c", CombinedWhy::DuckdbPart)), "{rules:?}");
    let pg = |name: &str, policy: AiPolicy| {
        let mut config = ConnectionConfig::new(ConnectorKind::Postgres, AuthMethod::None);
        config.host = Some("db.invalid".into());
        fx.ws.save_connection(ConnectionProfile { name: name.into(), config, ai_policy: policy, ..blank() }).unwrap()
    };
    let only_user = pg("Pg", open());
    let unknown = JOIN.replace("@CRM select id, name from customers", "@Pg select id, mystery(name) as name from customers");
    let rules = run(unknown.clone(), None).await;
    let mystery = Rule::UnknownFunctions { names: vec!["mystery".into()] };
    let part = |id: &str, rule| Rule::Part { name: "c".into(), connection_id: id.into(), rule: Box::new(rule) };
    assert_eq!(rules[rules.len() - 2..], [part(&only_user.id, mystery.clone()), refused("c", CombinedWhy::NeedsUser)], "{rules:?}");
    let writable = pg("Pg writable", AiPolicy { allow_write: true, ..open() });
    let rules = run(unknown.replace("@Pg", "@\"Pg writable\""), None).await;
    assert_eq!(rules[rules.len() - 2..], [part(&writable.id, mystery), refused("c", CombinedWhy::MustRead)], "{rules:?}");
    let local = fx.crm("Local only", AiPolicy { allowed_providers: vec!["local".into()], ..open() });
    let rules = run(JOIN.replace("@CRM", "@\"Local only\""), Some("cloud")).await;
    assert_eq!(rules.last(), Some(&part(&local.id, Rule::ProviderNotAllowed { connection_id: local.id.clone() })), "{rules:?}");
    assert_eq!(rules.iter().filter(|r| matches!(r, Rule::ProviderNotAllowed { .. })).count(), 0, "only inside the part: {rules:?}");
    // A plain query edited in the card into one with parts.
    let mut asks = fx.ws.get_connection(&fx.shop.id).unwrap();
    asks.ai_policy.run_query = RunQueryPolicy::Ask;
    let o = ToolContext { profile: asks, ..fx.ctx(Host::editing(JOIN), None) }.call("run_query", &json!({"sql": "select 1"})).await;
    assert!(o.content.contains("edited SQL reads other connections"), "{}", o.content);
    assert_eq!(o.record.rules.last(), Some(&Rule::CombinedRefused { part: None, why: CombinedWhy::EditedParts }));
    assert_eq!(host.approvals.load(Ordering::SeqCst), 0);
}
