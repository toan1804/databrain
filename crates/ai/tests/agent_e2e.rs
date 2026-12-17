//! End-to-end agent test: a mock OpenAI-compatible server drives the agent
//! through search_schema → run_query → query_result → final answer against a
//! real SQLite database.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use databrain_ai::providers::ProviderConfig;
use databrain_ai::{Agent, AgentEvent, AgentRequest, AgentSink, Mode, ToolHost, UiContext};
use databrain_auth::{AuthMethod, MemoryStore, SecretRef, SecretStore};
use databrain_connector_core::{ConnectionConfig, ConnectorKind, ConnectorRegistry};
use databrain_query_engine::{EventHub, JobEvent, QueryEngine, RunRequest};
use databrain_result_store::ResultStore;
use databrain_workspace::{AiPolicy, AiProviderRecord, ConnectionProfile, EnvTag, HistoryQuery, Origin, RunQueryPolicy, Workspace};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct NullSink;
impl databrain_query_engine::EventSink for NullSink {
    fn emit(&self, _: JobEvent) {}
}

#[derive(Default)]
struct Events(Mutex<Vec<AgentEvent>>);
impl AgentSink for Events {
    fn emit(&self, e: AgentEvent) {
        self.0.lock().push(e);
    }
}

struct Host {
    approvals: AtomicUsize,
    approve: bool,
}
#[async_trait::async_trait]
impl ToolHost for Host {
    async fn approve(&self, _tool: &str, _summary: &str, detail: &Value) -> Option<Value> {
        self.approvals.fetch_add(1, Ordering::SeqCst);
        self.approve.then(|| detail.clone())
    }
}

fn sse(chunks: &[Value]) -> String {
    let mut s = String::new();
    for c in chunks {
        s.push_str(&format!("data: {c}\n\n"));
    }
    s.push_str("data: [DONE]\n\n");
    s
}

fn tool_call(id: &str, name: &str, args: Value) -> String {
    sse(&[
        json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": id, "function": {"name": name, "arguments": args.to_string()}}]}, "finish_reason": "tool_calls"}]}),
    ])
}

/// Mock server: responds based on how many tool results the request contains.
async fn mock_openai(requests: Arc<Mutex<Vec<Value>>>) -> u16 {
    mock_server(requests, |req| {
        let msgs = req["messages"].as_array().cloned().unwrap_or_default();
        let tool_results: Vec<&Value> = msgs.iter().filter(|m| m["role"] == "tool").collect();
        match tool_results.len() {
            0 => tool_call("c1", "search_schema", json!({"query": "orders revenue by country"})),
            1 => tool_call("c2", "run_query", json!({"sql": "select country, amount from orders", "purpose": "Get order amounts"})),
            2 => {
                let last = tool_results[1]["content"].as_str().unwrap_or("");
                let rid = last.split("result_id=").nth(1).and_then(|r| r.split_whitespace().next()).unwrap_or("").to_string();
                tool_call("c3", "query_result", json!({"result_id": rid, "sql": "select country, sum(amount) total from result group by 1 order by 2 desc"}))
            }
            _ => sse(&[
                json!({"choices": [{"delta": {"content": "Vietnam leads "}}]}),
                json!({"choices": [{"delta": {"content": "with 300."}, "finish_reason": "stop"}]}),
                json!({"choices": [], "usage": {"prompt_tokens": 100, "completion_tokens": 8}}),
            ]),
        }
    })
    .await
}

/// Mock OpenAI-compatible server: records each request body and answers
/// with the SSE body `respond` returns for it.
async fn mock_server(requests: Arc<Mutex<Vec<Value>>>, respond: impl Fn(&Value) -> String + Send + Sync + 'static) -> u16 {
    let respond = Arc::new(respond);
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let (requests, respond) = (requests.clone(), respond.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 8192];
                let body = loop {
                    let n = s.read(&mut tmp).await.unwrap();
                    buf.extend_from_slice(&tmp[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(h) = text.find("\r\n\r\n") {
                        let len: usize = text[..h]
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap()))
                            .unwrap_or(0);
                        if buf.len() >= h + 4 + len {
                            break String::from_utf8_lossy(&buf[h + 4..h + 4 + len]).to_string();
                        }
                    }
                    if n == 0 {
                        break String::new();
                    }
                };
                let req: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                requests.lock().push(req.clone());
                let out = respond(&req);
                // `HTTP-STATUS 400 {json}`: an error answer instead of a stream.
                let resp = if let Some(err) = out.strip_prefix("HTTP-STATUS 400 ") {
                    format!("HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{err}", err.len())
                } else {
                    // A request id and a rate limit, as OpenAI sends them (the trace reads them).
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nx-request-id: req-mock\r\nx-ratelimit-remaining-requests: 99\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                        out.len()
                    )
                };
                let _ = s.write_all(resp.as_bytes()).await;
            });
        }
    });
    port
}

struct Fixture {
    engine: Arc<QueryEngine>,
    hub: Arc<EventHub>,
    ws: Arc<Workspace>,
    secrets: Arc<dyn SecretStore>,
    conn: String,
    provider: String,
    _dir: tempdir_like::Dir,
}

mod tempdir_like {
    pub struct Dir(pub std::path::PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

async fn fixture(port: u16, policy: AiPolicy) -> Fixture {
    fixture_with(port, policy, |_| {}).await
}

/// [`fixture`], with `connectors` changing the registry (a connector in place of SQLite's).
async fn fixture_with(port: u16, policy: AiPolicy, connectors: impl FnOnce(&mut ConnectorRegistry)) -> Fixture {
    let dir = std::env::temp_dir().join(format!("databrain-ai-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("shop.db");
    {
        let c = rusqlite::Connection::open(&db).unwrap();
        c.execute_batch(
            "create table customers(id integer primary key, name text, email text);
             create table orders(id integer primary key, customer_id integer references customers(id), country text, amount real);
             insert into customers(id, name, email) values (1,'An','a@x.io'),(2,'Binh','b@x.io'),(3,'Chi','c@x.io');
             insert into orders(customer_id, country, amount) values (1,'Vietnam',100),(2,'Vietnam',200),(3,'Japan',150);",
        )
        .unwrap();
    }
    let mut reg = ConnectorRegistry::new();
    reg.register(Arc::new(databrain_connector_sqlite::SqliteConnector));
    connectors(&mut reg);
    let ws = Arc::new(Workspace::open_in_memory().unwrap());
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::default());
    let hub = EventHub::new(Arc::new(NullSink));
    let engine = QueryEngine::new(reg, ws.clone(), secrets.clone(), Arc::new(ResultStore::new()), hub.clone());
    let mut cfg = ConnectionConfig::new(ConnectorKind::Sqlite, AuthMethod::None);
    cfg.file_path = Some(db.to_string_lossy().into());
    let conn = ws
        .save_connection(ConnectionProfile {
            id: String::new(),
            name: "Shop".into(),
            config: cfg,
            color: None,
            env: EnvTag::Dev,
            folder_id: None,
            has_secret: false,
            ai_policy: policy,
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    let provider = ws
        .save_ai_provider(AiProviderRecord {
            id: String::new(),
            kind: "openai_compatible".into(),
            name: "Mock".into(),
            config: serde_json::to_value(ProviderConfig {
                base_url: Some(format!("http://127.0.0.1:{port}/v1")),
                default_model: Some("mock-1".into()),
                ..Default::default()
            })
            .unwrap(),
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    secrets.set(&SecretRef::for_ai_provider(&provider.id), &"sk-test".to_string().into()).unwrap();
    // Index knowledge.
    let r = databrain_ai::knowledge::index_connection(&engine, &conn.id, None, &|_, _, _| {}, &Default::default()).await.unwrap();
    assert_eq!(r.objects, 2);
    Fixture { engine, hub, ws, secrets, conn: conn.id, provider: provider.id, _dir: tempdir_like::Dir(dir) }
}

fn req(f: &Fixture) -> AgentRequest {
    AgentRequest {
        session_id: None,
        connection_id: f.conn.clone(),
        provider_id: Some(f.provider.clone()),
        model: None,
        message: "Which country has the most revenue?".into(),
        mode: Mode::Chat,
        context: UiContext::default(),
    }
}

#[tokio::test]
async fn agent_answers_with_tools_and_approval() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_openai(requests.clone()).await;
    let f = fixture(port, AiPolicy::default()).await;
    let agent = Agent { engine: f.engine.clone(), hub: f.hub.clone(), secrets: f.secrets.clone(), max_steps: 8 };
    let host = Arc::new(Host { approvals: AtomicUsize::new(0), approve: true });
    let events = Arc::new(Events::default());
    let text = agent.run(req(&f), "r1".into(), host.clone(), events.clone(), Default::default()).await.unwrap();
    assert_eq!(text, "Vietnam leads with 300.");
    assert_eq!(host.approvals.load(Ordering::SeqCst), 1, "run_query needs approval by default");

    let reqs = requests.lock().clone();
    assert_eq!(reqs.len(), 4);
    // Schema context was retrieved into the system prompt.
    let system = reqs[0]["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("main.orders") && system.contains("FK (customer_id) -> main.customers(id)"), "{system}");
    assert!(reqs[0]["tools"].as_array().unwrap().iter().any(|t| t["function"]["name"] == "run_query"));
    // Raw rows were NOT sent (share_result_rows=false) but aggregates were.
    let run_result = reqs[2]["messages"].as_array().unwrap().iter().rfind(|m| m["role"] == "tool").unwrap()["content"].as_str().unwrap().to_string();
    assert!(run_result.contains("returned 3 rows") && run_result.contains("Raw rows are not shared"), "{run_result}");
    assert!(!run_result.contains("Vietnam\t100"));
    let agg = reqs[3]["messages"].as_array().unwrap().iter().rfind(|m| m["role"] == "tool").unwrap()["content"].as_str().unwrap().to_string();
    assert!(agg.contains("Vietnam\t300"), "{agg}");
    assert_eq!(reqs[0]["model"], "mock-1");

    // History records the AI origin; conversation persisted; audit written.
    let h = f.ws.list_history(&HistoryQuery::default()).unwrap();
    assert!(h.iter().any(|e| e.origin == Origin::Ai));
    let sessions = f.ws.list_ai_sessions(Some(&f.conn), 10).unwrap();
    assert_eq!(sessions.len(), 1);
    assert!(f.ws.list_ai_messages(&sessions[0].id).unwrap().len() >= 8);
    assert!(f.ws.list_audit(20).unwrap().iter().any(|a| a.tool == "run_query" && a.decision == "approved"));
    let evs = events.0.lock();
    assert!(evs.iter().any(|e| matches!(e, AgentEvent::ToolFinished { tool, .. } if tool == "query_result")));
    assert!(matches!(evs.last(), Some(AgentEvent::Finished { .. })));
}

#[tokio::test]
async fn denied_approval_and_blocked_writes() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_openai(requests.clone()).await;
    let f = fixture(port, AiPolicy::default()).await;
    let host = Arc::new(Host { approvals: AtomicUsize::new(0), approve: false });
    let ctx = databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: f.ws.get_connection(&f.conn).unwrap(),
        session_id: Some("s".into()),
        caller: databrain_ai::Caller::Agent,
        host,
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    let o = ctx.call("run_query", &json!({"sql": "select 1"})).await;
    assert!(o.content.contains("declined"), "{}", o.content);
    let o = ctx.call("run_query", &json!({"sql": "delete from orders"})).await;
    assert!(o.content.starts_with("ERROR") && o.content.contains("not allowed"), "{}", o.content);
    // Nothing was deleted.
    let out = f
        .engine
        .run_and_wait(
            &f.hub,
            RunRequest {
                connection_id: f.conn.clone(),
                tab_id: "t".into(),
                sql: "select count(*) from orders".into(),
                base_offset: 0,
                row_limit: None,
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
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(out[0].result.as_ref().unwrap().total_rows, 1);
    // MCP with a client that can't show DataBrain's question: the client's
    // own tool approval isn't DataBrain's (clients auto-approve tools), so
    // what DataBrain would ask about is refused…
    struct NoElicitation;
    #[async_trait::async_trait]
    impl ToolHost for NoElicitation {
        fn can_ask(&self) -> bool {
            false
        }
        async fn approve(&self, _: &str, _: &str, _: &Value) -> Option<Value> {
            unreachable!("can_ask is false")
        }
    }
    let mcp = databrain_ai::ToolContext { caller: databrain_ai::Caller::Mcp, host: Arc::new(NoElicitation), ..ctx };
    let o = mcp.call("run_query", &json!({"sql": "select 1"})).await;
    assert!(o.content.starts_with("ERROR") && o.content.contains("elicitation"), "{}", o.content);
    // The refusal tells the agent what the user can change.
    assert!(o.content.contains("Edit connection") && o.content.contains("Accept the MCP client's approval"), "{}", o.content);
    assert!(f.ws.list_audit(50).unwrap().iter().any(|a| a.tool == "run_query" && a.decision == "blocked"));
    // …unless the connection accepts the client's approval.
    let mut trusting = f.ws.get_connection(&f.conn).unwrap();
    trusting.ai_policy.mcp_client_approves = true;
    let mcp = databrain_ai::ToolContext { profile: trusting.clone(), ..mcp };
    let o = mcp.call("run_query", &json!({"sql": "select 1"})).await;
    assert!(o.content.contains("returned 1 row"), "{}", o.content);
    // What the policy forbids is refused either way.
    let o = mcp.call("run_query", &json!({"sql": "delete from orders"})).await;
    assert!(o.content.starts_with("ERROR") && o.content.contains("not allowed"), "{}", o.content);
    assert!(f.ws.list_audit(50).unwrap().iter().any(|a| a.tool == "run_query" && a.decision == "approved by MCP client"));
    // A client that could ask isn't asked either: with "Ask me every time"
    // (not auto-read), the client's approval is enough.
    struct MustNotAsk;
    #[async_trait::async_trait]
    impl ToolHost for MustNotAsk {
        async fn approve(&self, _: &str, _: &str, _: &Value) -> Option<Value> {
            panic!("the connection accepts the client's approval: DataBrain doesn't ask")
        }
    }
    assert_eq!(trusting.ai_policy.run_query, RunQueryPolicy::Ask);
    let mcp = databrain_ai::ToolContext { host: Arc::new(MustNotAsk), ..mcp };
    let o = mcp.call("run_query", &json!({"sql": "select country from orders"})).await;
    assert!(o.content.contains("returned 3 rows"), "{}", o.content);
    // Jobs: only in DataBrain's assistant.
    for tool in ["create_job", "update_job", "run_job"] {
        let o = mcp.call(tool, &json!({"name": "x", "job": "x", "nodes": []})).await;
        assert!(o.content.starts_with("ERROR") && o.content.contains("only available in DataBrain's assistant"), "{tool}: {}", o.content);
    }
    // Auto-read policy runs without prompts.
    let mut p = f.ws.get_connection(&f.conn).unwrap();
    p.ai_policy.run_query = RunQueryPolicy::AutoRead;
    let auto = databrain_ai::ToolContext { profile: p, caller: databrain_ai::Caller::Mcp, ..mcp };
    let o = auto.call("run_query", &json!({"sql": "select country from orders"})).await;
    assert!(o.content.contains("returned 3 rows"), "{}", o.content);
    let o = auto.call("describe_table", &json!({"table": "orders"})).await;
    assert!(o.content.contains("customer_id") && !o.content.contains("Referenced by"));
    let o = auto.call("describe_table", &json!({"table": "customers"})).await;
    assert!(o.content.contains("Referenced by: main.orders"), "{}", o.content);
    // The explorer cache is cleared: the AI still has the table (kept), and
    // a describe that reaches the server makes it the cache's again.
    f.ws.meta_clear(&f.conn).unwrap();
    let kept = f.ws.ai_catalog(&f.conn).get("orders").unwrap().unwrap();
    assert!(f.ws.ai_catalog(&f.conn).missing_since(&kept.schema, &kept.name).unwrap().is_some());
    // Said wherever the AI is shown it: the table list and retrieval.
    let o = auto.call("list_tables", &json!({})).await;
    assert!(o.content.contains("main.orders (not seen on the server since"), "{}", o.content);
    let r = databrain_ai::knowledge::retrieve(&f.ws, &f.conn, "orders by country", 8, 12_000).unwrap();
    assert!(r.text.contains("Not seen on the server since"), "{}", r.text);
    assert!(databrain_ai::knowledge::kept_note(0).starts_with("Not seen on the server since 19"));
    let o = auto.call("describe_table", &json!({"table": "orders"})).await;
    assert!(o.content.contains("customer_id") && !o.content.contains("Not seen on the server"), "{}", o.content);
    assert!(f.ws.ai_catalog(&f.conn).missing_since(&kept.schema, &kept.name).unwrap().is_none());
}

#[tokio::test]
async fn mcp_server_lists_and_calls_tools() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_openai(requests).await;
    let f = fixture(port, AiPolicy { mcp_enabled: true, run_query: RunQueryPolicy::AutoRead, ..Default::default() }).await;
    let server = databrain_ai::mcp::McpServer::new(f.engine.clone(), f.hub.clone());
    let input = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "list_connections", "arguments": {}}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "run_query", "arguments": {"connection": "shop", "sql": "select count(*) n from orders"}}}),
        json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "run_query", "arguments": {"connection": "Shop", "sql": "drop table orders"}}}),
        json!({"jsonrpc": "2.0", "id": 6, "method": "nope"}),
        // Tools of the app's editor, called though not listed.
        json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "get_editor", "arguments": {"connection": "Shop"}}}),
        json!({"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {"name": "write_editor", "arguments": {"connection": "Shop", "sql": "drop table orders", "mode": "replace_all"}}}),
    ]
    .iter()
    .map(|v| v.to_string())
    .collect::<Vec<_>>()
    .join("\n");
    let mut out = Vec::new();
    server.serve(tokio::io::BufReader::new(input.as_bytes()), &mut out).await.unwrap();
    let mut resps: Vec<Value> = String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(resps.len(), 8, "notification gets no response");
    // Requests are handled concurrently: answers come as they finish, matched by id.
    resps.sort_by_key(|r| r["id"].as_i64());
    assert_eq!(resps[0]["result"]["serverInfo"]["name"], "databrain");
    let tools = resps[1]["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["name"] == "search_schema" && t["inputSchema"]["required"][0] == "connection"));
    assert!(!tools.iter().any(|t| t["name"] == "write_editor"));
    // Jobs are read over MCP but created, changed and run only in the app.
    assert!(tools.iter().any(|t| t["name"] == "list_jobs") && tools.iter().any(|t| t["name"] == "get_job"));
    for app_only in ["create_job", "update_job", "run_job"] {
        assert!(!tools.iter().any(|t| t["name"] == app_only), "{app_only} is not offered over MCP");
    }
    // Annotations: read tools can be auto-approved, run_query can't.
    let ann = |n: &str| tools.iter().find(|t| t["name"] == n).unwrap()["annotations"].clone();
    assert_eq!((ann("search_schema")["readOnlyHint"].clone(), ann("search_schema")["destructiveHint"].clone()), (json!(true), json!(false)));
    assert_eq!((ann("run_query")["readOnlyHint"].clone(), ann("run_query")["destructiveHint"].clone()), (json!(false), json!(true)));
    assert!(tools.iter().all(|t| t["annotations"]["openWorldHint"] == json!(false)), "every tool is annotated");
    assert!(resps[2]["result"]["content"][0]["text"].as_str().unwrap().contains("Shop"));
    assert!(resps[3]["result"]["content"][0]["text"].as_str().unwrap().contains("returned 1 rows"));
    assert_eq!(resps[4]["result"]["isError"], true);
    assert_eq!(resps[5]["error"]["code"], -32601);
    for r in &resps[6..8] {
        assert_eq!(r["result"]["isError"], true, "{r}");
        assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("not available over MCP"), "{r}");
    }
    assert!(f.ws.list_audit(20).unwrap().iter().any(|a| a.tool == "write_editor" && a.decision == "blocked"));
    // Each tool once.
    let mut names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    let listed = names.len();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), listed, "a tool listed twice: {names:?}");
    assert!(tools.iter().find(|t| t["name"] == "list_connections").unwrap()["inputSchema"]["required"].is_null(), "list_connections takes no connection");

    // Every tool the app's assistant has is handled, and over MCP each one is
    // listed or refused.
    let ctx = |caller: databrain_ai::Caller| databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: f.ws.get_connection(&f.conn).unwrap(),
        session_id: None,
        caller,
        host: Arc::new(Host { approvals: AtomicUsize::new(0), approve: false }),
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    let (app, mcp) = (ctx(databrain_ai::Caller::Agent), ctx(databrain_ai::Caller::Mcp));
    for t in databrain_ai::tools::specs(true) {
        let o = app.call(&t.name, &json!({})).await;
        assert!(!o.content.contains("unknown tool"), "{}: {}", t.name, o.content);
        if !names.contains(&t.name.as_str()) {
            let o = mcp.call(&t.name, &json!({"sql": "select 1", "name": "x", "job": "x"})).await;
            assert!(
                o.content.starts_with("ERROR")
                    && (o.content.contains("not available over MCP") || o.content.contains("only available in DataBrain's assistant")),
                "{}: {}",
                t.name,
                o.content
            );
        }
    }
    assert!(app.call("no_such_tool", &json!({})).await.content.contains("unknown tool"));
    // Server details is the user's alone (a click in the app): neither the
    // assistant nor an MCP client has a tool for it, listed or called.
    assert!(databrain_ai::tools::specs(true).iter().chain(databrain_ai::tools::specs(false).iter()).all(|t| !t.name.contains("server_details")));
    assert!(!names.contains(&"server_details"));
    for c in [&app, &mcp] {
        let o = c.call("server_details", &json!({"sql": "select 1", "session_id": "1"})).await;
        assert!(o.content.starts_with("ERROR") && o.content.contains("unknown tool"), "{}", o.content);
    }
}

// ------------------------------------------------------------------ MCP elicitation

/// A client that supports elicitation: DataBrain asks the user through it,
/// and only an explicit "approve" runs the query.
#[tokio::test]
async fn mcp_asks_the_user_through_elicitation() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_openai(requests).await;
    // run_query = Ask (the default): every query needs the user.
    let f = fixture(port, AiPolicy { mcp_enabled: true, ..Default::default() }).await;
    let server = Arc::new(databrain_ai::mcp::McpServer::new(f.engine.clone(), f.hub.clone()));
    let (client, server_io) = tokio::io::duplex(1 << 16);
    let (server_r, server_w) = tokio::io::split(server_io);
    let srv = server.clone();
    let serving = tokio::spawn(async move { srv.serve(BufReader::new(server_r), server_w).await });
    let (client_r, mut client_w) = tokio::io::split(client);
    let mut lines = BufReader::new(client_r).lines();
    async fn send(w: &mut (impl tokio::io::AsyncWrite + Unpin), v: Value) {
        w.write_all(format!("{v}\n").as_bytes()).await.unwrap();
    }
    send(&mut client_w, json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {"elicitation": {}}, "clientInfo": {"name": "t", "version": "1"}}})).await;
    let init: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(init["id"], 1);

    // Approved: the server asks, the user approves, the query runs.
    send(&mut client_w, json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "run_query", "arguments": {"connection": "shop", "sql": "select count(*) n from orders"}}})).await;
    let ask: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(ask["method"], "elicitation/create", "{ask}");
    let message = ask["params"]["message"].as_str().unwrap();
    assert!(message.contains("run_query") && message.contains("select count(*) n from orders"), "{message}");
    assert_eq!(ask["params"]["requestedSchema"]["required"][0], "approve");
    send(&mut client_w, json!({"jsonrpc": "2.0", "id": ask["id"], "result": {"action": "accept", "content": {"approve": true}}})).await;
    let done: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(done["id"], 2);
    assert_eq!(done["result"]["isError"], false, "{done}");
    assert!(done["result"]["content"][0]["text"].as_str().unwrap().contains("returned 1 row"));

    // Accepting the form without ticking "approve", or declining, doesn't run it.
    for answer in [json!({"action": "accept", "content": {"approve": false}}), json!({"action": "decline"})] {
        send(
            &mut client_w,
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "run_query", "arguments": {"connection": "shop", "sql": "select 1"}}}),
        )
        .await;
        let ask: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(ask["method"], "elicitation/create");
        send(&mut client_w, json!({"jsonrpc": "2.0", "id": ask["id"], "result": answer})).await;
        let done: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(done["result"]["isError"], true, "{done}");
        assert!(done["result"]["content"][0]["text"].as_str().unwrap().contains("declined"), "{done}");
    }

    // The client closes while DataBrain waits for the user: declined, and the server stops.
    send(
        &mut client_w,
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "run_query", "arguments": {"connection": "shop", "sql": "select 2"}}}),
    )
    .await;
    let ask: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(ask["method"], "elicitation/create");
    client_w.shutdown().await.unwrap();
    let done: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(done["result"]["isError"], true, "{done}");
    // Not the user's "no": nobody was left to answer.
    let said = done["result"]["content"][0]["text"].as_str().unwrap();
    assert!(said.contains("closed the connection") && !said.contains("declined"), "{said}");
    tokio::time::timeout(std::time::Duration::from_secs(10), serving).await.unwrap().unwrap().unwrap();
    let audit = f.ws.list_audit(50).unwrap();
    assert_eq!(audit.iter().filter(|a| a.tool == "run_query" && a.decision == "approved").count(), 1);
    assert_eq!(audit.iter().filter(|a| a.tool == "run_query" && a.decision == "denied").count(), 3);
    assert_eq!(audit.iter().filter(|a| a.tool == "run_query" && a.decision == "denied" && a.summary.as_deref() == Some("no answer")).count(), 1);
    assert!(!audit.iter().any(|a| a.decision == "executed" && a.args["sql"] == "select 2"), "nothing ran");
}

// ------------------------------------------------------------------ Kiro (fake kiro-cli)

fn fake_kiro() -> Option<String> {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-kiro-cli");
    (cfg!(unix) && std::process::Command::new("python3").arg("--version").output().is_ok()).then(|| p.to_string_lossy().into_owned())
}

#[tokio::test]
async fn kiro_provider_drives_databrain_tools_over_acp_and_mcp() {
    let Some(cli) = fake_kiro() else { return eprintln!("skipped: needs python3") };
    let f = fixture(1, AiPolicy::default()).await;
    let agents = f._dir.0.join("kiro-agents");
    let log = f._dir.0.join("fake-kiro.log");
    let rec =
        f.ws.save_ai_provider(AiProviderRecord {
            id: String::new(),
            kind: "kiro".into(),
            name: "Kiro".into(),
            config: serde_json::to_value(ProviderConfig {
                base_url: Some(cli),
                agents_dir: Some(agents.to_string_lossy().into()),
                cli_env: [("FAKE_KIRO_LOG".to_string(), log.to_string_lossy().into_owned())].into_iter().collect(),
                ..Default::default()
            })
            .unwrap(),
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    let agent = Agent { engine: f.engine.clone(), hub: f.hub.clone(), secrets: f.secrets.clone(), max_steps: 8 };
    let events = Arc::new(Events::default());
    let host = Arc::new(Host { approvals: AtomicUsize::new(0), approve: true });
    let mut r = req(&f);
    r.provider_id = Some(rec.id.clone());

    // No API key stored yet → clear auth error before anything runs.
    let e = agent.run(r.clone(), "run0".into(), host.clone(), events.clone(), Default::default()).await.unwrap_err();
    assert!(e.to_string().contains("API key"), "{e}");

    f.secrets.set(&SecretRef::for_ai_provider(&rec.id), &"ksk_test".to_string().into()).unwrap();
    let text = agent.run(r, "run1".into(), host, events.clone(), Default::default()).await.unwrap();
    let logged = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(text.contains("customers") && text.contains("orders"), "{text}\n{logged}");

    // What the fake Kiro observed.
    let lines: Vec<Value> = std::fs::read_to_string(&log).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let spawn = lines.iter().find(|l| l.get("argv").is_some()).unwrap();
    assert_eq!(spawn["argv"], json!(["acp", "--agent", "databrain-sql"]));
    assert_eq!(spawn["has_key"], json!(true));
    let facts = lines.iter().find(|l| l.get("tools").is_some()).unwrap();
    assert_eq!(facts["context_block"], json!(true));
    assert_eq!(facts["no_token"], json!(401));
    assert_eq!(facts["origin"], json!(403));
    assert_eq!(facts["perm_databrain"], json!("allow"));
    assert_eq!(facts["perm_shell"], json!("deny"));
    assert_eq!(facts["fs_refused"], json!(true));
    assert!(facts["tools"].as_array().unwrap().iter().any(|t| t == "run_query"));

    // Managed agent config restricts Kiro to DataBrain's tools.
    let agent_cfg: Value = serde_json::from_str(&std::fs::read_to_string(agents.join("databrain-sql.json")).unwrap()).unwrap();
    assert_eq!(agent_cfg["tools"], json!(["@databrain"]));

    // UI saw the DataBrain tool card and streamed text; the answer is persisted.
    let evs = events.0.lock().clone();
    assert!(evs.iter().any(|e| matches!(e, AgentEvent::ToolFinished { tool, .. } if tool == "list_tables")));
    assert!(evs.iter().any(|e| matches!(e, AgentEvent::TextDelta { .. })));
    let sid = evs
        .iter()
        .find_map(|e| match e {
            AgentEvent::Finished { session_id, .. } => Some(session_id.clone()),
            _ => None,
        })
        .unwrap();
    let msgs = f.ws.list_ai_messages(&sid).unwrap();
    assert_eq!(msgs.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(), vec!["user", "assistant"]);
    assert_eq!(f.ws.get_setting(&format!("kiro_session:{sid}")).unwrap(), Some(json!("kiro-sess-1")));
    // Kiro bills credits, not tokens: the turn's credits count in the provider's usage.
    assert_eq!(f.ws.ai_credit_total(&rec.id, 0).unwrap(), 0.25);
    assert_eq!(f.ws.ai_token_totals(&rec.id, 0).unwrap(), (0, 0));
    // Its trace: one model step for the whole turn (Kiro runs its own
    // steps), with its credits, and DataBrain's tool steps as for any provider.
    let t = &f.ws.ai_traces_of_session(&sid).unwrap()[0];
    assert_eq!((t.provider_kind.as_deref(), t.status.as_deref()), (Some("kiro"), Some("done")));
    let steps = f.ws.ai_trace_steps(&t.id, None, 200).unwrap();
    let model: Vec<_> = steps.iter().filter(|s| s.kind == "model").collect();
    assert_eq!(model.len(), 1, "{steps:?}");
    assert_eq!(model[0].data["credits"], json!(0.25));
    assert!(steps.iter().any(|s| s.kind == "tool" && s.tool.as_deref() == Some("list_tables") && s.duration_ms.is_some()), "{steps:?}");
    // Kiro's own tool: its step with lengths and status only, never what it read or printed.
    let own = steps.iter().find(|s| s.kind == "agent_tool").expect("Kiro's own tool");
    assert_eq!((own.tool.as_deref(), own.data["status"].as_str()), (Some("Reading notes.txt"), Some("completed")));
    assert!(own.data["input_chars"].as_u64().is_some() && own.data["output_chars"].as_u64().is_some(), "{own:?}");
    let all = serde_json::to_string(&steps).unwrap();
    assert!(!all.contains("kiro-own-secret") && !all.contains("row value 42"), "{all}");

    // Models come from the ACP session.
    let (p, _, _) = databrain_ai::provider_for(&rec, f.secrets.clone()).unwrap();
    let models: Vec<String> = p.list_models().await.unwrap().into_iter().map(|m| m.id).collect();
    assert_eq!(models, vec!["auto", "claude-sonnet-4.5"]);
}

/// Test data can use Kiro: one plain prompt per call, with no tools offered,
/// and the answer read like a model's. Kiro may pick its own model.
#[tokio::test]
async fn kiro_writes_test_data_without_tools() {
    use databrain_query_engine::testdata::{AiAsk, AiColumn};
    let Some(cli) = fake_kiro() else { return eprintln!("skipped: needs python3") };
    let f = fixture(1, AiPolicy::default()).await;
    let log = f._dir.0.join("fake-kiro.log");
    let env = [("FAKE_KIRO_LOG", log.to_string_lossy().into_owned()), ("FAKE_KIRO_REPLY", r#"Here: {"email": "%@corp.vn"}"#.into())];
    let rec =
        f.ws.save_ai_provider(AiProviderRecord {
            id: String::new(),
            kind: "kiro".into(),
            name: "Kiro".into(),
            config: serde_json::to_value(ProviderConfig {
                base_url: Some(cli),
                agents_dir: Some(f._dir.0.join("kiro-agents").to_string_lossy().into()),
                cli_env: env.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
                ..Default::default()
            })
            .unwrap(),
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    f.secrets.set(&SecretRef::for_ai_provider(&rec.id), &"ksk_test".to_string().into()).unwrap();
    let ask = AiAsk {
        schema: "main".into(),
        name: "customers".into(),
        table: "\"main\".\"customers\"".into(),
        dialect: "sqlite".into(),
        checks: vec![],
        columns: vec![AiColumn {
            name: "email".into(),
            data_type: "text".into(),
            nullable: true,
            unique: false,
            max_chars: None,
            choices: vec![],
            hint: "email".into(),
            pattern: None,
        }],
        others: vec![],
        rows: 1,
    };
    let ai = databrain_ai::testdata::TestDataAi { provider_id: Some(rec.id.clone()), model: None, all_columns: true, rows: 1 };
    let got = databrain_ai::testdata::suggest_patterns(&f.ws, f.secrets.clone(), &f.conn, &ai, &ask, &Default::default()).await.unwrap();
    assert_eq!(got.get("email").map(String::as_str), Some("%@corp.vn"));
    let lines: Vec<Value> = std::fs::read_to_string(&log).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    // No --model: Kiro chose ("auto"); no tool server was offered.
    assert_eq!(lines.iter().find(|l| l.get("argv").is_some()).unwrap()["argv"], json!(["acp", "--agent", "databrain-sql"]));
    let plain = lines.iter().find(|l| l.get("plain").is_some()).expect("a plain prompt");
    assert!(plain["prompt"].as_str().unwrap().contains("email"), "{plain}");
    // Its credits count in the provider's usage.
    assert_eq!(f.ws.ai_credit_total(&rec.id, 0).unwrap(), 0.5);
}

/// Live: `KIRO_API_KEY=ksk_… cargo test -p databrain-ai --test agent_e2e kiro_live -- --ignored --nocapture`
/// Uses the real kiro-cli and consumes a few Kiro credits.
#[ignore = "live: needs kiro-cli and KIRO_API_KEY, uses Kiro credits (cargo test -- --ignored)"]
#[tokio::test]
async fn kiro_live() {
    let key = std::env::var("KIRO_API_KEY").expect("KIRO_API_KEY");
    let f = fixture(1, AiPolicy { run_query: RunQueryPolicy::AutoRead, ..Default::default() }).await;
    let rec =
        f.ws.save_ai_provider(AiProviderRecord {
            id: String::new(),
            kind: "kiro".into(),
            name: "Kiro".into(),
            config: serde_json::to_value(ProviderConfig { default_model: Some("claude-haiku-4.5".into()), ..Default::default() }).unwrap(),
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    f.secrets.set(&SecretRef::for_ai_provider(&rec.id), &key.into()).unwrap();
    let agent = Agent { engine: f.engine.clone(), hub: f.hub.clone(), secrets: f.secrets.clone(), max_steps: 8 };
    let events = Arc::new(Events::default());
    let host = Arc::new(Host { approvals: AtomicUsize::new(0), approve: true });
    let mut r = req(&f);
    r.provider_id = Some(rec.id);
    r.message = "Using run_query, compute total order amount per country. Answer with the top country and its total.".into();
    let text = agent.run(r, "live".into(), host, events.clone(), Default::default()).await.unwrap();
    let tools: Vec<String> = events
        .0
        .lock()
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolFinished { tool, .. } => Some(tool.clone()),
            _ => None,
        })
        .collect();
    eprintln!("tools: {tools:?}\nanswer: {text}");
    assert!(tools.iter().any(|t| t == "run_query"), "{tools:?}");
    assert!(text.contains("Vietnam") && text.contains("300"), "{text}");
}

// ------------------------------------------------------------------ outputs: handles, @mentions, cross-connection policy

#[tokio::test]
async fn ai_tools_use_output_handles_with_source_policies() {
    use databrain_connector_core::external::ExternalTablesSlot;
    let f = fixture(1, AiPolicy::default()).await;
    // Engine whose DuckDB sessions can see outputs.
    let slot = ExternalTablesSlot::new();
    let mut reg = ConnectorRegistry::new();
    reg.register(Arc::new(databrain_connector_sqlite::SqliteConnector));
    reg.register(Arc::new(databrain_connector_duckdb::DuckdbConnector::with_outputs(slot.clone())));
    let engine = QueryEngine::new(reg, f.ws.clone(), f.secrets.clone(), Arc::new(ResultStore::new()), f.hub.clone());
    slot.set(engine.external_tables());

    // A second connection to the same data, with AI disabled.
    let mut closed = f.ws.get_connection(&f.conn).unwrap();
    closed.id = String::new();
    closed.name = "Closed".into();
    closed.ai_policy = AiPolicy { ai_enabled: false, ..Default::default() };
    let closed = f.ws.save_connection(closed).unwrap();
    // Open connection shares result rows.
    let mut open = f.ws.get_connection(&f.conn).unwrap();
    open.ai_policy.share_result_rows = true;
    let open = f.ws.save_connection(open).unwrap();

    let run = |conn: String, sql: &'static str, name: Option<&'static str>| {
        let (engine, hub) = (engine.clone(), f.hub.clone());
        async move {
            let r = RunRequest {
                connection_id: conn,
                tab_id: uuid::Uuid::new_v4().to_string(),
                sql: sql.into(),
                base_offset: 0,
                row_limit: None,
                confirmed: true,
                origin: Origin::User,
                session_key: None,
                output_name: name.map(Into::into),
                params: Default::default(),
                output_masks: None,
                part_rows: None,
                pushdown: None,
                only_part: None,
                reuse_parts: false,
                ai_parts: None,
                ai_step: None,
            };
            engine.run_and_wait(&hub, r, None).await.unwrap()
        }
    };
    run(open.id.clone(), "select country, sum(amount) total from orders group by 1", Some("by_country")).await; // r1
    run(closed.id.clone(), "select country, count(*) n from orders group by 1", Some("secret")).await; // r2

    let ctx = databrain_ai::ToolContext {
        engine: engine.clone(),
        hub: f.hub.clone(),
        profile: open.clone(),
        session_id: Some("s".into()),
        caller: databrain_ai::Caller::Agent,
        host: Arc::new(Host { approvals: AtomicUsize::new(0), approve: true }),
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    // Handles work wherever a result id was accepted.
    let o = ctx.call("result_summary", &json!({"result_id": "by_country"})).await;
    assert!(o.content.contains("country") && o.content.contains("First 2 rows"), "{}", o.content);
    let o = ctx.call("query_result", &json!({"result_id": "r1", "sql": "select country from result order by total desc limit 1"})).await;
    assert!(o.content.contains("Vietnam"), "{}", o.content);
    // Outputs from a connection with AI disabled are invisible and blocked.
    let o = ctx.call("list_outputs", &json!({})).await;
    assert!(o.content.contains("results.by_country") && !o.content.contains("secret"), "{}", o.content);
    // Hiding an output is no refusal: the call records no rule.
    assert!(o.record.rules.is_empty(), "{:?}", o.record.rules);
    let o = ctx.call("query_result", &json!({"result_id": "secret", "sql": "select * from result"})).await;
    assert!(o.content.contains("AI is disabled"), "{}", o.content);
    let output = |handle: &str, rule| databrain_ai::policy::Rule::Output { handle: handle.into(), rule: Box::new(rule) };
    assert_eq!(o.record.rules, [output("r2", databrain_ai::policy::Rule::AiOff)]);
    let o = ctx.call("query_outputs", &json!({"sql": "select * from results.by_country a join results.secret b using (country)"})).await;
    assert!(o.content.contains("AI is disabled"), "{}", o.content);
    // DuckDB over outputs (a self-join stands in for two sources).
    let o = ctx
        .call("query_outputs", &json!({"sql": "select a.country, a.total from results.by_country a join results.r1 b using (country) order by 2 desc"}))
        .await;
    assert!(o.content.contains("2 rows") && o.content.contains("Vietnam\t300"), "{}", o.content);
    // Audited on Results, where it ran, not on the chat's connection.
    let audit = f.ws.list_audit(20).unwrap();
    let ran = audit.iter().find(|a| a.tool == "query_outputs" && a.decision == "executed").expect("audited");
    assert_eq!(ran.connection_id.as_deref(), Some(engine.results_connection().unwrap().id.as_str()));
    let o = ctx.call("query_outputs", &json!({"sql": "create table x as select 1 from results.by_country"})).await;
    assert!(o.content.contains("only runs read-only SQL"), "{}", o.content);
    assert_eq!(o.record.rules, [databrain_ai::policy::Rule::ReadsOnly]);
    // run_query on the current (SQLite) connection with results.<name> runs on Results (DuckDB) instead.
    let o = ctx.call("run_query", &json!({"sql": "select country, total from results.by_country order by total desc"})).await;
    assert!(o.content.contains("Vietnam\t300"), "{}", o.content);
    // A combined query's join is judged by its parts' connections: one with
    // AI disabled can't be read through it; once a part's result is no
    // longer kept, the join isn't shared at all (its sources can't be checked).
    let join = |sql: &'static str| {
        let run = &run;
        let open = open.id.clone();
        let engine = engine.clone();
        async move {
            let out = run(open, sql, None).await;
            let rid = out[0].result.as_ref().expect("the join's rows").id.clone();
            engine.outputs().list().into_iter().find(|o| o.result_id == rid).unwrap()
        }
    };
    let closed_join = join("with s as (@Closed select country, count(*) n from orders group by 1) select * from s").await;
    let o = ctx.call("query_result", &json!({"result_id": closed_join.handle, "sql": "select * from result"})).await;
    assert!(o.content.contains("AI is disabled"), "{}", o.content);
    // Results shares its rows here, so only the parts decide.
    let mut results = engine.results_connection().unwrap();
    results.ai_policy.share_result_rows = true;
    f.ws.save_connection(results).unwrap();
    let open_join = join("with s as (@Shop select country, count(*) n from orders group by 1) select * from s").await;
    let o = ctx.call("query_result", &json!({"result_id": open_join.handle, "sql": "select * from result"})).await;
    assert!(!o.content.starts_with("ERROR") && o.content.contains("Vietnam"), "{}", o.content);
    let part = engine.outputs().referenced(&open_join.sql).pop().expect("the join reads its part");
    engine.outputs().remove(&part.handle).unwrap();
    let o = ctx.call("query_result", &json!({"result_id": open_join.handle, "sql": "select * from result"})).await;
    assert!(o.content.contains("no longer kept"), "{}", o.content);
    assert_eq!(o.record.rules, [databrain_ai::policy::Rule::SourceGone]);

    // MCP: an MCP-enabled connection cannot read outputs of a connection
    // that is not shared with MCP.
    let mut shared = f.ws.get_connection(&f.conn).unwrap();
    shared.id = String::new();
    shared.name = "Shared".into();
    shared.ai_policy = AiPolicy { mcp_enabled: true, share_result_rows: true, ..Default::default() };
    let shared = f.ws.save_connection(shared).unwrap();
    let mcp = databrain_ai::ToolContext { caller: databrain_ai::Caller::Mcp, profile: shared, ..ctx };
    let o = mcp.call("query_outputs", &json!({"sql": "select * from results.by_country"})).await;
    assert!(o.content.contains("not shared with MCP"), "{}", o.content);
    assert_eq!(o.record.rules, [output("r1", databrain_ai::policy::Rule::McpNotShared { connection_id: open.id.clone() })]);

    // A result larger than memory (on disk): the local aggregate and the
    // statistics say why they don't run (a long read from disk) and point
    // to query_outputs, which reads the files.
    let spill = tempfile::tempdir().unwrap();
    engine.results().set_spill_root(spill.path().join("spill"));
    engine.outputs().set_budget(0); // the 16 MB floor: 8 MB per result
    let big = run(
        open.id.clone(),
        "with recursive n(i) as (select 1 union all select i + 1 from n where i < 1000000) select i, 'row number ' || i as s from n",
        Some("big"),
    )
    .await;
    assert!(big[0].result.as_ref().is_some_and(|r| r.on_disk), "{:?}", big[0].result);
    let ctx = databrain_ai::ToolContext { caller: databrain_ai::Caller::Agent, profile: open.clone(), ..mcp };
    let o = ctx.call("query_result", &json!({"result_id": "big", "sql": "select count(*) from result"})).await;
    assert!(o.content.contains("on disk") && o.content.contains("long-running") && o.content.contains("query_outputs"), "{}", o.content);
    let o = ctx.call("result_summary", &json!({"result_id": "big"})).await;
    assert!(o.content.contains("long-running") && !o.content.contains("distinct="), "{}", o.content);
    // query_outputs runs over every row.
    let o = ctx.call("query_outputs", &json!({"sql": "select count(*) as n from results.big"})).await;
    assert!(o.content.contains("1000000"), "{}", o.content);
}

/// Sensitive columns of an output stay masked in query_outputs and run_query
/// on DuckDB whatever the SQL does with them: a CTE column list renaming
/// them, `SELECT *`, a cast whose error would quote the value.
#[tokio::test]
async fn output_columns_stay_masked_in_duckdb() {
    use databrain_connector_core::external::ExternalTablesSlot;
    let f = fixture(1, AiPolicy::default()).await;
    let slot = ExternalTablesSlot::new();
    let mut reg = ConnectorRegistry::new();
    reg.register(Arc::new(databrain_connector_sqlite::SqliteConnector));
    reg.register(Arc::new(databrain_connector_duckdb::DuckdbConnector::with_outputs(slot.clone())));
    let engine = QueryEngine::new(reg, f.ws.clone(), f.secrets.clone(), Arc::new(ResultStore::new()), f.hub.clone());
    slot.set(engine.external_tables());
    let mut conn = f.ws.get_connection(&f.conn).unwrap();
    conn.ai_policy.share_result_rows = true;
    conn.ai_policy.pii_columns = vec!["customers.email".into()];
    let conn = f.ws.save_connection(conn).unwrap();
    let r = RunRequest {
        connection_id: conn.id.clone(),
        tab_id: "user".into(),
        sql: "select id, name, email from customers order by id".into(),
        base_offset: 0,
        row_limit: None,
        confirmed: true,
        origin: Origin::User,
        session_key: None,
        output_name: Some("people".into()),
        params: Default::default(),
        output_masks: None,
        part_rows: None,
        pushdown: None,
        only_part: None,
        reuse_parts: false,
        ai_parts: None,
        ai_step: None,
    };
    engine.run_and_wait(&f.hub, r, None).await.unwrap();
    let ctx = databrain_ai::ToolContext {
        engine: engine.clone(),
        hub: f.hub.clone(),
        profile: conn.clone(),
        session_id: Some("s".into()),
        caller: databrain_ai::Caller::Agent,
        host: Arc::new(Host { approvals: AtomicUsize::new(0), approve: true }),
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    for sql in [
        "with c(a, b, x) as (select * from results.people) select x from c order by a",
        "select * from results.people order by id",
        "select email as contact, upper(email) u from results.people order by id",
        "select string_agg(t::varchar, ';') from results.people t",
    ] {
        let o = ctx.call("query_outputs", &json!({"sql": sql})).await;
        assert!(!o.content.contains("@x.io") && !o.content.contains("@X.IO"), "{sql}: {}", o.content);
        assert!(o.content.contains("***"), "{sql}: {}", o.content);
        let o = ctx.call("run_query", &json!({"sql": sql})).await;
        assert!(!o.content.contains("@x.io") && !o.content.contains("@X.IO"), "run_query {sql}: {}", o.content);
    }
    // An error message can't quote a value either.
    let o = ctx.call("query_outputs", &json!({"sql": "with c(a, b, x) as (select * from results.people) select cast(x as integer) from c"})).await;
    assert!(!o.content.contains("@x.io"), "{}", o.content);
    // Other columns still work (a value computed from the masked one is
    // masked again when the rows are shown).
    let o = ctx.call("query_outputs", &json!({"sql": "select max(id) n, max(name) m from results.people"})).await;
    assert!(o.content.contains("3\tChi"), "{}", o.content);
    // The user's own grid keeps the real values.
    let user = engine.outputs().resolve("people").unwrap();
    let rs = engine.results().get(&user.result_id).unwrap();
    let page = rs.lock().page(&Default::default(), 0, 5).unwrap();
    assert_eq!(page.rows[0][2].as_deref(), Some("a@x.io"));
}

/// A PII rule on a table also masks what a view gives of it, under another
/// name: the view's definition is read (and kept) before the rows go to the
/// model, in run_query, query_result, sample_rows and query_outputs.
#[tokio::test]
async fn pii_rules_follow_tables_through_views() {
    let f = fixture(1, AiPolicy::default()).await;
    {
        let c = rusqlite::Connection::open(f._dir.0.join("shop.db")).unwrap();
        c.execute_batch("create view v_people as select id, name, email as contact from customers;").unwrap();
    }
    let mut conn = f.ws.get_connection(&f.conn).unwrap();
    conn.ai_policy.run_query = RunQueryPolicy::AutoRead;
    conn.ai_policy.share_result_rows = true;
    conn.ai_policy.share_sample_values = true;
    conn.ai_policy.pii_columns = vec!["main.customers.email".into()];
    let conn = f.ws.save_connection(conn).unwrap();
    // The view is listed (as a view), its definition not read yet.
    databrain_ai::knowledge::index_connection(&f.engine, &conn.id, None, &|_, _, _| {}, &Default::default()).await.unwrap();
    assert_eq!(f.ws.meta_view_sql(&conn.id, "main", "v_people").unwrap(), None);
    let ctx = databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: conn.clone(),
        session_id: Some("s".into()),
        caller: databrain_ai::Caller::Agent,
        host: Arc::new(Host { approvals: AtomicUsize::new(0), approve: true }),
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    let o = ctx.call("run_query", &json!({"sql": "select id, name, contact from v_people order by id"})).await;
    assert!(!o.content.contains("@x.io"), "run_query: {}", o.content);
    assert!(o.content.contains("Binh"), "other columns still shown: {}", o.content);
    assert!(f.ws.meta_view_sql(&conn.id, "main", "v_people").unwrap().is_some_and(|d| d.contains("email as contact")), "the definition is kept");
    let id = ctx.results.lock().last().cloned().expect("a result");
    // The view's column is PII now: refused by name, the others answered.
    let o = ctx.call("query_result", &json!({"result_id": id.clone(), "sql": "select contact from result"})).await;
    assert!(!o.content.contains("@x.io") && o.content.contains("PII"), "query_result: {}", o.content);
    let o = ctx.call("query_result", &json!({"result_id": id, "sql": "select name from result order by name"})).await;
    assert!(o.content.contains("Chi"), "query_result: {}", o.content);
    let o = ctx.call("get_sample_rows", &json!({"table": "main.v_people"})).await;
    assert!(!o.content.contains("@x.io") && o.content.contains("An"), "sample_rows: {}", o.content);
    // Redefined since (SQLite gives no versions): read again before masking.
    {
        let c = rusqlite::Connection::open(f._dir.0.join("shop.db")).unwrap();
        c.execute_batch("drop view v_people; create view v_people as select id, name, email as reach from customers;").unwrap();
    }
    let o = ctx.call("run_query", &json!({"sql": "select id, reach from v_people order by id"})).await;
    assert!(!o.content.contains("@x.io"), "redefined view: {}", o.content);
    assert!(f.ws.meta_view_sql(&conn.id, "main", "v_people").unwrap().is_some_and(|d| d.contains("email as reach")), "read again");
    // A plain table read stays as before: the rule masks the column itself, not others.
    let o = ctx.call("run_query", &json!({"sql": "select id, country from orders order by id"})).await;
    assert!(o.content.contains("Vietnam") && !o.content.contains("***"), "{}", o.content);
    // The cache is cleared: the view is only kept for the AI, without its
    // definition. Masked whole (where it came from isn't known), not by
    // its columns' own names.
    f.ws.meta_clear(&conn.id).unwrap();
    assert!(f.ws.kept_view(&conn.id, "v_people").unwrap().is_some());
    let o = ctx.call("run_query", &json!({"sql": "select id, reach from v_people order by id"})).await;
    assert!(!o.content.contains("@x.io"), "kept view: {}", o.content);
    // The bare name also names a table cached in another schema (shorter,
    // so the cache's first pick): which one runs isn't known, masked whole.
    let t = databrain_connector_core::DbObject {
        schema: "zz".into(),
        name: "v_people".into(),
        kind: databrain_connector_core::ObjectKind::Table,
        comment: None,
        row_estimate: None,
    };
    f.ws.meta_put_schema(&conn.id, "zz", &[t]).unwrap();
    let o = ctx.call("run_query", &json!({"sql": "select id, reach from v_people order by id"})).await;
    assert!(!o.content.contains("@x.io"), "kept view behind a cached table's name: {}", o.content);
    // A kept table is masked by its rules as before.
    let o = ctx.call("run_query", &json!({"sql": "select id, country from orders order by id"})).await;
    assert!(o.content.contains("Vietnam") && !o.content.contains("***"), "{}", o.content);
}

/// Table access rules: run_query, sample_rows, outputs the user made from a
/// denied table, and jobs the AI builds all respect them; MCP too.
#[tokio::test]
async fn table_access_rules() {
    use databrain_connector_core::external::ExternalTablesSlot;
    let rules = AiPolicy {
        run_query: RunQueryPolicy::AutoRead,
        share_sample_values: true,
        share_result_rows: true,
        mcp_enabled: true,
        allow_write: true,
        read_deny: vec!["'%customers%'".into()],
        write_allow: vec!["main.scratch%".into()],
        ..Default::default()
    };
    let f = fixture(1, rules).await;
    let slot = ExternalTablesSlot::new();
    let mut reg = ConnectorRegistry::new();
    reg.register(Arc::new(databrain_connector_sqlite::SqliteConnector));
    reg.register(Arc::new(databrain_connector_duckdb::DuckdbConnector::with_outputs(slot.clone())));
    let engine = QueryEngine::new(reg, f.ws.clone(), f.secrets.clone(), Arc::new(ResultStore::new()), f.hub.clone());
    slot.set(engine.external_tables());
    let ctx = databrain_ai::ToolContext {
        engine: engine.clone(),
        hub: f.hub.clone(),
        profile: f.ws.get_connection(&f.conn).unwrap(),
        session_id: Some("s".into()),
        caller: databrain_ai::Caller::Agent,
        host: Arc::new(Host { approvals: AtomicUsize::new(0), approve: true }),
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    let o = ctx.call("run_query", &json!({"sql": "select country, sum(amount) from orders group by 1"})).await;
    assert!(o.content.contains("returned 2 rows"), "{}", o.content);
    for sql in [
        "select * from customers",
        "select o.* from orders o join main.customers c on c.id = o.customer_id",
        "select * from orders where customer_id in (select id from customers)",
    ] {
        let o = ctx.call("run_query", &json!({"sql": sql})).await;
        assert!(o.content.starts_with("ERROR") && o.content.contains("main.customers"), "{sql}: {}", o.content);
    }
    // Writes: only main.scratch*.
    let o = ctx.call("run_query", &json!({"sql": "create table scratch_a as select * from orders"})).await;
    assert!(!o.content.starts_with("ERROR"), "{}", o.content);
    let o = ctx.call("run_query", &json!({"sql": "delete from orders where id = 1"})).await;
    assert!(o.content.contains("may only write tables matching 'main.scratch%'"), "{}", o.content);
    // sample_rows and MCP.
    let o = ctx.call("get_sample_rows", &json!({"table": "main.customers"})).await;
    // Denied reads as missing (the same words as a table that isn't there).
    assert!(o.content.starts_with("ERROR") && o.content.contains("not available to the AI"), "{}", o.content);
    let mcp = databrain_ai::ToolContext {
        caller: databrain_ai::Caller::Mcp,
        profile: ctx.profile.clone(),
        engine: engine.clone(),
        hub: f.hub.clone(),
        session_id: Some("m".into()),
        host: Arc::new(Host { approvals: AtomicUsize::new(0), approve: true }),
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    assert!(mcp.call("run_query", &json!({"sql": "select email from customers"})).await.content.starts_with("ERROR"));

    // The user queried customers in a tab: the AI can't read that output, nor
    // one combined from it on DuckDB.
    let run = |conn: String, sql: &'static str, name: &'static str| {
        let (engine, hub) = (engine.clone(), f.hub.clone());
        async move {
            let r = RunRequest {
                connection_id: conn,
                tab_id: uuid::Uuid::new_v4().to_string(),
                sql: sql.into(),
                base_offset: 0,
                row_limit: None,
                confirmed: true,
                origin: Origin::User,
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
            };
            let o = engine.run_and_wait(&hub, r, None).await.unwrap();
            assert!(o.iter().all(|x| x.error.is_none()), "{:?}", o[0].error);
        }
    };
    run(f.conn.clone(), "select name, email from customers", "people").await;
    let duck = engine.results_connection().unwrap().id;
    run(duck, "select count(*) n from results.people", "people_count").await;
    for r in ["people", "people_count"] {
        let o = ctx.call("query_result", &json!({"result_id": r, "sql": "select * from result"})).await;
        assert!(o.content.starts_with("ERROR") && o.content.contains("can't be shared"), "{r}: {}", o.content);
    }
    let o = ctx.call("list_outputs", &json!({})).await;
    assert!(!o.content.contains("results.people"), "{}", o.content);

    // Jobs the AI builds: a query step on a denied table, or a load into a
    // table outside the write rules, are refused before asking.
    let o = ctx.call("create_job", &json!({"name": "J1", "steps": [{"name": "j_cust", "connection": "Shop", "sql": "select * from customers"}]})).await;
    assert!(o.content.starts_with("ERROR") && o.content.contains("step j_cust"), "{}", o.content);
    let o = ctx
        .call("create_job", &json!({"name": "J2", "steps": [{"name": "j_ord", "connection": "Shop", "sql": "select * from orders"}, {"name": "j_load", "action": "load", "after": ["j_ord"], "target_connection": "Shop", "target_table": "main.orders_copy"}]}))
        .await;
    assert!(o.content.starts_with("ERROR") && o.content.contains("step j_load"), "{}", o.content);
    let o = ctx
        .call("create_job", &json!({"name": "J3", "steps": [{"name": "j_ord3", "connection": "Shop", "sql": "select * from orders"}, {"name": "j_load3", "action": "load", "after": ["j_ord3"], "target_connection": "Shop", "target_table": "main.scratch_copy"}]}))
        .await;
    assert!(!o.content.starts_with("ERROR"), "{}", o.content);
}

/// Live: `cargo test -p databrain-ai --test agent_e2e kiro_live_status -- --ignored --nocapture`
#[ignore = "live: needs a signed-in kiro-cli (cargo test -- --ignored)"]
#[tokio::test]
async fn kiro_live_status() {
    use databrain_ai::kiro::KiroProvider;
    use databrain_ai::providers::{KeySource, ProviderAuth};
    let key = std::env::var("KIRO_API_KEY").expect("KIRO_API_KEY");
    let cfg = ProviderConfig { auth: ProviderAuth::ApiKey, ..Default::default() };
    let st = KiroProvider::new(&cfg, KeySource::Inline(key)).unwrap().status().await;
    eprintln!("api key: signed_in={} type={:?} identity_set={} msg={:?}", st.signed_in, st.account_type, st.identity.is_some(), st.message);
    assert!(st.signed_in, "{:?}", st.message);
    let bad = KiroProvider::new(&cfg, KeySource::Inline("ksk_invalid".into())).unwrap().status().await;
    eprintln!("bad key: signed_in={} type={:?} msg={:?}", bad.signed_in, bad.account_type, bad.message);
    assert!(!bad.signed_in && bad.message.as_deref().unwrap_or("").contains("did not accept"));
    let cfg = ProviderConfig { auth: ProviderAuth::KiroBrowser, ..Default::default() };
    let br = KiroProvider::new(&cfg, KeySource::None).unwrap().status().await;
    eprintln!("browser: signed_in={} type={:?} msg={:?}", br.signed_in, br.account_type, br.message);
    if !br.signed_in {
        assert!(br.message.as_deref().unwrap_or("").contains("Sign in with browser"));
    }
}

// ------------------------------------------------------------------ knowledge: plan, scope, cancel

#[tokio::test]
async fn knowledge_index_plan_scope_and_cancel() {
    use databrain_ai::knowledge::{index_connection, plan, scope_matches};
    let f = fixture(1, AiPolicy::default()).await;
    let mut reg = ConnectorRegistry::new();
    reg.register(Arc::new(databrain_connector_duckdb::DuckdbConnector::new()));
    let engine = QueryEngine::new(reg, f.ws.clone(), f.secrets.clone(), Arc::new(ResultStore::new()), f.hub.clone());
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = databrain_connector_core::ConnectionConfig::new(databrain_connector_core::ConnectorKind::Duckdb, databrain_auth::AuthMethod::None);
    cfg.file_path = Some(dir.path().join("lake.duckdb").to_string_lossy().into());
    let mut p = f.ws.get_connection(&f.conn).unwrap();
    p.id = String::new();
    p.name = "Lake".into();
    p.config = cfg;
    let conn = f.ws.save_connection(p).unwrap().id;
    let mut ddl = String::new();
    for i in 0..60 {
        ddl.push_str(&format!("create schema s{i:02}; create table s{i:02}.t{i:02}(id integer, name varchar);"));
    }
    let r = RunRequest {
        connection_id: conn.clone(),
        tab_id: "setup".into(),
        sql: ddl,
        base_offset: 0,
        row_limit: None,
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
    engine.run_and_wait(&f.hub, r, None).await.unwrap();
    // The setup tab's session holds the file; Windows lets one session open it.
    engine.disconnect(&conn);

    // Plan: one listing + counts, flagged as large.
    let pl = plan(&engine, &conn).await.unwrap();
    assert!(pl.large && pl.schemas.len() >= 60, "{} schemas", pl.schemas.len());
    assert_eq!(pl.schemas.iter().find(|s| s.name == "lake.s07").unwrap().objects, Some(1));
    assert_eq!(pl.total_objects, Some(60));

    // Explicit scope; catalog wildcard.
    assert!(scope_matches(&["lake.*".into()], "lake.s01") && !scope_matches(&["lake.*".into()], "lakehouse.s01"));
    let two = ["lake.s01".to_string(), "LAKE.S02".to_string()];
    let r = index_connection(&engine, &conn, Some(&two), &|_, _, _| {}, &Default::default()).await.unwrap();
    assert_eq!((r.schemas, r.objects, r.cancelled), (2, 2, false));
    assert_eq!(f.ws.ai_catalog(&conn).count().unwrap(), 2);

    // Cancel after the first batch: finished schemas stay indexed.
    let cancel = tokio_util::sync::CancellationToken::new();
    let calls = AtomicUsize::new(0);
    let c2 = cancel.clone();
    let progress = move |_: &str, _: usize, _: usize| {
        if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1 {
            c2.cancel();
        }
    };
    let all = ["lake.*".to_string()];
    let r = index_connection(&engine, &conn, Some(&all), &progress, &cancel).await.unwrap();
    assert!(r.cancelled);
    assert!(r.objects >= 25 && r.objects < 60, "{}", r.objects);
    let st = f.ws.kn_state(&conn).unwrap().unwrap();
    assert!(st.error.as_deref().unwrap_or("").contains("cancelled"), "{:?}", st.error);
    assert_eq!(st.objects as usize, f.ws.ai_catalog(&conn).count().unwrap() as usize);

    // Bigger batches: fewer metadata calls (progress fires once per batch).
    let mut p = f.ws.get_connection(&conn).unwrap();
    p.ai_policy.index_batch = 100;
    f.ws.save_connection(p).unwrap();
    let calls = AtomicUsize::new(0);
    let r = index_connection(
        &engine,
        &conn,
        Some(&all),
        &|_, _, _| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        },
        &Default::default(),
    )
    .await
    .unwrap();
    assert_eq!((r.objects, r.cancelled), (60, false));
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2, "one batch + final");
    assert_eq!(plan(&engine, &conn).await.unwrap().batch, 100);

    // Incremental: nothing changed → no schema is re-read.
    let calls = AtomicUsize::new(0);
    let r = index_connection(
        &engine,
        &conn,
        Some(&all),
        &|_, _, _| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        },
        &Default::default(),
    )
    .await
    .unwrap();
    assert_eq!((r.objects, r.skipped, r.changed), (60, 61, 0), "60 schemas and the empty main, all unchanged");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1, "no batch, final only");
    // One table altered → only its schema is re-read.
    let alter = RunRequest {
        connection_id: conn.clone(),
        tab_id: "setup".into(),
        sql: "alter table s07.t07 add column email varchar".into(),
        base_offset: 0,
        row_limit: None,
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
    // Each DuckDB session opens the file on its own (one writer at a time).
    engine.disconnect(&conn);
    engine.run_and_wait(&f.hub, alter, None).await.unwrap();
    engine.disconnect(&conn);
    let r = index_connection(&engine, &conn, Some(&all), &|_, _, _| {}, &Default::default()).await.unwrap();
    assert_eq!((r.objects, r.skipped, r.changed), (60, 60, 1), "the other 59 schemas and main are skipped");
    assert!(f.ws.ai_catalog(&conn).get("lake.s07.t07").unwrap().unwrap().columns.iter().any(|c| c.name == "email"));
    // Full rebuild ignores fingerprints.
    let r = databrain_ai::knowledge::index_connection_with(&engine, &conn, Some(&all), true, &|_, _, _| {}, &Default::default()).await.unwrap();
    assert_eq!((r.objects, r.skipped), (60, 0));
    // Clearing the index forgets fingerprints too.
    f.ws.kn_clear(&conn).unwrap();
    let r = index_connection(&engine, &conn, Some(&all), &|_, _, _| {}, &Default::default()).await.unwrap();
    assert_eq!((r.objects, r.skipped), (60, 0));
    // So does clearing the explorer cache, where the AI's tables live: the
    // next run reads them again instead of skipping every schema as unchanged.
    f.ws.meta_clear(&conn).unwrap();
    assert_eq!(f.ws.ai_catalog(&conn).count().unwrap(), 60, "kept for the AI meanwhile");
    let r = index_connection(&engine, &conn, Some(&all), &|_, _, _| {}, &Default::default()).await.unwrap();
    assert_eq!((r.objects, r.skipped), (60, 0));
    assert!(f.ws.ai_catalog(&conn).get("lake.s07.t07").unwrap().unwrap().columns.iter().any(|c| c.name == "email"), "read again, with columns");
    assert!(f.ws.ai_catalog(&conn).missing_since("lake.s07", "t07").unwrap().is_none(), "and the cache's again");

    // Already cancelled before start.
    let done = tokio_util::sync::CancellationToken::new();
    done.cancel();
    assert!(matches!(index_connection(&engine, &conn, None, &|_, _, _| {}, &done).await, Err(databrain_ai::AiError::Cancelled)));
}

#[tokio::test]
async fn knowledge_note_tools_add_list_update() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_openai(requests.clone()).await;
    let f = fixture(port, AiPolicy::default()).await;
    let ctx = databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: f.ws.get_connection(&f.conn).unwrap(),
        session_id: Some("s".into()),
        caller: databrain_ai::Caller::Agent,
        host: Arc::new(Host { approvals: AtomicUsize::new(0), approve: true }),
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    let o = ctx.call("add_knowledge_note", &json!({"target": "main.orders", "note": "status 2 = shipped"})).await;
    assert!(o.content.contains("review"), "{}", o.content);
    let o = ctx.call("add_knowledge_note", &json!({"note": "STATUS 2 =  shipped"})).await;
    assert!(o.content.contains("identical note already exists"), "no duplicates: {}", o.content);
    // At most MAX_PENDING_NOTES wait for review: then the AI is told to
    // have them reviewed. Approved ones don't count.
    let pending = |body: String| databrain_workspace::KnNote {
        id: String::new(),
        connection_id: f.conn.clone(),
        target: None,
        body,
        author: "ai".into(),
        status: databrain_workspace::NoteStatus::Proposed,
        created_at: 0,
        replaces: None,
    };
    let filler: Vec<String> = (1..databrain_ai::tools::MAX_PENDING_NOTES).map(|i| f.ws.kn_save_note(pending(format!("filler {i}"))).unwrap().id).collect();
    let o = ctx.call("add_knowledge_note", &json!({"note": "one too many"})).await;
    assert!(o.content.contains("too many notes"), "{}", o.content);
    f.ws.kn_save_note(databrain_workspace::KnNote { status: databrain_workspace::NoteStatus::Approved, id: filler[0].clone(), ..pending("filler 1".into()) })
        .unwrap();
    let o = ctx.call("add_knowledge_note", &json!({"note": "room again"})).await;
    assert!(o.content.contains("review") && !o.content.contains("too many"), "{}", o.content);
    for id in &filler {
        f.ws.kn_delete_note(id).unwrap();
    }
    let extra = f.ws.kn_notes(&f.conn).unwrap().into_iter().find(|n| n.body == "room again").unwrap();
    f.ws.kn_delete_note(&extra.id).unwrap();
    // Documented joins waiting for review stop there too.
    let cols = |c: &str| vec![c.to_string()];
    let ids: Vec<i64> = (0..databrain_ai::tools::MAX_PENDING_NOTES)
        .map(|i| f.ws.document_join(&f.conn, "main.orders", &cols(&format!("c{i}")), "main.customers", &cols("id"), "spec", "ai", false).unwrap().0)
        .collect();
    let o = ctx
        .call(
            "add_knowledge_join",
            &json!({"left_table": "orders", "left_columns": ["customer_id"], "right_table": "customers", "right_columns": ["id"], "source": "spec"}),
        )
        .await;
    assert!(o.content.contains("too many joins"), "{}", o.content);
    for id in ids {
        f.ws.review_documented_join(id, false).unwrap();
    }
    // A user note the AI later corrects.
    let user =
        f.ws.kn_save_note(databrain_workspace::KnNote {
            id: String::new(),
            connection_id: f.conn.clone(),
            target: None,
            body: "Revenue excludes tax".into(),
            author: "user".into(),
            status: databrain_workspace::NoteStatus::Approved,
            created_at: 0,
            replaces: None,
        })
        .unwrap();
    let o = ctx.call("list_knowledge_notes", &json!({"filter": "revenue"})).await;
    assert!(o.content.contains(&user.id) && !o.content.contains("shipped"), "{}", o.content);
    let o = ctx.call("update_knowledge_note", &json!({"id": user.id, "note": "Revenue excludes tax and refunds"})).await;
    assert!(o.content.contains("review"), "{}", o.content);
    let notes = f.ws.kn_notes(&f.conn).unwrap();
    let upd = notes.iter().find(|n| n.replaces.as_deref() == Some(user.id.as_str())).expect("update proposal");
    assert_eq!(upd.status, databrain_workspace::NoteStatus::Proposed);
    assert!(notes.iter().any(|n| n.id == user.id), "user note kept until the update is approved");
    // Auto-approve: saved directly and the old text is replaced.
    let mut p = f.ws.get_connection(&f.conn).unwrap();
    p.ai_policy.auto_approve_notes = true;
    let auto = databrain_ai::ToolContext { profile: p, ..ctx };
    let o = auto.call("update_knowledge_note", &json!({"id": user.id, "note": "Revenue excludes tax, refunds and shipping"})).await;
    assert!(o.content.contains("saved"), "{}", o.content);
    let notes = f.ws.kn_notes(&f.conn).unwrap();
    assert!(notes.iter().all(|n| n.id != user.id));
    assert!(notes.iter().any(|n| n.body.ends_with("shipping") && n.status == databrain_workspace::NoteStatus::Approved));
    assert!(auto.call("update_knowledge_note", &json!({"id": "nope", "note": "x"})).await.content.starts_with("ERROR"));
}

#[tokio::test]
async fn note_targets_must_be_real_tables() {
    use databrain_ai::knowledge::check_note_target;
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_openai(requests.clone()).await;
    let f = fixture(port, AiPolicy::default()).await;
    // Live lookups (index may be empty): canonical names, several tables, a column.
    assert_eq!(check_note_target(&f.engine, &f.conn, "ORDERS and main.customers").await.unwrap(), "main.orders and main.customers");
    assert_eq!(check_note_target(&f.engine, &f.conn, "orders & customers.EMAIL").await.unwrap(), "main.orders & main.customers.email");
    let e = check_note_target(&f.engine, &f.conn, "orders & nope_table").await.unwrap_err();
    assert!(e.contains("nope_table") && !e.contains("orders,"), "{e}");
    assert!(check_note_target(&f.engine, &f.conn, "orders.no_such_column").await.is_err());
    // Tables seen in the explorer / completion count without asking the
    // database (`cached_only` only exists in that cache, so the database can't have answered).
    use databrain_connector_core::{ColumnInfo, DbObject, ObjectKind};
    f.ws.meta_add_objects(
        &f.conn,
        &[DbObject { schema: "main".into(), name: "cached_only".into(), kind: ObjectKind::Table, comment: None, row_estimate: None }],
    )
    .unwrap();
    f.ws.meta_put_columns(
        &f.conn,
        "main",
        "cached_only",
        &[ColumnInfo { name: "Code".into(), data_type: "text".into(), nullable: true, is_primary_key: false, default: None, comment: None }],
    )
    .unwrap();
    assert_eq!(check_note_target(&f.engine, &f.conn, "CACHED_ONLY & main.cached_only.code").await.unwrap(), "main.cached_only & main.cached_only.Code");
    let ctx = databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: f.ws.get_connection(&f.conn).unwrap(),
        session_id: None,
        caller: databrain_ai::Caller::Agent,
        host: Arc::new(Host { approvals: AtomicUsize::new(0), approve: true }),
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    let o = ctx.call("add_knowledge_note", &json!({"target": "orders or ghost", "note": "x"})).await;
    assert!(o.content.starts_with("ERROR") && o.content.contains("ghost"), "{}", o.content);
    let o = ctx.call("add_knowledge_note", &json!({"target": "orders & customers", "note": "join on customer_id"})).await;
    assert!(!o.content.starts_with("ERROR"), "{}", o.content);
    assert!(f.ws.kn_notes(&f.conn).unwrap().iter().any(|n| n.target.as_deref() == Some("main.orders & main.customers")));
}

/// The assistant reads and creates jobs across connections (with approval).
#[tokio::test]
async fn creates_a_job_across_connections() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_openai(requests.clone()).await;
    let f = fixture(port, AiPolicy::default()).await;
    let profile = f.ws.get_connection(&f.conn).unwrap();
    let ctx = |approve: bool| databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: profile.clone(),
        session_id: Some("s".into()),
        caller: databrain_ai::Caller::Agent,
        host: Arc::new(Host { approvals: AtomicUsize::new(0), approve }),
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    let c = ctx(true);
    let conns = c.call("list_connections", &json!({})).await.content;
    assert!(conns.contains(&profile.name) && conns.contains("Results"), "{conns}");
    // Schema tools take another connection by name.
    let d = c.call("describe_table", &json!({"table": "orders", "connection": profile.name})).await.content;
    assert!(!d.starts_with("ERROR"), "{d}");
    // run_query on another connection, in its dialect.
    let other = |name: &str, ai: bool| ConnectionProfile {
        id: String::new(),
        name: name.into(),
        ai_policy: AiPolicy { ai_enabled: ai, ..AiPolicy::default() },
        ..profile.clone()
    };
    f.ws.save_connection(other("Shop copy", true)).unwrap();
    f.ws.save_connection(other("Secret", false)).unwrap();
    let q = c.call("run_query", &json!({"sql": "select count(*) n from customers", "connection": "shop copy"})).await.content;
    assert!(q.starts_with("Ran (on \"Shop copy\")") && q.contains("returned 1 rows"), "{q}");
    assert!(c.call("run_query", &json!({"sql": "select 1", "connection": "Secret"})).await.content.contains("AI is disabled"));
    assert!(!c.call("list_connections", &json!({})).await.content.contains("Secret"));
    assert!(c.call("run_query", &json!({"sql": "select 1", "connection": "nope"})).await.content.contains("no connection"));
    let job = json!({
        "name": "Revenue by country",
        "steps": [
            {"name": "ai_orders", "connection": profile.name, "sql": "select country, amount from orders"},
            {"name": "ai_by_country", "connection": "Results", "sql": "select country, sum(amount) total from results.ai_orders group by 1"},
            {"name": "ai_file", "action": "export", "after": ["ai_by_country"], "format": "csv"}
        ]
    });
    assert!(ctx(false).call("create_job", &job).await.content.contains("declined"));
    assert!(f.ws.list_jobs().unwrap().is_empty());
    let o = c.call("create_job", &job).await;
    assert!(o.content.starts_with("Created job"), "{}", o.content);
    let saved = f.ws.list_jobs().unwrap();
    assert_eq!(saved.len(), 1);
    let j = f.ws.get_job(&saved[0].id).unwrap();
    assert_eq!(j.nodes.len(), 3);
    assert_eq!(j.edges.len(), 2, "results.ai_orders links the steps");
    let g = c.call("get_job", &json!({"job": "revenue by country"})).await.content;
    assert!(g.contains("ai_by_country = query on \"Results") && g.contains("(after ai_orders)"), "{g}");
    assert!(c.call("list_jobs", &json!({})).await.content.contains("Revenue by country"));
    // A second job can't take the same output names.
    assert!(c.call("create_job", &job).await.content.contains("already"));
    assert!(g.contains("Spec (edit and send to update_job)"), "{g}");

    // Fix the job: change a step's SQL, drop the export, add a schedule.
    let fix = json!({
        "job": "Revenue by country",
        "steps": [
            {"name": "ai_orders", "connection": profile.name, "sql": "select country, amount from orders where amount > 0"},
            {"name": "ai_by_country", "connection": "Results", "sql": "select country, sum(amount) total from results.ai_orders group by 1"}
        ],
        "schedule": {"daily_at": "07:00"}
    });
    assert!(ctx(false).call("update_job", &fix).await.content.contains("declined"));
    assert_eq!(f.ws.get_job(&j.id).unwrap().nodes.len(), 3, "unchanged when declined");
    let o = c.call("update_job", &fix).await;
    assert!(
        o.content.starts_with("Updated job") && o.content.contains("changes step ai_orders") && o.content.contains("removes step ai_file"),
        "{}",
        o.content
    );
    let after = f.ws.get_job(&j.id).unwrap();
    assert_eq!(after.nodes.len(), 2);
    assert_eq!(after.nodes[0].id, j.nodes[0].id, "the step kept its id");
    assert!(after.schedule.enabled && after.schedule.at == "07:00");
    // Running a job needs the app's runner and the user's approval.
    assert!(ctx(false).call("run_job", &json!({"job": "Revenue by country"})).await.content.contains("declined"));
    let r = c.call("run_job", &json!({"job": "Revenue by country"})).await.content;
    assert!(r.contains("only available in the DataBrain app"), "{r}");
    assert!(c.call("run_job", &json!({"job": "Revenue by country", "steps": ["nope"]})).await.content.contains("has no step"));
    // Same again: nothing to change.
    assert!(c.call("update_job", &fix).await.content.starts_with("Nothing changes"));
    // Arguments it can't set are refused by name (not dropped).
    let mut extra = fix.clone();
    extra["limits"] = json!({"retries": 3});
    let e = c.call("update_job", &extra).await.content;
    assert!(e.contains("`limits`"), "{e}");

    // The jobs that run after it (in turn too) are named where it may see
    // them, counted where it may not; a run's approval names them as well.
    let follow = |name: &str, conn: &str| json!({"name": name, "steps": [{"name": format!("{}_step", name.to_lowercase().replace(' ', "_")), "connection": conn, "sql": "select 1 as x"}]});
    assert!(c.call("create_job", &follow("Follower A", &profile.name)).await.content.starts_with("Created job"));
    assert!(c.call("create_job", &follow("Hidden one", "Shop copy")).await.content.starts_with("Created job"));
    let id_of = |name: &str| f.ws.list_jobs().unwrap().into_iter().find(|j| j.name == name).unwrap().id;
    for (name, after) in [("Follower A", j.id.clone()), ("Hidden one", id_of("Follower A"))] {
        let mut x = f.ws.get_job(&id_of(name)).unwrap();
        x.schedule.after_jobs = vec![after];
        f.ws.save_job(x).unwrap();
    }
    let mut shop = f.ws.list_connections().unwrap().into_iter().find(|p| p.name == "Shop copy").unwrap();
    shop.ai_policy.ai_enabled = false;
    f.ws.save_connection(shop).unwrap();
    let g = c.call("get_job", &json!({"job": "Revenue by country"})).await.content;
    assert!(g.contains("these jobs run after it: \"Follower A\", 1 other job(s) the assistant can't see."), "{g}");
    assert!(!g.contains("Hidden one"), "{g}");
}

/// The assistant's steps can't take a name the user's notebooks (or query
/// tabs, or other jobs) already use: whatever reads `results.<name>` would
/// then read the assistant's rows. And a change approved over a version of
/// the job the user changed meanwhile isn't saved over theirs.
#[tokio::test]
async fn job_names_and_versions_stay_the_users() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_openai(requests.clone()).await;
    let f = fixture(port, AiPolicy::default()).await;
    let profile = f.ws.get_connection(&f.conn).unwrap();
    let nb: databrain_workspace::Notebook = serde_json::from_value(json!({
        "name": "Weekly",
        "cells": [{"id": "", "kind": "sql", "source": "select 1", "output_name": "nb_sales"}]
    }))
    .unwrap();
    f.ws.save_notebook(nb).unwrap();
    let ctx = |host: Arc<dyn ToolHost>| databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: profile.clone(),
        session_id: Some("s".into()),
        caller: databrain_ai::Caller::Agent,
        host,
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    let c = ctx(Arc::new(Host { approvals: AtomicUsize::new(0), approve: true }));
    let job = |step: &str| json!({"name": "Sales", "steps": [{"name": step, "connection": profile.name, "sql": "select country, amount from orders"}]});
    // Refused: the notebook's output name.
    let o = c.call("create_job", &job("nb_sales")).await.content;
    assert!(o.contains("already used by a cell of notebook \"Weekly\""), "{o}");
    assert!(f.ws.list_jobs().unwrap().is_empty());
    // Allowed: a free name.
    let o = c.call("create_job", &job("job_sales")).await.content;
    assert!(o.starts_with("Created job"), "{o}");
    // Renaming the step onto it is refused too.
    let o = c
        .call("update_job", &json!({"job": "Sales", "rename": {"job_sales": "nb_sales"}, "steps": [{"name": "nb_sales", "connection": profile.name, "sql": "select country, amount from orders"}]}))
        .await
        .content;
    assert!(o.contains("already used by a cell of notebook"), "{o}");

    // The user saves the job while the approval waits: the change isn't saved over it.
    struct EditsMeanwhile(Arc<databrain_workspace::Workspace>);
    #[async_trait::async_trait]
    impl ToolHost for EditsMeanwhile {
        async fn approve(&self, _: &str, _: &str, detail: &Value) -> Option<Value> {
            let id = self.0.list_jobs().unwrap()[0].id.clone();
            let mut j = self.0.get_job(&id).unwrap();
            j.nodes[0].x += 40.0;
            self.0.save_job(j).unwrap();
            Some(detail.clone())
        }
    }
    let racing = ctx(Arc::new(EditsMeanwhile(f.ws.clone())));
    let change = json!({"job": "Sales", "steps": [{"name": "job_sales", "connection": profile.name, "sql": "select country from orders"}]});
    let o = racing.call("update_job", &change).await.content;
    assert!(o.contains("was changed while the change waited for approval"), "{o}");
    let id = f.ws.list_jobs().unwrap()[0].id.clone();
    assert_eq!(f.ws.get_job(&id).unwrap().nodes[0].sql, "select country, amount from orders", "nothing saved");
    // Asked again on the current version: saved.
    let o = c.call("update_job", &change).await.content;
    assert!(o.starts_with("Updated job"), "{o}");
    assert_eq!(f.ws.get_job(&id).unwrap().nodes[0].sql, "select country from orders");
}

/// Jobs the assistant builds, changes or runs follow its policy like its
/// own queries do (runs don't prompt, so it is checked before).
#[tokio::test]
async fn jobs_follow_the_ai_policy() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_openai(requests.clone()).await;
    let f = fixture(port, AiPolicy::default()).await;
    let profile = f.ws.get_connection(&f.conn).unwrap();
    let host = Arc::new(Host { approvals: AtomicUsize::new(0), approve: true });
    let c = databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: profile.clone(),
        session_id: Some("s".into()),
        caller: databrain_ai::Caller::Agent,
        host: host.clone(),
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    let save = |name: &str, policy: AiPolicy, env: EnvTag| {
        f.ws.save_connection(ConnectionProfile { id: String::new(), name: name.into(), ai_policy: policy, env, ..profile.clone() }).unwrap()
    };
    let writer = AiPolicy { allow_write: true, ..AiPolicy::default() };
    save("Writer", writer.clone(), EnvTag::Dev);
    save("Prod writer", writer, EnvTag::Prod);
    let create = |steps: Value| json!({"name": "J", "steps": steps});
    let refused = |o: &str, why: &str| o.starts_with("ERROR") && o.contains(why);

    // Writes in a query step need allow_write, like run_query.
    let o = c.call("create_job", &create(json!([{"name": "w1", "connection": "Shop", "sql": "delete from orders"}]))).await.content;
    assert!(refused(&o, "step w1") && o.contains("not allowed"), "{o}");
    // On the Results DuckDB too (its own policy: no writes by default).
    let o = c.call("create_job", &create(json!([{"name": "w2", "connection": "Results", "sql": "create table x as select 1"}]))).await.content;
    assert!(refused(&o, "step w2") && o.contains("not allowed"), "{o}");
    // The SQL of load and export steps runs there and may only read.
    let o = c
        .call(
            "create_job",
            &create(json!([
                {"name": "w3", "connection": "Shop", "sql": "select * from orders"},
                {"name": "w4", "action": "export", "after": ["w3"], "sql": "copy (select 1) to '/tmp/x.csv'"}
            ])),
        )
        .await
        .content;
    assert!(refused(&o, "may only read"), "{o}");
    // A load writes: the target must let the AI write, never production.
    let load = |target: &str, before: Option<&str>| {
        create(json!([
            {"name": "src", "connection": "Shop", "sql": "select * from orders"},
            {"name": "dst", "action": "load", "after": ["src"], "target_connection": target, "target_table": "orders_copy", "before_sql": before}
        ]))
    };
    let o = c.call("create_job", &load("Shop", None)).await.content;
    assert!(refused(&o, "step dst") && o.contains("writes are not allowed"), "{o}");
    let o = c.call("create_job", &load("Prod writer", None)).await.content;
    assert!(refused(&o, "production"), "{o}");
    assert!(f.ws.list_jobs().unwrap().is_empty(), "nothing refused was saved");
    assert_eq!(host.approvals.load(Ordering::SeqCst), 0, "refused before asking the user");
    let o = c.call("create_job", &load("Writer", Some("drop table orders"))).await.content;
    assert!(o.starts_with("Created job"), "allowed with allow_write (and approval): {o}");

    // A job set up by hand with a write the AI may not make: the AI can't run or change it.
    let mut job = f.ws.get_job(&f.ws.list_jobs().unwrap()[0].id).unwrap();
    job.nodes[0].sql = "update orders set amount = 0".into();
    f.ws.save_job(job).unwrap();
    let o = c.call("run_job", &json!({"job": "J"})).await.content;
    assert!(refused(&o, "step src") && !o.contains("only available in the DataBrain app"), "refused before the run starts: {o}");
    let o = c.call("run_job", &json!({"job": "J", "steps": ["dst"]})).await.content;
    assert!(o.contains("only available in the DataBrain app"), "only the selected steps are checked: {o}");
    // Load steps' before/after SQL follows the target's policy too.
    let o = c.call("update_job", &json!({"job": "J", "steps": [
        {"name": "src", "connection": "Shop", "sql": "select * from orders"},
        {"name": "dst", "action": "load", "after": ["src"], "target_connection": "Writer", "target_table": "orders_copy", "after_sql": "select 1; delete from customers"}
    ]})).await.content;
    assert!(!o.starts_with("ERROR"), "{o}");
    f.ws.save_connection(ConnectionProfile {
        ai_policy: AiPolicy::default(),
        ..f.ws.list_connections().unwrap().into_iter().find(|p| p.name == "Writer").unwrap()
    })
    .unwrap();
    let o = c.call("run_job", &json!({"job": "J", "steps": ["dst"]})).await.content;
    assert!(refused(&o, "step dst"), "the target no longer allows writes: {o}");
}

/// On a database without a read-only session mode, `SELECT dbo.write_fn()`
/// can write: where the AI may not write, only the user may run it, even
/// with automatic reads, and never an MCP client.
#[tokio::test]
async fn functions_that_could_write_need_the_user() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_openai(requests.clone()).await;
    let f = fixture(port, AiPolicy::default()).await;
    let shop = f.ws.get_connection(&f.conn).unwrap();
    let mut config = shop.config.clone();
    config.kind = ConnectorKind::Mssql;
    let policy = AiPolicy { run_query: RunQueryPolicy::AutoRead, mcp_enabled: true, ..AiPolicy::default() };
    let mssql = f.ws.save_connection(ConnectionProfile { id: String::new(), name: "Warehouse".into(), config, ai_policy: policy, ..shop.clone() }).unwrap();
    let ctx = |caller: databrain_ai::Caller, host: Arc<Host>| databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: mssql.clone(),
        session_id: Some("s".into()),
        caller,
        host,
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    let declines = Arc::new(Host { approvals: AtomicUsize::new(0), approve: false });
    let agent = ctx(databrain_ai::Caller::Agent, declines.clone());
    let mcp = ctx(databrain_ai::Caller::Mcp, declines.clone());
    let call = json!({"sql": "select dbo.write_fn()"});
    let o = mcp.call("run_query", &call).await.content;
    assert!(o.contains("dbo.write_fn") && o.contains("an MCP client can't"), "{o}");
    assert_eq!(declines.approvals.load(Ordering::SeqCst), 0);
    assert!(f.ws.list_audit(5).unwrap().iter().any(|a| a.tool == "run_query" && a.decision == "blocked"));
    let o = agent.call("run_query", &call).await.content;
    assert!(o.contains("declined"), "{o}");
    assert_eq!(declines.approvals.load(Ordering::SeqCst), 1, "asked although reads run automatically");
    // A job step calling it needs the user too (in the app; MCP can't create jobs at all).
    let job = json!({"name": "Fn", "steps": [{"name": "fn_step", "connection": "Warehouse", "sql": "select dbo.write_fn()"}]});
    let o = mcp.call("create_job", &job).await.content;
    assert!(o.contains("only available in DataBrain's assistant"), "{o}");
    let asked = declines.approvals.load(Ordering::SeqCst);
    let o = agent.call("create_job", &job).await.content;
    assert!(o.contains("declined"), "{o}");
    assert_eq!(declines.approvals.load(Ordering::SeqCst), asked + 1, "the user was asked");
    assert!(f.ws.list_jobs().unwrap().is_empty());
}

/// "Ask AI" about a connection test error: the conversation is filed under a
/// connection, but the assistant must not connect to it (that could start a
/// sign-in), read its schema, or run tools.
#[tokio::test]
async fn no_database_questions_never_connect() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_openai(requests.clone()).await;
    let f = fixture(port, AiPolicy::default()).await;
    f.engine.disconnect(&f.conn);
    assert!(!f.engine.connected_ids().contains(&f.conn));
    let agent = Agent { engine: f.engine.clone(), hub: f.hub.clone(), secrets: f.secrets.clone(), max_steps: 8 };
    let host = Arc::new(Host { approvals: AtomicUsize::new(0), approve: true });
    let mut r = req(&f);
    r.message = "Why did the connection test fail? connection refused".into();
    r.context.no_database = true;
    agent.run(r, "r1".into(), host.clone(), Arc::new(Events::default()), Default::default()).await.unwrap();
    let reqs = requests.lock().clone();
    let system = reqs[0]["messages"][0]["content"].as_str().unwrap();
    assert!(!system.contains("main.orders"), "no schema in the prompt: {system}");
    assert!(reqs[0]["tools"].as_array().is_none_or(|t| t.is_empty()), "no tools offered");
    // The mock calls tools anyway: each one is refused.
    for q in &reqs[1..] {
        let last = q["messages"].as_array().unwrap().iter().rfind(|m| m["role"] == "tool").unwrap()["content"].as_str().unwrap().to_string();
        assert!(last.contains("tools are off"), "{last}");
    }
    assert_eq!(host.approvals.load(Ordering::SeqCst), 0);
    assert!(!f.engine.connected_ids().contains(&f.conn), "the connection was not opened");
}

/// A table missing from the index is read from the database after approval,
/// added to the index (keeping the rest), and described right away.
#[tokio::test]
async fn index_tables_adds_missing_tables_after_approval() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_openai(requests.clone()).await;
    let f = fixture(port, AiPolicy::default()).await;
    // The AI may use nothing on the connection.
    f.ws.kn_clear(&f.conn).unwrap();
    f.ws.ai_set_scope(&f.conn, &[]).unwrap();
    let ctx = |approve: bool| databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: f.ws.get_connection(&f.conn).unwrap(),
        session_id: Some("s".into()),
        caller: databrain_ai::Caller::Agent,
        host: Arc::new(Host { approvals: AtomicUsize::new(0), approve }),
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    let missing = ctx(true).call("describe_table", &json!({"table": "orders"})).await;
    assert!(missing.content.contains("index_tables"), "{}", missing.content);
    // Declined: nothing indexed.
    let no = ctx(false).call("index_tables", &json!({"tables": ["orders"]})).await;
    assert!(no.content.contains("declined"), "{}", no.content);
    assert_eq!(f.ws.ai_catalog(&f.conn).count().unwrap(), 0);
    // Approved: orders is indexed (a wrong name is reported), described at once.
    let c = ctx(true);
    let o = c.call("index_tables", &json!({"tables": ["orders", "nope_table"], "reason": "revenue question"})).await;
    assert!(o.content.contains("Indexed 1 of 2") && o.content.contains("country") && o.content.contains("nope_table: not indexed"), "{}", o.content);
    assert_eq!(f.ws.ai_catalog(&f.conn).count().unwrap(), 1);
    let d = c.call("describe_table", &json!({"table": "orders"})).await;
    assert!(d.content.contains("customer_id"), "{}", d.content);
    // Indexing another keeps the first.
    c.call("index_tables", &json!({"tables": ["main.customers"]})).await;
    assert_eq!(f.ws.ai_catalog(&f.conn).count().unwrap(), 2);
    assert!(f.ws.kn_state(&f.conn).unwrap().is_some_and(|s| s.objects == 2));
}

/// Offline, describe_table answers from what is cached (the tables kept
/// after the cache was cleared), says so, and doesn't wait on the server
/// again for every table.
#[tokio::test]
async fn describe_table_offline_answers_from_the_cache_without_waiting_each_time() {
    let f = fixture(1, AiPolicy::default()).await;
    let ctx = || databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: f.ws.get_connection(&f.conn).unwrap(),
        session_id: Some("s".into()),
        caller: databrain_ai::Caller::Agent,
        host: Arc::new(Host { approvals: AtomicUsize::new(0), approve: true }),
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    // The cache was cleared: both tables are kept for the AI (stale).
    f.ws.meta_clear(&f.conn).unwrap();
    // The database can't be opened (a folder where its file was; the
    // connection itself is unchanged).
    let db = std::path::PathBuf::from(f.ws.get_connection(&f.conn).unwrap().config.file_path.unwrap());
    let moved = db.with_extension("moved");
    // Closed first: Windows doesn't rename a file that is open, and the
    // pool may take a moment to let it go.
    f.engine.disconnect(&f.conn);
    let mut tries = 0;
    while let Err(e) = std::fs::rename(&db, &moved) {
        tries += 1;
        assert!(tries < 50, "{e}");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    std::fs::create_dir(&db).unwrap();
    let o = ctx().call("describe_table", &json!({"table": "orders"})).await;
    assert!(o.content.contains("customer_id") && o.content.contains("couldn't be reached") && o.content.contains("Not seen on the server"), "{}", o.content);
    // Back: within the minute the server isn't asked again (the answer is
    // still the cached one), so an offline turn waits once, not per table.
    std::fs::remove_dir(&db).unwrap();
    std::fs::rename(&moved, &db).unwrap();
    let o = ctx().call("describe_table", &json!({"table": "customers"})).await;
    assert!(o.content.contains("email") && o.content.contains("couldn't be reached"), "{}", o.content);
    let kept = f.ws.ai_catalog(&f.conn).get("customers").unwrap().unwrap();
    assert!(f.ws.ai_catalog(&f.conn).missing_since(&kept.schema, &kept.name).unwrap().is_some(), "not read from the server");
}

/// A bare name in several schemas is read from the one the AI's scope
/// allows (not the explorer cache's first); a database that can't be
/// reached is said as such, not "not available".
#[tokio::test]
async fn index_tables_resolves_by_scope_and_says_why_a_read_failed() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_openai(requests.clone()).await;
    let f = fixture(port, AiPolicy::default()).await;
    f.ws.kn_clear(&f.conn).unwrap();
    // `hr.orders` (seen in the explorer, shorter schema: the cache's first
    // pick for `orders`) is excluded; `main.orders` isn't.
    let o = |schema: &str| databrain_connector_core::DbObject {
        schema: schema.into(),
        name: "orders".into(),
        kind: databrain_connector_core::ObjectKind::Table,
        comment: None,
        row_estimate: None,
    };
    f.ws.meta_add_objects(&f.conn, &[o("hr"), o("main")]).unwrap();
    f.ws.ai_put_rule(&f.conn, &databrain_workspace::ScopeRule { schema: "hr".into(), table: String::new(), allow: false }).unwrap();
    let cancel = Default::default();
    let r = databrain_ai::knowledge::index_tables(&f.engine, &f.conn, &["orders".into()], &cancel).await.unwrap();
    let got = r[0].1.as_ref().map(|o| format!("{}.{}", o.schema, o.name));
    assert_eq!(got.as_deref(), Ok("main.orders"));
    // Only the excluded one: refused, in the words for a missing table.
    let r = databrain_ai::knowledge::index_tables(&f.engine, &f.conn, &["hr.orders".into()], &cancel).await.unwrap();
    assert!(r[0].1.as_ref().unwrap_err().contains("not available"), "{:?}", r[0].1);

    // The database can't be opened (a folder where its file was).
    let mut p = f.ws.get_connection(&f.conn).unwrap();
    let broken = std::env::temp_dir().join(format!("databrain-ai-broken-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&broken).unwrap();
    p.config.file_path = Some(broken.to_string_lossy().into());
    f.ws.save_connection(p).unwrap();
    f.engine.disconnect(&f.conn);
    let r = databrain_ai::knowledge::index_tables(&f.engine, &f.conn, &["main.customers".into()], &cancel).await.unwrap();
    let e = r[0].1.as_ref().unwrap_err();
    assert!(e.starts_with("could not read `main.customers`") && !e.contains("not available"), "{e}");
    let _ = std::fs::remove_dir_all(&broken);
}

/// Joins written down in a document (or said by the user) are recorded
/// against the knowledge index: real tables, real columns. The assistant's
/// wait for review unless notes are saved directly; an MCP client's are
/// marked as such; a join the user rejected is not recorded again.
#[tokio::test]
async fn documented_joins_are_checked_reviewed_and_used() {
    let f = fixture(1, AiPolicy::default()).await;
    let ctx = databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: f.ws.get_connection(&f.conn).unwrap(),
        session_id: Some("s".into()),
        caller: databrain_ai::Caller::Agent,
        host: Arc::new(Host { approvals: AtomicUsize::new(0), approve: true }),
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    let join = |left: &str, lc: &[&str], right: &str, rc: &[&str], source: &str| json!({"left_table": left, "left_columns": lc, "right_table": right, "right_columns": rc, "source": source});
    // Checked: tables in the index, columns that exist, a source, matching sides.
    let o = ctx.call("add_knowledge_join", &join("orders", &["nope"], "customers", &["id"], "spec")).await;
    assert!(o.content.contains("has no column `nope`") && o.content.contains("customer_id"), "{}", o.content);
    let o = ctx.call("add_knowledge_join", &join("invoices", &["id"], "customers", &["id"], "spec")).await;
    assert!(o.content.contains("not available to the AI"), "{}", o.content);
    let o = ctx.call("add_knowledge_join", &join("orders", &["country"], "customers", &["name"], " ")).await;
    assert!(o.content.contains("source"), "{}", o.content);
    let o = ctx.call("add_knowledge_join", &join("orders", &["country", "id"], "customers", &["name"], "spec")).await;
    assert!(o.content.contains("same number of columns"), "{}", o.content);

    // Recorded (columns in any case), waiting for the user.
    let o = ctx.call("add_knowledge_join", &join("orders", &["COUNTRY"], "customers", &["Name"], "Shop data dictionary")).await;
    assert!(o.content.contains("main.orders.country = main.customers.name") && o.content.contains("review"), "{}", o.content);
    let o = ctx.call("describe_table", &json!({"table": "customers"})).await;
    assert!(!o.content.contains("documented"), "not given before review: {}", o.content);
    let j = f.ws.learned_joins(&f.conn).unwrap().into_iter().find(|j| j.documented.is_some()).unwrap();
    let doc = j.documented.clone().unwrap();
    assert_eq!((doc.by.as_str(), doc.state), ("ai", databrain_workspace::DocState::Proposed));
    // Approved: describe_table and find_join_path use it, with its source, with no query seen.
    f.ws.review_documented_join(j.id, true).unwrap();
    let o = ctx.call("describe_table", &json!({"table": "customers"})).await;
    assert!(o.content.contains("documented (Shop data dictionary)"), "{}", o.content);
    let o = ctx.call("find_join_path", &json!({"from": "orders", "to": "customers"})).await;
    assert!(o.content.contains("main.orders.country = main.customers.name  -- documented (Shop data dictionary)"), "{}", o.content);

    // Rejected by the user: not recorded again.
    f.ws.set_join_status(j.id, databrain_workspace::JoinStatus::Rejected).unwrap();
    let o = ctx.call("add_knowledge_join", &join("customers", &["name"], "orders", &["country"], "another doc")).await;
    assert!(o.content.contains("rejected"), "{}", o.content);

    // An MCP client on a connection that saves AI notes directly.
    let mut p = f.ws.get_connection(&f.conn).unwrap();
    p.ai_policy.auto_approve_notes = true;
    p.ai_policy.mcp_enabled = true;
    let p = f.ws.save_connection(p).unwrap();
    let mcp = databrain_ai::ToolContext { caller: databrain_ai::Caller::Mcp, profile: p, ..ctx };
    let o = mcp.call("add_knowledge_join", &join("orders", &["id"], "customers", &["id"], "the user")).await;
    assert!(o.content.contains("use it now"), "{}", o.content);
    let j = f.ws.learned_joins(&f.conn).unwrap().into_iter().find(|j| j.left_columns == ["id"]).unwrap();
    let doc = j.documented.unwrap();
    assert_eq!((doc.by.as_str(), doc.state, doc.source.as_str()), ("mcp", databrain_workspace::DocState::Approved, "the user"));
}

/// A reply with no text and no tool calls (a provider blocking it) is not
/// saved, the user is told why, and the conversation goes on. An empty turn
/// saved by an older version is left out of what is sent.
#[tokio::test]
async fn an_empty_reply_does_not_break_the_conversation() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_server(requests.clone(), |req| {
        let msgs = req["messages"].as_array().cloned().unwrap_or_default();
        let last = msgs.last().and_then(|m| m["content"].as_str()).unwrap_or("").to_string();
        if last.starts_with("blocked") {
            sse(&[json!({"choices": [{"delta": {}, "finish_reason": "content_filter"}]})])
        } else {
            sse(&[json!({"choices": [{"delta": {"content": "Fine."}, "finish_reason": "stop"}]})])
        }
    })
    .await;
    let f = fixture(port, AiPolicy::default()).await;
    let agent = Agent { engine: f.engine.clone(), hub: f.hub.clone(), secrets: f.secrets.clone(), max_steps: 8 };
    let host = Arc::new(Host { approvals: AtomicUsize::new(0), approve: true });
    let mut r = req(&f);
    r.message = "blocked question".into();
    let events = Arc::new(Events::default());
    let e = agent.run(r.clone(), "r1".into(), host.clone(), events.clone(), Default::default()).await.unwrap_err();
    assert!(e.to_string().contains("content_filter"), "{e}");
    let sid = f.ws.list_ai_sessions(Some(&f.conn), 10).unwrap()[0].id.clone();
    let saved = f.ws.list_ai_messages(&sid).unwrap();
    assert_eq!(saved.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(), ["user"], "the empty reply was not saved");
    // An empty turn an older version saved.
    f.ws.add_ai_message(&sid, "assistant", &json!({"role": "assistant", "text": ""}), (None, None)).unwrap();
    r.session_id = Some(sid.clone());
    r.message = "next question".into();
    let text = agent.run(r, "r2".into(), host, events, Default::default()).await.unwrap();
    assert_eq!(text, "Fine.");
    let sent = requests.lock().last().cloned().unwrap();
    let roles: Vec<&str> = sent["messages"].as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["system", "user", "user"], "{sent}");
}

/// Every tool that reads table facts sees only what the AI scope allows: a
/// table excluded by the user reads as missing, in the same words as one
/// that doesn't exist; an allowed one answers.
#[tokio::test]
async fn ai_tools_see_only_the_tables_the_scope_allows() {
    let f = fixture(1, AiPolicy { share_sample_values: true, ..Default::default() }).await;
    f.ws.ai_put_rule(&f.conn, &databrain_workspace::ScopeRule { schema: "main".into(), table: "customers".into(), allow: false }).unwrap();
    let ctx = databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: f.ws.get_connection(&f.conn).unwrap(),
        session_id: Some("s".into()),
        caller: databrain_ai::Caller::Agent,
        host: Arc::new(Host { approvals: AtomicUsize::new(0), approve: true }),
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    let missing = |c: &str| c.starts_with("ERROR") && c.contains("not available to the AI");
    // describe_table
    let o = ctx.call("describe_table", &json!({"table": "orders"})).await;
    assert!(o.content.contains("customer_id") && !o.content.starts_with("ERROR"), "{}", o.content);
    let o = ctx.call("describe_table", &json!({"table": "customers"})).await;
    assert!(missing(&o.content), "{}", o.content);
    let o = ctx.call("describe_table", &json!({"table": "no_such_table"})).await;
    assert!(missing(&o.content), "{}", o.content);
    // list_tables
    let o = ctx.call("list_tables", &json!({})).await;
    assert!(o.content.contains("main.orders") && !o.content.contains("customers"), "{}", o.content);
    // search_schema
    let o = ctx.call("search_schema", &json!({"query": "customers email name"})).await;
    assert!(!o.content.contains("main.customers"), "{}", o.content);
    let o = ctx.call("search_schema", &json!({"query": "orders amount country"})).await;
    assert!(o.content.contains("main.orders"), "{}", o.content);
    // get_sample_rows
    let o = ctx.call("get_sample_rows", &json!({"table": "orders"})).await;
    assert!(!o.content.starts_with("ERROR"), "{}", o.content);
    let o = ctx.call("get_sample_rows", &json!({"table": "customers"})).await;
    assert!(missing(&o.content), "{}", o.content);
    // find_join_path
    let o = ctx.call("find_join_path", &json!({"from": "orders", "to": "customers"})).await;
    assert!(missing(&o.content), "{}", o.content);
    // add_knowledge_join
    let j = json!({"left_table": "orders", "left_columns": ["customer_id"], "right_table": "customers", "right_columns": ["id"], "source": "spec"});
    let o = ctx.call("add_knowledge_join", &j).await;
    assert!(missing(&o.content), "{}", o.content);
    // Notes: one about an excluded table isn't listed, and the AI can't probe
    // for one by targeting it.
    f.ws.kn_save_note(databrain_workspace::KnNote {
        id: String::new(),
        connection_id: f.conn.clone(),
        target: Some("main.orders & main.customers".into()),
        body: "orders.customer_id joins customers.id".into(),
        author: "user".into(),
        status: databrain_workspace::NoteStatus::Approved,
        created_at: 0,
        replaces: None,
    })
    .unwrap();
    let o = ctx.call("list_knowledge_notes", &json!({})).await;
    assert!(!o.content.contains("customers"), "{}", o.content);
    let o = ctx.call("add_knowledge_note", &json!({"note": "x", "target": "main.customers"})).await;
    assert!(missing(&o.content), "{}", o.content);
    let o = ctx.call("add_knowledge_note", &json!({"note": "x", "target": "main.no_such"})).await;
    assert!(missing(&o.content), "{}", o.content);
    // index_tables can't re-allow what the user excluded (approved or not).
    let o = ctx.call("index_tables", &json!({"tables": ["main.customers"]})).await;
    assert!(o.content.contains("not available to the AI") && o.content.contains("Indexed 0"), "{}", o.content);
    assert!(f.ws.ai_excluded(&f.conn, "main", "customers").unwrap());
    let o = ctx.call("describe_table", &json!({"table": "customers"})).await;
    assert!(missing(&o.content), "{}", o.content);
    // Allowed again: answered.
    f.ws.ai_delete_rule(&f.conn, "main", "customers").unwrap();
    let o = ctx.call("describe_table", &json!({"table": "customers"})).await;
    assert!(o.content.contains("email"), "{}", o.content);
}

// ------------------------------------------------------------------ each connection's own rules, wherever it is reached from

/// The result in the grid, for `query_result` / `result_summary`.
struct Grid(String);
#[async_trait::async_trait]
impl ToolHost for Grid {
    async fn approve(&self, _tool: &str, _summary: &str, detail: &Value) -> Option<Value> {
        Some(detail.clone())
    }
    fn current_result(&self) -> Option<String> {
        Some(self.0.clone())
    }
}

/// A connection's AI settings hold when it is reached from another
/// connection's conversation, through the grid's current result, or through
/// a job: allowed providers, "share metadata", AI off.
#[tokio::test]
async fn a_connections_rules_hold_wherever_it_is_reached_from() {
    let f = fixture(1, AiPolicy { run_query: RunQueryPolicy::AutoRead, share_result_rows: true, ..Default::default() }).await;
    let profile = f.ws.get_connection(&f.conn).unwrap();
    let other = |name: &str, policy: AiPolicy| {
        f.ws.save_connection(ConnectionProfile { id: String::new(), name: name.into(), ai_policy: policy, ..profile.clone() }).unwrap()
    };
    let auto = || AiPolicy { run_query: RunQueryPolicy::AutoRead, ..Default::default() };
    other("Local only", AiPolicy { allowed_providers: vec!["local-model".into()], ..auto() });
    let copy = other("Shop copy", auto());
    let closed = other("Closed", AiPolicy { ai_enabled: false, ..Default::default() });
    let ctx = |provider: &str, host: Arc<dyn ToolHost>| databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: profile.clone(),
        session_id: Some("s".into()),
        caller: databrain_ai::Caller::Agent,
        host,
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: Some(provider.into()),
        trace: None,
    };
    let yes = || -> Arc<dyn ToolHost> { Arc::new(Host { approvals: AtomicUsize::new(0), approve: true }) };

    // Allowed providers: a conversation on another provider can't read the
    // connection's tables or data through the `connection` argument.
    let cloud = ctx("cloud", yes());
    for (tool, args) in [
        ("run_query", json!({"sql": "select count(*) n from customers", "connection": "Local only"})),
        ("describe_table", json!({"table": "orders", "connection": "Local only"})),
        ("list_tables", json!({"connection": "Local only"})),
        ("search_schema", json!({"query": "orders", "connection": "Local only"})),
    ] {
        let o = cloud.call(tool, &args).await.content;
        assert!(o.starts_with("ERROR") && o.contains("doesn't allow this conversation's AI provider"), "{tool}: {o}");
    }
    // The provider it allows, and connections without a list, work.
    let o = ctx("local-model", yes()).call("run_query", &json!({"sql": "select count(*) n from customers", "connection": "Local only"})).await.content;
    assert!(o.contains("returned 1 rows"), "{o}");
    let o = cloud.call("run_query", &json!({"sql": "select count(*) n from customers", "connection": "Shop copy"})).await.content;
    assert!(o.contains("returned 1 rows"), "{o}");

    // Reads the assistant runs are capped by a trailing LIMIT, not a
    // subquery: unnamed and repeated columns, and two statements, run.
    let o = cloud
        .call("run_query", &json!({"sql": "select c.id, o.id, count(*) from customers c join orders o on o.customer_id = c.id group by 1, 2"}))
        .await
        .content;
    assert!(o.contains("returned 3 rows"), "{o}");
    let o = cloud.call("run_query", &json!({"sql": "select 1 as a; select 2 as b"})).await.content;
    assert!(o.contains("Statement 1 returned 1 rows") && o.contains("Statement 2 returned 1 rows"), "{o}");

    // "Share metadata" off: describe_table gives the name only, index_tables is refused.
    let mut names_only = profile.clone();
    names_only.ai_policy.share_metadata = false;
    let names_only = f.ws.save_connection(names_only).unwrap();
    let hidden = databrain_ai::ToolContext { profile: names_only, ..ctx("cloud", yes()) };
    let o = hidden.call("describe_table", &json!({"table": "orders"})).await.content;
    assert!(o.contains("metadata sharing disabled") && !o.contains("customer_id") && !o.contains("amount"), "{o}");
    let o = hidden.call("index_tables", &json!({"tables": ["main.orders"]})).await.content;
    assert!(o.starts_with("ERROR") && o.contains("metadata is disabled"), "{o}");
    f.ws.save_connection(profile.clone()).unwrap();
    assert!(cloud.call("describe_table", &json!({"table": "orders"})).await.content.contains("customer_id"), "shared again");

    // The grid's current result comes from a connection with AI off: it is
    // not summarised and not aggregated.
    let r = RunRequest {
        connection_id: closed.id.clone(),
        tab_id: uuid::Uuid::new_v4().to_string(),
        sql: "select name, email from customers".into(),
        base_offset: 0,
        row_limit: None,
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
    let rid = f.engine.run_and_wait(&f.hub, r, None).await.unwrap()[0].result.as_ref().unwrap().id.clone();
    let grid = ctx("cloud", Arc::new(Grid(rid.clone())));
    for (tool, args) in [("query_result", json!({"result_id": rid, "sql": "select count(*) from result"})), ("result_summary", json!({"result_id": rid}))] {
        let o = grid.call(tool, &args).await.content;
        assert!(o.starts_with("ERROR") && o.contains("AI is disabled"), "{tool}: {o}");
    }

    // Jobs: one whose step is on a connection the assistant may not work on
    // is not listed or read, and its steps no longer pass the review a run makes.
    let c = ctx("cloud", yes());
    let o = c
        .call("create_job", &json!({"name": "Count customers", "steps": [{"name": "customer_count", "action": "query", "connection": "Shop copy", "sql": "select count(*) n from customers"}]}))
        .await
        .content;
    assert!(o.contains("Created job"), "{o}");
    assert!(c.call("list_jobs", &json!({})).await.content.contains("Count customers"));
    let job = f.ws.get_job(&f.ws.list_jobs().unwrap()[0].id).unwrap();
    assert!(databrain_ai::jobs::review_step(&f.engine, &job.nodes[0]).is_ok());
    // A load that copies rows out of a connection that doesn't share its
    // rows (Shop copy) needs the user's own approval, with the reason; one
    // from a connection that shares them (Shop) is an ordinary approval.
    other("Scratch", AiPolicy { allow_write: true, ..Default::default() });
    let copy_job = |name: &str, step: &str, from: &str| {
        json!({"name": name, "steps": [
            {"name": step, "action": "query", "connection": from, "sql": "select name from customers"},
            {"name": format!("{step}_saved"), "action": "load", "after": [step], "target_connection": "Scratch", "target_table": "names"}
        ]})
    };
    for (name, step, from, asks_the_user) in [("Copy private", "private_names", "Shop copy", true), ("Copy shared", "shared_names", "Shop", false)] {
        let o = c.call("create_job", &copy_job(name, step, from)).await.content;
        assert!(o.contains("Created job"), "{o}");
        let id = f.ws.list_jobs().unwrap().into_iter().find(|j| j.name == name).unwrap().id;
        let reasons = databrain_ai::jobs::review(&f.engine, &f.ws.get_job(&id).unwrap(), &[]).unwrap();
        assert_eq!(reasons.iter().any(|r| r.contains("copies rows from \"Shop copy\" into \"Scratch\"")), asks_the_user, "{name}: {reasons:?}");
        f.ws.delete_job(&id).unwrap();
    }
    f.ws.save_connection(ConnectionProfile { ai_policy: AiPolicy { ai_enabled: false, ..Default::default() }, ..copy.clone() }).unwrap();
    assert_eq!(c.call("list_jobs", &json!({})).await.content, "No jobs.");
    let o = c.call("get_job", &json!({"job": "Count customers"})).await.content;
    assert!(o.starts_with("ERROR") && o.contains("no job") && !o.contains("select count"), "{o}");
    let e = databrain_ai::jobs::review_step(&f.engine, &job.nodes[0]).unwrap_err().to_string();
    assert!(e.contains("AI is disabled"), "{e}");
    // Shared with the assistant, not with MCP: an MCP client doesn't see it either.
    f.ws.save_connection(copy.clone()).unwrap();
    let mcp = databrain_ai::ToolContext { caller: databrain_ai::Caller::Mcp, provider_id: None, ..ctx("cloud", yes()) };
    assert_eq!(mcp.call("list_jobs", &json!({})).await.content, "No jobs.");

    // Notes: a long one is refused; one the assistant wrote is marked as its own when given back.
    let o = c.call("add_knowledge_note", &json!({"note": "x".repeat(601)})).await.content;
    assert!(o.starts_with("ERROR") && o.contains("601 characters"), "{o}");

    // A conversation begun on a connection that only allows another
    // provider can't be continued here: its history would go to this one.
    let session = |conn: &str, provider: &str| {
        f.ws.save_ai_session(databrain_workspace::AiSessionRecord {
            id: String::new(),
            title: "t".into(),
            connection_id: Some(conn.into()),
            provider_id: Some(provider.into()),
            model: None,
            created_at: 0,
            updated_at: 0,
        })
        .unwrap()
        .id
    };
    let local_only = f.ws.list_connections().unwrap().into_iter().find(|p| p.name == "Local only").unwrap().id;
    let agent = Agent { engine: f.engine.clone(), hub: f.hub.clone(), secrets: f.secrets.clone(), max_steps: 2 };
    let turn = |sid: String| {
        let r = AgentRequest { session_id: Some(sid), ..req(&f) };
        agent.run(r, "run".into(), yes(), Arc::new(Events::default()), Default::default())
    };
    let e = turn(session(&local_only, &f.provider)).await.unwrap_err().to_string();
    assert!(e.contains("began on \"Local only\""), "{e}");
    // One begun on a connection without such a list goes on (to the provider: nothing listens on the fixture's port).
    let e = turn(session(&copy.id, &f.provider)).await.unwrap_err().to_string();
    assert!(!e.contains("began on") && !e.contains("another AI provider"), "{e}");
    // Continued with another provider than it ran on: its history may hold
    // rows of any connection it reached, so a connection refusing the new
    // provider stops it.
    let switched = session(&copy.id, "an-earlier-provider");
    let e = turn(switched.clone()).await.unwrap_err().to_string();
    assert!(e.contains("ran on another AI provider") && e.contains("\"Local only\""), "{e}");
    assert_eq!(f.ws.get_ai_session(&switched).unwrap().provider_id.as_deref(), Some("an-earlier-provider"), "unchanged");
    // With no connection refusing it, the conversation goes on with the new provider.
    let mut lo = f.ws.get_connection(&local_only).unwrap();
    lo.ai_policy.allowed_providers.clear();
    f.ws.save_connection(lo).unwrap();
    let e = turn(switched.clone()).await.unwrap_err().to_string();
    assert!(!e.contains("another AI provider"), "{e}");
    assert_eq!(f.ws.get_ai_session(&switched).unwrap().provider_id.as_deref(), Some(f.provider.as_str()));
}

/// What the policy says only the user may approve (a function that could
/// write where the AI may not) reaches the app marked `only_user`, so its
/// Auto-approve leaves it to a click; an ordinary approval isn't marked.
#[tokio::test]
async fn approvals_only_the_user_may_give_are_marked() {
    struct Recorder(Mutex<Vec<Value>>);
    #[async_trait::async_trait]
    impl ToolHost for Recorder {
        async fn approve(&self, _tool: &str, _summary: &str, detail: &Value) -> Option<Value> {
            self.0.lock().push(detail.clone());
            None
        }
    }
    let f = fixture(1, AiPolicy::default()).await;
    let host = Arc::new(Recorder(Mutex::new(vec![])));
    let ctx = databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: f.ws.get_connection(&f.conn).unwrap(),
        session_id: Some("s".into()),
        caller: databrain_ai::Caller::Agent,
        host: host.clone(),
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    ctx.call("run_query", &json!({"sql": "select write_fn()"})).await;
    ctx.call("run_query", &json!({"sql": "select count(*) from orders"})).await;
    let asked = host.0.lock().clone();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert_eq!(asked[0]["only_user"], json!(true), "{:?}", asked[0]);
    assert!(asked[1].get("only_user").is_none(), "{:?}", asked[1]);
    // The connection is named by id too (names aren't unique).
    assert_eq!(asked[1]["connection_id"], json!(f.conn));
}

/// run_job's approval covers the jobs that run after it: what they change
/// is listed, a follower whose steps the AI rules refuse is said to not run,
/// and followers the assistant can't see are counted (not named) as possibly
/// changing data. A run of chosen steps starts no followers: none listed.
#[tokio::test]
async fn run_job_approval_covers_the_jobs_after_it() {
    struct Recorder(Mutex<Vec<Value>>);
    #[async_trait::async_trait]
    impl ToolHost for Recorder {
        async fn approve(&self, _tool: &str, _summary: &str, detail: &Value) -> Option<Value> {
            self.0.lock().push(detail.clone());
            None
        }
    }
    let f = fixture(1, AiPolicy::default()).await;
    let profile = f.ws.get_connection(&f.conn).unwrap();
    let hidden_conn =
        f.ws.save_connection(ConnectionProfile {
            id: String::new(),
            name: "Hidden".into(),
            ai_policy: AiPolicy { ai_enabled: false, ..AiPolicy::default() },
            ..profile.clone()
        })
        .unwrap()
        .id;
    let job = |name: &str, after: &[&str], nodes: Value, edges: Value| -> databrain_workspace::Job {
        let mut j: databrain_workspace::Job = serde_json::from_value(json!({"name": name, "nodes": nodes, "edges": edges})).unwrap();
        j.schedule.after_jobs = after.iter().map(|s| s.to_string()).collect();
        f.ws.save_job(j).unwrap()
    };
    let lead = job("Lead", &[], json!([{"id": "a", "name": "lead_rows", "kind": "query", "connection_id": f.conn, "sql": "select 1 as x"}]), json!([]));
    let next = job(
        "Next",
        &[&lead.id],
        json!([
            {"id": "b", "name": "next_rows", "kind": "query", "connection_id": f.conn, "sql": "select 2 as y"},
            {"id": "c", "name": "next_file", "kind": "export", "sql": "select * from results.next_rows"}
        ]),
        json!([{"from": "b", "to": "c"}]),
    );
    job("Writes", &[&next.id], json!([{"id": "d", "name": "next_delete", "kind": "query", "connection_id": f.conn, "sql": "delete from orders"}]), json!([]));
    job("Secret one", &[&lead.id], json!([{"id": "e", "name": "secret_rows", "kind": "query", "connection_id": hidden_conn, "sql": "select 3"}]), json!([]));
    let host = Arc::new(Recorder(Mutex::new(vec![])));
    let ctx = databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile,
        session_id: Some("s".into()),
        caller: databrain_ai::Caller::Agent,
        host: host.clone(),
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    ctx.call("run_job", &json!({"job": "Lead"})).await;
    let asked = host.0.lock().clone();
    assert_eq!(asked.len(), 1, "{asked:?}");
    let p = asked[0]["preview"].as_str().unwrap();
    assert!(p.contains("these jobs run after it, under the same AI rules: \"Next\", \"Writes\", 1 other job(s) the assistant can't see"), "{p}");
    // A query that isn't a plain read counts as changing data, also in a follower.
    assert!(p.contains("job \"Next\": next_file writes a csv file"), "{p}");
    assert!(p.contains("job \"Writes\": next_delete may change data on"), "{p}");
    assert!(p.contains("1 other job(s) (not shown) also run and may change data"), "{p}");
    // A refused step fails while its job still runs: said per step.
    assert!(
        p.contains("job \"Writes\" runs, but its") && p.contains("step next_delete") && p.contains("so that step fails (its other steps still run)"),
        "{p}"
    );
    assert!(!p.contains("Secret one") && !p.contains("secret_rows"), "a hidden job isn't named: {p}");

    // Only some steps: no followers start, none listed; it only reads.
    ctx.call("run_job", &json!({"job": "Lead", "steps": ["lead_rows"]})).await;
    let asked = host.0.lock().clone();
    let p = asked[1]["preview"].as_str().unwrap();
    assert!(p.contains("It only reads data.") && !p.contains("run after it") && !p.contains("Next"), "{p}");
    // A job whose own query writes (where the assistant may write): not "It only reads data".
    let writable =
        f.ws.save_connection(ConnectionProfile {
            id: String::new(),
            name: "Writable".into(),
            ai_policy: AiPolicy { allow_write: true, ..AiPolicy::default() },
            ..f.ws.get_connection(&f.conn).unwrap()
        })
        .unwrap()
        .id;
    job(
        "Own write",
        &[],
        json!([{"id": "w", "name": "own_delete", "kind": "query", "connection_id": writable, "sql": "delete from orders where 1 = 0"}]),
        json!([]),
    );
    ctx.call("run_job", &json!({"job": "Own write"})).await;
    let asked = host.0.lock().clone();
    let p = asked.last().unwrap()["preview"].as_str().unwrap();
    assert!(!p.contains("It only reads data.") && p.contains("own_delete may change data on"), "{p}");
}

/// A host whose editor holds `0` (what the UI answers to `get_editor`).
struct EditorHost(Value);
#[async_trait::async_trait]
impl ToolHost for EditorHost {
    async fn approve(&self, _tool: &str, _summary: &str, _detail: &Value) -> Option<Value> {
        None
    }
    async fn editor_state(&self) -> Option<Value> {
        Some(self.0.clone())
    }
}

/// Docs/design/combined-phase3.md §0: a combined statement's parts name
/// other connections, whose SQL goes to the AI only when each of them
/// allows it and the provider: for ghost text, the chat's editor context
/// and `get_editor`, allowed and refused.
#[tokio::test]
async fn combined_statements_reach_the_ai_only_when_every_part_allows_it() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_server(requests.clone(), |_| {
        sse(&[
            json!({"choices": [{"delta": {"content": "FROM a"}, "finish_reason": "stop"}]}),
            json!({"choices": [], "usage": {"prompt_tokens": 9, "completion_tokens": 2}}),
        ])
    })
    .await;
    let f = fixture(port, AiPolicy::default()).await;
    let profile = f.ws.get_connection(&f.conn).unwrap();
    let other = |name: &str, policy: AiPolicy| {
        f.ws.save_connection(ConnectionProfile { id: String::new(), name: name.into(), ai_policy: policy, ..profile.clone() }).unwrap()
    };
    other("Shop copy", AiPolicy::default());
    other("Payroll", AiPolicy { ai_enabled: false, ..Default::default() });
    other("Local only", AiPolicy { allowed_providers: vec!["local-model".into()], ..Default::default() });
    let sent = || requests.lock().iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n");

    // Ghost text.
    let ghost = |prefix: &str| databrain_ai::ghost::GhostRequest {
        connection_id: f.conn.clone(),
        provider_id: Some(f.provider.clone()),
        model: None,
        exact_model: false,
        prefix: prefix.into(),
        suffix: String::new(),
    };
    let complete = |r: databrain_ai::ghost::GhostRequest| {
        let (ws, secrets) = (f.ws.clone(), f.secrets.clone());
        async move { databrain_ai::ghost::complete(&ws, secrets, &r, &Default::default()).await }
    };
    let ok = complete(ghost("with a as (@\"Shop copy\" select id from orders) select * ")).await.unwrap();
    assert_eq!(ok, "FROM a");
    assert!(sent().contains("Shop copy"));
    for (prefix, why) in [
        ("with a as (@Shop select 1), p as (@Payroll select salary from staff) select * ", "the AI is off"),
        ("with a as (@\"Local only\" select secret from t) select * ", "doesn't allow this AI provider"),
        // A second combined statement in the window.
        ("with p as (@Payroll select salary from staff) select * from p;\nwith a as (@Shop select 1) select * ", "the AI is off"),
        // The window starts after the WITH.
        ("1), p as (@Shop select salary from staff) select * from p ", "without the start of the statement"),
        ("with a as (@Nobody select 1) select * ", "can't be read"),
    ] {
        let before = requests.lock().len();
        let e = complete(ghost(prefix)).await.unwrap_err();
        assert!(matches!(e, databrain_ai::AiError::Policy(_)) && e.to_string().contains(why), "{prefix}: {e}");
        assert_eq!(requests.lock().len(), before, "nothing sent for {prefix}");
    }
    assert!(!sent().contains("salary") && !sent().contains("secret"));

    // The chat's editor context: what doesn't pass is left out, and the model is told.
    let agent = Agent { engine: f.engine.clone(), hub: f.hub.clone(), secrets: f.secrets.clone(), max_steps: 2 };
    let host = Arc::new(Host { approvals: AtomicUsize::new(0), approve: false });
    let ask = |context: UiContext| AgentRequest { message: "what does this do?".into(), mode: Mode::Explain, context, ..req(&f) };
    let closed = "with p as (@Payroll select salary from staff) select * from p";
    let fine = "with a as (@\"Shop copy\" select id from orders) select count(*) from a";
    requests.lock().clear();
    let context = UiContext { editor_sql: Some(format!("{fine};\n{closed}")), selection: Some(fine.into()), ..Default::default() };
    agent.run(ask(context), "r1".into(), host.clone(), Arc::new(Events::default()), Default::default()).await.unwrap();
    let s = sent();
    assert!(!s.contains("salary") && s.contains("select id from orders"), "{s}");
    assert!(s.contains("Left out of this context: the editor's SQL") && !s.contains("the selected SQL ("), "{s}");
    requests.lock().clear();
    let context = UiContext { editor_sql: Some(fine.into()), ..Default::default() };
    agent.run(ask(context), "r2".into(), host.clone(), Arc::new(Events::default()), Default::default()).await.unwrap();
    let s = sent();
    assert!(s.contains("select count(*) from a") && !s.contains("Left out"), "{s}");

    // get_editor.
    let ctx = |sql: &str, provider: &str| databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: profile.clone(),
        session_id: Some("s".into()),
        caller: databrain_ai::Caller::Agent,
        host: Arc::new(EditorHost(json!({"sql": sql, "selection": null}))),
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: Some(provider.into()),
        trace: None,
    };
    let o = ctx(fine, "cloud").call("get_editor", &json!({})).await.content;
    assert!(o.contains("select id from orders"), "{o}");
    for (sql, provider) in
        [(closed, "cloud"), ("with l as (@\"Local only\" select 1) select * from l", "cloud"), ("1), p as (@Shop select 1) select 2", "cloud")]
    {
        let o = ctx(sql, provider).call("get_editor", &json!({})).await.content;
        assert!(o.starts_with("ERROR") && o.contains("the editor can't be read here") && !o.contains("select 1"), "{sql}: {o}");
    }
    let o = ctx("with l as (@\"Local only\" select 1) select * from l", "local-model").call("get_editor", &json!({})).await.content;
    assert!(o.contains("select 1"), "{o}");
}

// ------------------------------------------------------------------ running queries

const SLOW: &str = "with recursive c(x) as (select 1 union all select x+1 from c) select count(*) from c";

/// Another SQLite connection of the fixture's workspace, with `policy`.
fn other_connection(f: &Fixture, name: &str, policy: AiPolicy) -> String {
    let db = f._dir.0.join(format!("{name}.db"));
    rusqlite::Connection::open(&db).unwrap().execute_batch("create table t(x integer);").unwrap();
    let mut cfg = ConnectionConfig::new(ConnectorKind::Sqlite, AuthMethod::None);
    cfg.file_path = Some(db.to_string_lossy().into());
    f.ws.save_connection(ConnectionProfile {
        id: String::new(),
        name: name.into(),
        config: cfg,
        color: None,
        env: EnvTag::Dev,
        folder_id: None,
        has_secret: false,
        ai_policy: policy,
        created_at: 0,
        updated_at: 0,
    })
    .unwrap()
    .id
}

/// Start a slow run on `conn` with run key `key`, as `origin` would.
fn start_slow(f: &Fixture, conn: &str, key: &str, origin: Origin, sql: &str) -> String {
    let r = f
        .engine
        .run(RunRequest {
            connection_id: conn.into(),
            tab_id: key.into(),
            sql: sql.into(),
            base_offset: 0,
            row_limit: None,
            confirmed: true,
            origin,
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
    match r {
        databrain_query_engine::RunResponse::Started { job_id, .. } => job_id,
        other => panic!("{other:?}"),
    }
}

/// Stops every run of the engine when the test ends, passed or failed: an
/// endless query left running would keep the test's runtime from ending
/// (and hide the failure).
struct StopAll(Arc<QueryEngine>);
impl Drop for StopAll {
    fn drop(&mut self) {
        for r in self.0.running() {
            self.0.cancel(&r.id);
        }
    }
}

async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..3000 {
        if ok() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("{what}");
}

fn scope(f: &Fixture, caller: databrain_ai::Caller, session: Option<&str>) -> databrain_ai::tools::RunningScope {
    databrain_ai::tools::RunningScope {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        caller,
        session_id: session.map(str::to_string),
        provider_id: None,
        host: Arc::new(Host { approvals: AtomicUsize::new(0), approve: false }),
        cancel: Default::default(),
    }
}

/// What the assistant sees of running queries (over MCP and in a chat), and
/// which it may stop: an assistant's in this process, never the user's, a
/// job step's or one on a connection it may not use.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_assistant_sees_and_stops_running_queries() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_openai(requests).await;
    // Customers may not be read by the assistant.
    let f = fixture(port, AiPolicy { mcp_enabled: true, read_deny: vec!["customers".into()], ..Default::default() }).await;
    let _stop = StopAll(f.engine.clone());
    let secret = other_connection(&f, "Secret", AiPolicy { ai_enabled: false, ..Default::default() });
    let internal = other_connection(&f, "Internal", AiPolicy { mcp_enabled: false, ..Default::default() });
    let user = start_slow(&f, &f.conn, "tab-1", Origin::User, &format!("{SLOW} -- the user's literal 'a@x.io'"));
    // MCP's own, waited on as its tool call would: once its statement has
    // started, the stop's reason is its outcome and its history row's error.
    let mut events = f.hub.subscribe();
    let mcp_run = {
        let (engine, hub, conn) = (f.engine.clone(), f.hub.clone(), f.conn.clone());
        tokio::spawn(async move {
            let req = RunRequest {
                connection_id: conn,
                tab_id: "ai:mcp".into(),
                sql: SLOW.into(),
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
            engine.run_and_wait(&hub, req, None).await
        })
    };
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            if let Ok(JobEvent::StatementStarted { tab_id, .. }) = events.recv().await
                && tab_id == "ai:mcp"
            {
                break;
            }
        }
    })
    .await
    .expect("MCP's statement started");
    let mcp = f.engine.running().into_iter().find(|r| r.run_key == "ai:mcp").unwrap().id;
    let chat = start_slow(&f, &f.conn, "ai:chat-1", Origin::Ai, &format!("{SLOW}, customers"));
    let step = start_slow(&f, &f.conn, "job:j1:n1", Origin::Ai, SLOW);
    let off = start_slow(&f, &secret, "tab-2", Origin::User, SLOW);
    let not_mcp = start_slow(&f, &internal, "tab-3", Origin::User, SLOW);
    until("all running", || f.engine.running().len() == 6).await;

    let over_mcp = scope(&f, databrain_ai::Caller::Mcp, None);
    let o = over_mcp.list();
    let listed = |o: &databrain_ai::tools::ToolOutput| {
        o.display["running"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    let ids = listed(&o);
    for id in [&user, &mcp, &chat, &step] {
        assert!(ids.contains(id), "{id} listed: {}", o.content);
    }
    assert!(!ids.contains(&off) && !ids.contains(&not_mcp), "AI off, or not shared with MCP: left out, not counted: {}", o.content);
    assert!(!o.content.contains("Secret") && !o.content.contains("Internal") && o.content.starts_with("Running now (4)"), "{}", o.content);
    let row = |id: &str| o.display["running"].as_array().unwrap().iter().find(|r| r["id"] == id).unwrap().clone();
    // SQL: an assistant's only, and not one that reads a table it may not read.
    assert!(row(&mcp)["sql"].as_str().unwrap().starts_with("with recursive"));
    assert!(row(&user)["sql"].is_null() && !o.content.contains("a@x.io"), "the user's SQL is never shared");
    assert!(row(&step)["sql"].is_null(), "a job step's neither, though the AI wrote it");
    assert!(row(&chat)["sql"].is_null() && o.content.contains("reads tables the assistant may not read"), "{}", o.content);
    assert_eq!((row(&mcp)["stoppable"].clone(), row(&user)["stoppable"].clone(), row(&step)["stoppable"].clone()), (json!(true), json!(false), json!(false)));

    // A chat sees the connection not shared with MCP, not the one with the AI off.
    let in_chat = scope(&f, databrain_ai::Caller::Agent, Some("chat-1"));
    let o = in_chat.list();
    let ids = listed(&o);
    assert!(ids.contains(&not_mcp) && !ids.contains(&off), "{}", o.content);
    assert!(o.content.contains("this chat"), "{}", o.content);

    // Refused: the user's, a job step's (even AI-written), one it can't see.
    let stop = |s: &databrain_ai::tools::RunningScope, id: &str| s.stop(&json!({"id": id})).content;
    assert!(stop(&over_mcp, &user).contains("wasn't started by the assistant"), "{}", stop(&over_mcp, &user));
    assert!(stop(&over_mcp, &step).contains("job step"));
    assert!(stop(&over_mcp, &off).contains("No query with id"));
    assert!(stop(&over_mcp, &not_mcp).contains("No query with id"), "not shared with MCP: as if not running");
    assert!(f.engine.is_running(&user) && f.engine.is_running(&step) && f.engine.is_running(&off));
    // Allowed: its own, with the reason in history and the audit.
    assert!(stop(&over_mcp, &mcp).starts_with("Stopped query"));
    let out = mcp_run.await.unwrap().unwrap();
    assert_eq!(out[0].error.as_ref().map(|e| e.message.as_str()), Some("Stopped by the assistant"));
    let h = f.ws.list_history(&HistoryQuery::default()).unwrap();
    assert!(h.iter().any(|e| e.error.as_deref() == Some("Stopped by the assistant")), "{h:?}");
    let audit = f.ws.list_audit(10).unwrap();
    assert!(audit.iter().any(|a| a.tool == "stop_query" && a.decision == "stopped"));
    assert!(audit.iter().any(|a| a.tool == "stop_query" && a.decision == "blocked"));

    for id in [&user, &chat, &step, &off, &not_mcp] {
        f.engine.cancel(id);
    }
    until("all stopped", || f.engine.running().is_empty()).await;
}

/// Over MCP: a query left running holds the next one, which says which and
/// how to stop it; stopped by the assistant, the model is told not to run it
/// again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mcp_busy_names_the_running_query_and_a_stop_says_not_to_rerun() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_openai(requests).await;
    let f = fixture(port, AiPolicy { mcp_enabled: true, run_query: RunQueryPolicy::AutoRead, ..Default::default() }).await;
    let _stop = StopAll(f.engine.clone());
    let mcp = databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: f.ws.get_connection(&f.conn).unwrap(),
        session_id: None,
        caller: databrain_ai::Caller::Mcp,
        host: Arc::new(Host { approvals: AtomicUsize::new(0), approve: true }),
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    let mcp = Arc::new(mcp);
    let first = {
        let mcp = mcp.clone();
        tokio::spawn(async move { mcp.call("run_query", &json!({"sql": SLOW})).await.content })
    };
    until("running", || f.engine.running().len() == 1).await;
    let id = f.engine.running()[0].id.clone();
    let busy = mcp.call("run_query", &json!({"sql": "select 1"})).await.content;
    assert!(busy.contains("still running") && busy.contains(&format!("stop_query {{\"id\": \"{id}\"}}")), "{busy}");
    assert!(scope(&f, databrain_ai::Caller::Mcp, None).stop(&json!({"id": id})).content.starts_with("Stopped query"));
    let first = first.await.unwrap();
    assert!(first.contains("Stopped by the assistant") && first.contains("Don't run it again unless the user asks"), "{first}");
}

/// MCP lists the running-query tools without a `connection` argument, the
/// list read-only and the stop not destructive.
#[tokio::test]
async fn mcp_offers_the_running_tools_without_a_connection() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_openai(requests).await;
    let f = fixture(port, AiPolicy { mcp_enabled: true, ..Default::default() }).await;
    let server = databrain_ai::mcp::McpServer::new(f.engine.clone(), f.hub.clone());
    let r = server.handle(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).await.unwrap();
    let tools = r["result"]["tools"].as_array().unwrap();
    let t = |n: &str| tools.iter().find(|t| t["name"] == n).unwrap().clone();
    assert!(t("list_running_queries")["inputSchema"]["properties"].get("connection").is_none());
    assert_eq!(t("stop_query")["inputSchema"]["required"], json!(["id"]));
    assert_eq!(t("list_running_queries")["annotations"]["readOnlyHint"], json!(true));
    assert_eq!(t("stop_query")["annotations"]["destructiveHint"], json!(false));
    let r =
        server.handle(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "list_running_queries", "arguments": {}}})).await.unwrap();
    assert!(r["result"]["content"][0]["text"].as_str().unwrap().starts_with("No queries are running"), "{r}");
    assert_eq!(r["result"]["isError"], false);
}

/// A client that disconnects stops its calls: their queries don't run on
/// for nobody (and the server ends).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mcp_disconnect_stops_its_queries() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_openai(requests).await;
    let f = fixture(port, AiPolicy { mcp_enabled: true, run_query: RunQueryPolicy::AutoRead, ..Default::default() }).await;
    let server = databrain_ai::mcp::McpServer::new(f.engine.clone(), f.hub.clone());
    let input = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "run_query", "arguments": {"connection": "Shop", "sql": SLOW}}})
        .to_string();
    let mut out = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(20), server.serve(tokio::io::BufReader::new(input.as_bytes()), &mut out))
        .await
        .expect("the server ends once the client is gone")
        .unwrap();
    assert!(f.engine.running().is_empty());
}

/// The cases left: a provider the connection doesn't allow, SQL cut short,
/// SQL on results the assistant may not read, a combined part not shared
/// with MCP, a terminal's run, another process's assistant run (listed, not
/// stoppable), Results for MCP, and a chat stopping a chat's run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn running_queries_refused_cases() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_openai(requests).await;
    let f = fixture(port, AiPolicy { mcp_enabled: true, ..Default::default() }).await;
    let _stop = StopAll(f.engine.clone());
    let local_only = other_connection(&f, "Local only", AiPolicy { mcp_enabled: true, allowed_providers: vec!["local".into()], ..Default::default() });
    other_connection(&f, "Internal", AiPolicy { mcp_enabled: false, ..Default::default() });
    let lake = {
        let mut cfg = ConnectionConfig::new(ConnectorKind::Duckdb, AuthMethod::None);
        cfg.file_path = Some(f._dir.0.join("lake.duckdb").to_string_lossy().into());
        f.ws.save_connection(ConnectionProfile {
            id: String::new(),
            name: "Lake".into(),
            config: cfg,
            color: None,
            env: EnvTag::Dev,
            folder_id: None,
            has_secret: false,
            ai_policy: AiPolicy { mcp_enabled: true, ..Default::default() },
            created_at: 0,
            updated_at: 0,
        })
        .unwrap()
        .id
    };
    let results = f.engine.results_connection().unwrap().id;
    // Another process's runs, as it publishes them.
    let row = |id: &str, conn: &str, origin: Origin, key: &str, sql: &str, cut: bool| databrain_workspace::RunningQuery {
        id: id.into(),
        owner: "app:9:other".into(),
        origin,
        run_key: key.into(),
        place: databrain_workspace::RunPlace::of(key, origin),
        connection_id: conn.into(),
        statement: 1,
        statements: 1,
        sql: sql.into(),
        sql_cut: cut,
        started_at: databrain_workspace::now_ms() - 5_000,
        stopping: false,
        phase: None,
    };
    let rows = vec![
        row("other-chat", &f.conn, Origin::Ai, "ai:other-chat", "select 'theirs'", false),
        row("terminal", &f.conn, Origin::Cli, "cli:1", "select 'the user typed this'", false),
        row("cut", &f.conn, Origin::Mcp, "ai:mcp", "select 'long'", true),
        row("parts", &f.conn, Origin::Mcp, "ai:mcp", "with a as (@Internal select 1) select * from a", false),
        row("gone", &lake, Origin::Mcp, "ai:mcp", "select * from results.gone", false),
        row("outputs", &results, Origin::Mcp, "ai-outputs:mcp", "select 2", false),
    ];
    // Results reading kept outputs of a connection not shared with MCP, and
    // of one with the AI off: MCP sees the runs (Results), not their SQL.
    let internal = f.ws.list_connections().unwrap().into_iter().find(|c| c.name == "Internal").unwrap().id;
    // Shared with MCP, but the AI is off: the AI switch alone hides it.
    let secret = other_connection(&f, "Secret", AiPolicy { ai_enabled: false, mcp_enabled: true, ..Default::default() });
    for (conn, name) in [(&internal, "internal_rows"), (&secret, "secret_rows")] {
        let out = f
            .engine
            .run_and_wait(
                &f.hub,
                RunRequest {
                    connection_id: conn.clone(),
                    tab_id: format!("tab-{name}"),
                    sql: "select 1 as x".into(),
                    base_offset: 0,
                    row_limit: None,
                    confirmed: true,
                    origin: Origin::User,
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
    let mut rows = rows;
    rows.push(row("not-shared-input", &results, Origin::Mcp, "ai-outputs:mcp", "select * from results.internal_rows", false));
    rows.push(row("ai-off-input", &results, Origin::Mcp, "ai-outputs:mcp", "select * from results.secret_rows", false));
    f.ws.running_publish("app:9:other", &rows, databrain_workspace::now_ms()).unwrap();
    let mine = start_slow(&f, &local_only, "tab-1", Origin::User, SLOW);
    let chat_run = start_slow(&f, &f.conn, "ai:chat-2", Origin::Ai, SLOW);
    until("running", || f.engine.running().len() == 2).await;

    let get = |o: &databrain_ai::tools::ToolOutput, id: &str| o.display["running"].as_array().unwrap().iter().find(|r| r["id"] == id).cloned();
    let over_mcp = scope(&f, databrain_ai::Caller::Mcp, None);
    let o = over_mcp.list();
    // An assistant's run in another process: listed with its SQL, not stoppable here.
    let theirs = get(&o, "other-chat").expect("listed");
    assert_eq!((theirs["sql"].as_str(), theirs["stoppable"].as_bool()), (Some("select 'theirs'"), Some(false)));
    assert!(over_mcp.stop(&json!({"id": "other-chat"})).content.contains("wasn't started by the assistant here"));
    // A terminal's: no SQL, not stoppable.
    let t = get(&o, "terminal").expect("listed");
    assert!(t["sql"].is_null() && t["stoppable"] == json!(false) && !o.content.contains("the user typed this"), "{}", o.content);
    assert!(over_mcp.stop(&json!({"id": "terminal"})).content.starts_with("ERROR"));
    // Cut short, a part not shared with MCP, results it may not read: no SQL, and why.
    assert!(get(&o, "cut").unwrap()["sql"].is_null() && o.content.contains("too long to check"));
    assert!(get(&o, "parts").unwrap()["sql"].is_null() && o.content.contains("a part's connection doesn't allow the assistant"));
    assert!(get(&o, "gone").unwrap()["sql"].is_null() && o.content.contains("reads results the assistant may not read"));
    // Results (where MCP's query_outputs runs) isn't "shared with MCP", but MCP sees it,
    // and not the SQL of a run there reading outputs it may not read.
    assert_eq!(get(&o, "outputs").unwrap()["sql"].as_str(), Some("select 2"));
    assert!(get(&o, "not-shared-input").expect("listed")["sql"].is_null(), "{}", o.content);
    assert!(get(&o, "ai-off-input").expect("listed")["sql"].is_null(), "{}", o.content);
    // The chat: the combined statement's parts allow it; the provider decides the rest.
    let chat = |provider: Option<&str>| databrain_ai::tools::RunningScope {
        provider_id: provider.map(str::to_string),
        ..scope(&f, databrain_ai::Caller::Agent, Some("chat-1"))
    };
    let o = chat(Some("cloud")).list();
    assert_eq!(get(&o, "parts").unwrap()["sql"].as_str(), Some("with a as (@Internal select 1) select * from a"));
    assert!(get(&o, &mine).is_none(), "a connection that doesn't allow this provider: left out");
    assert!(chat(Some("cloud")).stop(&json!({"id": mine})).content.contains("No query with id"));
    assert!(get(&chat(Some("local")).list(), &mine).is_some(), "its own provider: listed");
    // A chat stops another chat's run in this process.
    assert!(chat(Some("cloud")).stop(&json!({"id": chat_run})).content.starts_with("Stopped query"));
    until("stopped", || !f.engine.is_running(&chat_run)).await;

    f.engine.cancel(&mine);
    until("all stopped", || f.engine.running().is_empty()).await;
}

/// The audit log records the connection a call used: another connection
/// named by `connection` (run_query's approval and run, the schema tools, a
/// refusal there), the conversation's own without it, and the conversation's
/// when the name doesn't resolve.
#[tokio::test]
async fn audit_entries_name_the_connection_used() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_openai(requests).await;
    let f = fixture(port, AiPolicy { run_query: RunQueryPolicy::AutoRead, ..Default::default() }).await;
    let other = other_connection(&f, "Other", AiPolicy { run_query: RunQueryPolicy::AutoRead, ..Default::default() });
    let ctx = databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: f.ws.get_connection(&f.conn).unwrap(),
        session_id: Some("s".into()),
        caller: databrain_ai::Caller::Agent,
        host: Arc::new(Host { approvals: AtomicUsize::new(0), approve: true }),
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    // Entries since `from`, oldest first: (tool, decision, connection).
    let since = |from: i64| {
        let mut v: Vec<_> =
            f.ws.list_audit(100).unwrap().into_iter().filter(|a| a.id > from).map(|a| (a.tool, a.decision, a.connection_id.unwrap_or_default())).collect();
        v.reverse();
        v
    };
    let last = || f.ws.list_audit(1).unwrap().first().map(|a| a.id).unwrap_or(0);

    let from = last();
    let o = ctx.call("run_query", &json!({"sql": "select count(*) from t", "connection": "Other"})).await;
    assert!(o.content.contains("returned 1 rows"), "{}", o.content);
    let got = since(from);
    assert!(!got.is_empty() && got.iter().all(|(_, _, c)| *c == other), "on Other: {got:?}");
    assert!(got.iter().any(|(t, d, _)| t == "run_query" && d == "executed"));

    let from = last();
    ctx.call("run_query", &json!({"sql": "select count(*) from orders"})).await;
    let got = since(from);
    assert!(!got.is_empty() && got.iter().all(|(_, _, c)| *c == f.conn), "on the chat's own: {got:?}");

    let from = last();
    ctx.call("list_tables", &json!({"connection": "Other"})).await;
    ctx.call("describe_table", &json!({"table": "t", "connection": "Other"})).await;
    let got = since(from);
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got.iter().all(|(_, _, c)| *c == other), "{got:?}");

    // Refused on Other (a write): blocked, on Other.
    let from = last();
    let o = ctx.call("run_query", &json!({"sql": "delete from t", "connection": "Other"})).await;
    assert!(o.content.starts_with("ERROR"), "{}", o.content);
    let got = since(from);
    assert!(got.iter().any(|(t, d, c)| t == "run_query" && d == "blocked" && *c == other), "{got:?}");

    // A name that doesn't resolve: the conversation's connection.
    let from = last();
    let o = ctx.call("list_tables", &json!({"connection": "Nope"})).await;
    assert!(o.content.starts_with("ERROR"), "{}", o.content);
    let got = since(from);
    assert!(!got.is_empty() && got.iter().all(|(_, _, c)| *c == f.conn), "{got:?}");
}

/// Approves with the SQL changed (the user edited it in the card).
struct EditingHost;
#[async_trait::async_trait]
impl ToolHost for EditingHost {
    async fn approve(&self, _tool: &str, _summary: &str, detail: &Value) -> Option<Value> {
        let mut v = detail.clone();
        v["sql"] = json!("select 2 from t");
        // What a host might send back: it can't move the audit.
        v["connection_id"] = json!("forged");
        Some(v)
    }
}

/// What the model writes can't choose the audit's connection, and the
/// refusals and answers of every path are recorded where the call worked.
#[tokio::test]
async fn audit_connections_cant_be_forged_and_refusals_are_placed() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_openai(requests).await;
    let f = fixture(port, AiPolicy { mcp_enabled: true, ..Default::default() }).await;
    // Ask before every query (the default), and only the "local" provider.
    let other = other_connection(&f, "Other", AiPolicy { mcp_enabled: true, ..Default::default() });
    let local_only = other_connection(&f, "Local only", AiPolicy { allowed_providers: vec!["local".into()], ..Default::default() });
    let results = f.engine.results_connection().unwrap().id;
    let ctx = |host: Arc<dyn ToolHost>, caller: databrain_ai::Caller, provider: Option<&str>| databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: f.ws.get_connection(&f.conn).unwrap(),
        session_id: Some("s".into()),
        caller,
        host,
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: provider.map(str::to_string),
        trace: None,
    };
    let yes = || -> Arc<dyn ToolHost> { Arc::new(Host { approvals: AtomicUsize::new(0), approve: true }) };
    let no = || -> Arc<dyn ToolHost> { Arc::new(Host { approvals: AtomicUsize::new(0), approve: false }) };
    let agent = databrain_ai::Caller::Agent;
    let last = || f.ws.list_audit(1).unwrap().first().map(|a| a.id).unwrap_or(0);
    let since = |from: i64| {
        let mut v: Vec<(String, String, String)> =
            f.ws.list_audit(100).unwrap().into_iter().filter(|a| a.id > from).map(|a| (a.tool, a.decision, a.connection_id.unwrap_or_default())).collect();
        v.reverse();
        v
    };
    let on = |from: i64, want: &str| {
        let got = since(from);
        assert!(!got.is_empty() && got.iter().all(|(_, _, c)| c == want), "want {want}: {got:?}");
        got
    };

    // A forged `connection_id`: ignored, whatever it names.
    let from = last();
    ctx(yes(), agent, None).call("list_tables", &json!({"connection_id": "forged"})).await;
    on(from, &f.conn);
    let from = last();
    ctx(yes(), agent, None).call("list_tables", &json!({"connection": "Other", "connection_id": f.conn})).await;
    on(from, &other);
    let from = last();
    ctx(yes(), agent, None).call("save_query", &json!({"name": "q", "sql": "select 1", "connection_id": "forged"})).await;
    on(from, &f.conn);
    // `connection` given to a tool that doesn't take it.
    let from = last();
    ctx(yes(), agent, None).call("list_outputs", &json!({"connection": "Other"})).await;
    on(from, &f.conn);
    // A refused query over outputs: on Results, where it would run.
    let from = last();
    let o = ctx(yes(), agent, None).call("query_outputs", &json!({"sql": "create table x as select 1"})).await;
    assert!(o.content.starts_with("ERROR"), "{}", o.content);
    on(from, &results);
    // A connection this provider may not use: refused, on the conversation's.
    let from = last();
    let o = ctx(yes(), agent, Some("cloud")).call("list_tables", &json!({"connection": "Local only"})).await;
    assert!(o.content.contains("doesn't allow this conversation's AI provider"), "{}", o.content);
    on(from, &f.conn);
    let _ = local_only;
    // Declined by the user on Other: denied, on Other.
    let from = last();
    let o = ctx(no(), agent, None).call("run_query", &json!({"sql": "select 1 from t", "connection": "Other"})).await;
    assert!(o.content.contains("declined"), "{}", o.content);
    let got = on(from, &other);
    assert!(got.iter().any(|(t, d, _)| t == "run_query" && d == "denied"));
    // Approved with the SQL edited (and a host's own connection_id): on Other.
    let from = last();
    let o = ctx(Arc::new(EditingHost), agent, None).call("run_query", &json!({"sql": "select 1 from t", "connection": "Other"})).await;
    assert!(o.content.contains("Ran (on \"Other\")") && o.display["sql"] == "select 2 from t", "{}", o.content);
    let got = on(from, &other);
    assert!(got.iter().any(|(t, d, _)| t == "run_query" && d == "approved") && got.iter().any(|(t, d, _)| t == "run_query" && d == "executed"));
    // index_tables on Other: asked, approved, recorded there.
    let from = last();
    ctx(yes(), agent, None).call("index_tables", &json!({"tables": ["t"], "connection": "Other"})).await;
    let got = on(from, &other);
    assert!(got.iter().any(|(t, d, _)| t == "index_tables" && d == "approved"), "{got:?}");

    // SQL over an output on a connection that isn't DuckDB runs on Results:
    // its refusal is recorded there.
    f.engine
        .run_and_wait(
            &f.hub,
            RunRequest {
                connection_id: f.conn.clone(),
                tab_id: "tab-out".into(),
                sql: "select 1 as x".into(),
                base_offset: 0,
                row_limit: None,
                confirmed: true,
                origin: Origin::User,
                session_key: None,
                output_name: Some("kept".into()),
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
    let from = last();
    let o = ctx(yes(), agent, None).call("run_query", &json!({"sql": "create table y as select * from results.kept"})).await;
    assert!(o.content.starts_with("ERROR"), "{}", o.content);
    on(from, &results);
    // `connection` naming Results: on Results.
    let from = last();
    ctx(yes(), agent, None).call("list_tables", &json!({"connection": "Results (DuckDB)"})).await;
    on(from, &results);
    // find_join_path refused on Other, search_schema there: on Other.
    let from = last();
    let o = ctx(yes(), agent, None).call("find_join_path", &json!({"from": "t", "to": "nowhere", "connection": "Other"})).await;
    assert!(o.content.starts_with("ERROR"), "{}", o.content);
    let got = on(from, &other);
    assert!(got.iter().any(|(t, d, _)| t == "find_join_path" && d == "refused"), "{got:?}");
    // run_query naming Results: on Results.
    let from = last();
    ctx(yes(), agent, None).call("run_query", &json!({"sql": "select 1", "connection": "Results (DuckDB)"})).await;
    on(from, &results);
    let from = last();
    ctx(yes(), agent, None).call("search_schema", &json!({"query": "t", "connection": "Other"})).await;
    on(from, &other);

    // MCP: the call's connection is the context's; its client's approval and a block are recorded there.
    let mut trusting = f.ws.get_connection(&other).unwrap();
    trusting.ai_policy.mcp_client_approves = true;
    f.ws.save_connection(trusting.clone()).unwrap();
    let mcp = |p: ConnectionProfile| databrain_ai::ToolContext { profile: p, session_id: None, ..ctx(no(), databrain_ai::Caller::Mcp, None) };
    let from = last();
    mcp(f.ws.get_connection(&other).unwrap()).call("run_query", &json!({"sql": "select 1 from t"})).await;
    assert!(on(from, &other).iter().any(|(_, d, _)| d == "approved by MCP client"));
    let from = last();
    let o = mcp(f.ws.get_connection(&other).unwrap()).call("run_query", &json!({"sql": "delete from t"})).await;
    assert!(o.content.starts_with("ERROR"), "{}", o.content);
    assert!(on(from, &other).iter().any(|(_, d, _)| d == "blocked"));
}

/// One answer of [`Answers`].
#[derive(Clone)]
enum Answer {
    /// Approved with the SQL edited to this.
    Edit(&'static str),
    /// Approved as shown.
    Yes,
    /// Declined.
    No,
}

/// Answers each question in turn (declined once they run out), keeping
/// what it was asked.
struct Answers {
    next: Mutex<Vec<Answer>>,
    asked: Mutex<Vec<Value>>,
}
impl Answers {
    fn new(a: &[Answer]) -> Arc<Self> {
        Arc::new(Self { next: Mutex::new(a.to_vec()), asked: Mutex::new(vec![]) })
    }
}
#[async_trait::async_trait]
impl ToolHost for Answers {
    async fn approve(&self, _tool: &str, _summary: &str, detail: &Value) -> Option<Value> {
        self.asked.lock().push(detail.clone());
        let a = {
            let mut n = self.next.lock();
            if n.is_empty() { Answer::No } else { n.remove(0) }
        };
        match a {
            Answer::Edit(sql) => {
                let mut v = detail.clone();
                v["sql"] = json!(sql);
                Some(v)
            }
            Answer::Yes => Some(detail.clone()),
            Answer::No => None,
        }
    }
}

/// SQL the user edited in the approval card is checked as it is now: what
/// the policy refuses is refused (a write on a read-only connection or where
/// the AI may not write, a table it may not read, outputs that aren't
/// shared, parts on other connections); an edit that needs the user's own
/// approval where the card didn't is asked again, about the edited SQL; an
/// edit needing no more than the card did runs (the user approved what the
/// card showed, which was their edit).
#[tokio::test]
async fn edited_sql_is_checked_again_before_it_runs() {
    use databrain_connector_core::external::ExternalTablesSlot;
    let f = fixture(1, AiPolicy::default()).await;
    let slot = ExternalTablesSlot::new();
    let mut reg = ConnectorRegistry::new();
    reg.register(Arc::new(databrain_connector_sqlite::SqliteConnector));
    reg.register(Arc::new(databrain_connector_duckdb::DuckdbConnector::with_outputs(slot.clone())));
    let engine = QueryEngine::new(reg, f.ws.clone(), f.secrets.clone(), Arc::new(ResultStore::new()), f.hub.clone());
    slot.set(engine.external_tables());
    let shop = f.ws.get_connection(&f.conn).unwrap();
    let db = shop.config.file_path.clone().unwrap();
    // Orders left, and whether the table is still there.
    let orders = || rusqlite::Connection::open(&db).unwrap().query_row("select count(*) from orders", [], |r| r.get::<_, i64>(0)).ok();
    let ctx = |profile: ConnectionProfile, host: Arc<Answers>| databrain_ai::ToolContext {
        engine: engine.clone(),
        hub: f.hub.clone(),
        profile,
        session_id: Some("s".into()),
        caller: databrain_ai::Caller::Agent,
        host,
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    let last = || f.ws.list_audit(1).unwrap().first().map(|a| a.id).unwrap_or(0);
    let executed = |from: i64| f.ws.list_audit(100).unwrap().into_iter().any(|a| a.id > from && a.tool == "run_query" && a.decision == "executed");
    let read = json!({"sql": "select count(*) from orders"});

    // A read-only connection: edited into a DROP, refused.
    let mut cfg = shop.config.clone();
    cfg.read_only = true;
    let ro = f.ws.save_connection(ConnectionProfile { id: String::new(), name: "Shop RO".into(), config: cfg, ..shop.clone() }).unwrap();
    let from = last();
    let host = Answers::new(&[Answer::Edit("drop table orders")]);
    let o = ctx(ro.clone(), host.clone()).call("run_query", &read).await;
    assert!(o.content.starts_with("ERROR") && o.content.contains("edited SQL") && o.content.contains("read-only"), "{}", o.content);
    assert_eq!(orders(), Some(3), "nothing ran");
    assert!(!executed(from));
    assert!(f.ws.list_audit(100).unwrap().iter().any(|a| a.id > from && a.decision == "blocked"));

    // AI writes are off (the default): edited into a DELETE, refused.
    let from = last();
    let o = ctx(shop.clone(), Answers::new(&[Answer::Edit("delete from orders")])).call("run_query", &read).await;
    assert!(o.content.starts_with("ERROR") && o.content.contains("not allowed"), "{}", o.content);
    assert_eq!(orders(), Some(3));
    assert!(!executed(from));

    // Edited to read a table the AI may not read: refused.
    let mut ruled = shop.clone();
    ruled.ai_policy.read_deny = vec!["customers".into()];
    let from = last();
    let o = ctx(ruled, Answers::new(&[Answer::Edit("select email from customers")])).call("run_query", &read).await;
    assert!(o.content.starts_with("ERROR") && o.content.contains("customers"), "{}", o.content);
    assert!(!executed(from));

    // Edited to add a part on another connection: refused (each part's
    // connection is checked only in a combined query the assistant runs).
    let from = last();
    let o = ctx(shop.clone(), Answers::new(&[Answer::Edit("with a as (@\"Shop RO\" select 1) select * from a")])).call("run_query", &read).await;
    assert!(o.content.starts_with("ERROR") && o.content.contains("other connections"), "{}", o.content);
    assert!(!executed(from));

    // Edited to call a function that could write, where the AI may not
    // write: only the user may approve that, so they are asked again about
    // the edited SQL (marked theirs only), and declining runs nothing.
    let from = last();
    let host = Answers::new(&[Answer::Edit("select write_fn()"), Answer::No]);
    let o = ctx(shop.clone(), host.clone()).call("run_query", &read).await;
    assert!(o.content.contains("declined"), "{}", o.content);
    let asked = host.asked.lock().clone();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert_eq!((asked[0].get("only_user"), asked[1]["only_user"].clone(), asked[1]["sql"].clone()), (None, json!(true), json!("select write_fn()")));
    assert!(!executed(from));
    // Approved there: it runs as edited.
    let from = last();
    let host = Answers::new(&[Answer::Edit("select write_fn()"), Answer::Yes]);
    let o = ctx(shop.clone(), host.clone()).call("run_query", &read).await;
    assert_eq!(host.asked.lock().len(), 2);
    assert!(o.content.contains("Statement 1 failed") && o.display["sql"] == "select write_fn()", "{}", o.content);
    assert!(executed(from));

    // An edit that needs no more than the card did runs, asked once.
    let host = Answers::new(&[Answer::Edit("select count(*) from customers")]);
    let o = ctx(shop.clone(), host.clone()).call("run_query", &read).await;
    assert!(o.content.contains("returned 1 rows") && o.display["sql"] == "select count(*) from customers", "{}", o.content);
    assert_eq!(host.asked.lock().len(), 1);

    // On DuckDB: edited to read an output whose connection doesn't share
    // its rows with the assistant, refused before anything runs.
    engine
        .run_and_wait(
            &f.hub,
            RunRequest {
                connection_id: f.conn.clone(),
                tab_id: "user".into(),
                sql: "select id, name from customers".into(),
                base_offset: 0,
                row_limit: None,
                confirmed: true,
                origin: Origin::User,
                session_key: None,
                output_name: Some("people".into()),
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
    let results = engine.results_connection().unwrap();
    let from = last();
    let o = ctx(results.clone(), Answers::new(&[Answer::Edit("select * from results.people")])).call("run_query", &json!({"sql": "select 1"})).await;
    assert!(o.content.starts_with("ERROR") && o.content.contains("does not share result rows"), "{}", o.content);
    assert!(!executed(from));
    // The same edit is fine once the output is mentioned (allowed).
    let rid = engine.outputs().resolve("people").unwrap().result_id;
    let c = ctx(results, Answers::new(&[Answer::Edit("select count(*) from results.people")]));
    c.results.lock().push(rid);
    let o = c.call("run_query", &json!({"sql": "select 1"})).await;
    assert!(o.content.contains("returned 1 rows"), "{}", o.content);
}

/// A host whose approval waits until the turn is stopped; `asked` fires
/// when the question goes out.
struct WaitsForStop(tokio::sync::Notify);
#[async_trait::async_trait]
impl ToolHost for WaitsForStop {
    async fn approve(&self, _: &str, _: &str, _: &Value) -> Option<Value> {
        self.0.notify_one();
        std::future::pending().await
    }
}

/// The user stops a turn while the first of two tool calls waits for their
/// approval: the turn ends as stopped, nothing runs, every call keeps a
/// result (the second one "not run"), the audit says so, and the next turn
/// reaches the provider with every call answered.
#[tokio::test]
async fn stopping_during_an_approval_answers_every_call() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_server(requests.clone(), |req| {
        let users = req["messages"].as_array().unwrap().iter().filter(|m| m["role"] == "user").count();
        if users == 1 {
            sse(&[json!({"choices": [{"delta": {"tool_calls": [
                {"index": 0, "id": "c1", "function": {"name": "run_query", "arguments": json!({"sql": "delete from orders"}).to_string()}},
                {"index": 1, "id": "c2", "function": {"name": "run_query", "arguments": json!({"sql": "select 1"}).to_string()}}
            ]}, "finish_reason": "tool_calls"}]})])
        } else {
            sse(&[json!({"choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}]})])
        }
    })
    .await;
    let f = fixture(port, AiPolicy { allow_write: true, ..Default::default() }).await;
    let agent = Agent { engine: f.engine.clone(), hub: f.hub.clone(), secrets: f.secrets.clone(), max_steps: 4 };
    let host = Arc::new(WaitsForStop(tokio::sync::Notify::new()));
    let events = Arc::new(Events::default());
    let cancel = tokio_util::sync::CancellationToken::new();
    let run = {
        let (agent, host, events, cancel, r) = (agent, host.clone(), events.clone(), cancel.clone(), req(&f));
        tokio::spawn(async move { (agent.run(r, "r1".into(), host, events, cancel).await, agent) })
    };
    host.0.notified().await;
    cancel.cancel();
    let (res, agent) = run.await.unwrap();
    assert!(matches!(res, Err(databrain_ai::AiError::Cancelled)), "{res:?}");
    let sid = f.ws.list_ai_sessions(Some(&f.conn), 1).unwrap()[0].id.clone();
    let msgs: Vec<databrain_ai::types::Message> =
        f.ws.list_ai_messages(&sid).unwrap().into_iter().map(|m| serde_json::from_value(m.content).unwrap()).collect();
    let tools: Vec<(String, String)> = msgs.iter().filter_map(|m| m.tool_call_id.clone().map(|id| (id, m.text.clone()))).collect();
    assert_eq!(tools.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["c1", "c2"], "{msgs:?}");
    assert!(tools[0].1.contains("stopped"), "{}", tools[0].1);
    assert_eq!(tools[1].1, databrain_ai::agent::STOPPED_RESULT);
    let rows = rusqlite::Connection::open(f.ws.get_connection(&f.conn).unwrap().config.file_path.unwrap())
        .unwrap()
        .query_row("select count(*) from orders", [], |r| r.get::<_, i64>(0))
        .unwrap();
    assert_eq!(rows, 3, "nothing ran");
    let audit = f.ws.list_audit(20).unwrap();
    assert!(audit.iter().any(|a| a.tool == "run_query" && a.decision == "denied" && a.summary.as_deref() == Some("stopped")), "{audit:?}");
    assert!(!audit.iter().any(|a| a.decision == "executed" || a.decision == "approved"));
    assert!(!events.0.lock().iter().any(|e| matches!(e, AgentEvent::ToolStarted { call_id, .. } if call_id == "c2")), "the second call never started");

    // The next turn: every call the provider sees has its result.
    let next = AgentRequest { session_id: Some(sid), message: "never mind".into(), ..req(&f) };
    let text = agent.run(next, "r2".into(), host, events, Default::default()).await.unwrap();
    assert_eq!(text, "ok");
    let sent = requests.lock().last().unwrap()["messages"].as_array().unwrap().clone();
    let calls: Vec<String> =
        sent.iter().flat_map(|m| m["tool_calls"].as_array().cloned().unwrap_or_default()).map(|c| c["id"].as_str().unwrap().to_string()).collect();
    let answered: Vec<String> = sent.iter().filter_map(|m| m["tool_call_id"].as_str().map(str::to_string)).collect();
    assert_eq!(calls, ["c1", "c2"]);
    assert_eq!(answered, calls, "{sent:?}");
}

/// A model that never stops calling tools: the turn ends after the step
/// limit with what it said, saying so, and every call it made has a result.
#[tokio::test]
async fn the_step_limit_ends_a_turn_with_every_call_answered() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let n = Arc::new(AtomicUsize::new(0));
    let k = n.clone();
    let port = mock_server(requests.clone(), move |_| {
        let i = k.fetch_add(1, Ordering::SeqCst);
        sse(&[
            json!({"choices": [{"delta": {"content": format!("Looking ({i}).")}}]}),
            json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": format!("c{i}"), "function": {"name": "list_tables", "arguments": "{}"}}]}, "finish_reason": "tool_calls"}]}),
        ])
    })
    .await;
    let f = fixture(port, AiPolicy::default()).await;
    let agent = Agent { engine: f.engine.clone(), hub: f.hub.clone(), secrets: f.secrets.clone(), max_steps: 3 };
    let host = Arc::new(Host { approvals: AtomicUsize::new(0), approve: true });
    let events = Arc::new(Events::default());
    let text = agent.run(req(&f), "r1".into(), host, events.clone(), Default::default()).await.unwrap();
    assert_eq!(text, "Looking (2).\n\n(Stopped after 3 steps.)");
    assert_eq!(n.load(Ordering::SeqCst), 3);
    assert!(matches!(events.0.lock().last(), Some(AgentEvent::Finished { text: t, .. }) if *t == text));
    let sid = f.ws.list_ai_sessions(Some(&f.conn), 1).unwrap()[0].id.clone();
    let msgs: Vec<databrain_ai::types::Message> =
        f.ws.list_ai_messages(&sid).unwrap().into_iter().map(|m| serde_json::from_value(m.content).unwrap()).collect();
    let calls: Vec<String> = msgs.iter().flat_map(|m| m.tool_calls.iter().map(|c| c.id.clone())).collect();
    let answered: Vec<String> = msgs.iter().filter_map(|m| m.tool_call_id.clone()).collect();
    assert_eq!(calls, ["c0", "c1", "c2"]);
    assert_eq!(answered, calls);
}

/// The connections chosen for a question are named in its turn, with how
/// to use them; one with AI off, or not allowing this provider, isn't.
#[tokio::test]
async fn a_turn_names_the_connections_chosen_for_it() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_server(requests.clone(), |_| sse(&[json!({"choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}]})])).await;
    let f = fixture(port, AiPolicy::default()).await;
    other_connection(&f, "Sales", AiPolicy::default());
    other_connection(&f, "Closed", AiPolicy { ai_enabled: false, ..Default::default() });
    other_connection(&f, "Local only", AiPolicy { allowed_providers: vec!["local".into()], ..Default::default() });
    let agent = Agent { engine: f.engine.clone(), hub: f.hub.clone(), secrets: f.secrets.clone(), max_steps: 2 };
    let host = Arc::new(Host { approvals: AtomicUsize::new(0), approve: true });
    let mut r = req(&f);
    r.context.connections = vec!["sales".into(), "Closed".into(), "Local only".into(), f.conn.clone(), "Nowhere".into()];
    agent.run(r, "r1".into(), host.clone(), Arc::new(Events::default()), Default::default()).await.unwrap();
    let last_user = |req: &Value| req["messages"].as_array().unwrap().iter().rfind(|m| m["role"] == "user").unwrap()["content"].as_str().unwrap().to_string();
    let turn = last_user(&requests.lock()[0]);
    let named = format!("[Connections for this question: \"Shop\" (current) and \"Sales\" ({}).", ConnectorKind::Sqlite.dialect_name());
    assert!(turn.contains(&named), "{turn}");
    assert!(turn.contains("Pass `connection` to list_tables, search_schema, describe_table and run_query"), "{turn}");
    assert!(turn.contains("write a combined query") && turn.contains("results.<handle>"), "{turn}");
    assert!(!turn.contains("Closed") && !turn.contains("Local only") && !turn.contains("Nowhere"), "{turn}");
    // A question without other connections has no such line.
    let sid = f.ws.list_ai_sessions(Some(&f.conn), 1).unwrap()[0].id.clone();
    let next = AgentRequest { session_id: Some(sid), message: "and now?".into(), ..req(&f) };
    agent.run(next, "r2".into(), host, Arc::new(Events::default()), Default::default()).await.unwrap();
    assert!(!last_user(&requests.lock()[1]).contains("[Connections for this question"));
}

/// Tool arguments the provider cut off (kept as `_raw`) or that aren't an
/// object: an error to the model, recorded as one, and nothing runs.
#[tokio::test]
async fn malformed_tool_arguments_run_nothing() {
    let f = fixture(1, AiPolicy { run_query: RunQueryPolicy::AutoRead, allow_write: true, ..Default::default() }).await;
    let host = Arc::new(Host { approvals: AtomicUsize::new(0), approve: true });
    let ctx = databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: f.ws.get_connection(&f.conn).unwrap(),
        session_id: Some("s".into()),
        caller: databrain_ai::Caller::Agent,
        host: host.clone(),
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: None,
    };
    for args in [json!({"_raw": "{\"sql\":\"delete from orders"}), json!("delete from orders"), json!(["delete from orders"])] {
        let from = f.ws.list_audit(1).unwrap().first().map(|a| a.id).unwrap_or(0);
        let o = ctx.call("run_query", &args).await;
        assert!(o.content.starts_with("ERROR") && o.content.contains("not a complete JSON object"), "{args}: {}", o.content);
        let audit: Vec<_> = f.ws.list_audit(10).unwrap().into_iter().filter(|a| a.id > from).collect();
        assert_eq!(audit.iter().map(|a| a.decision.as_str()).collect::<Vec<_>>(), ["error"], "{audit:?}");
    }
    assert_eq!(host.approvals.load(Ordering::SeqCst), 0, "nothing was asked");
    let rows = rusqlite::Connection::open(f.ws.get_connection(&f.conn).unwrap().config.file_path.unwrap())
        .unwrap()
        .query_row("select count(*) from orders", [], |r| r.get::<_, i64>(0))
        .unwrap();
    assert_eq!(rows, 3);
    // No arguments at all is still fine for a tool that needs none.
    assert!(!ctx.call("list_tables", &Value::Null).await.content.starts_with("ERROR"));
}

// ------------------------------------------------------------------ inline completion usage

fn ghost_req(f: &Fixture) -> databrain_ai::ghost::GhostRequest {
    databrain_ai::ghost::GhostRequest {
        connection_id: f.conn.clone(),
        provider_id: Some(f.provider.clone()),
        model: None,
        exact_model: false,
        prefix: "select country, sum(amount) from orders ".into(),
        suffix: String::new(),
    }
}

/// Inline completion counts in the provider's usage (Settings → AI usage):
/// the tokens the provider reports.
#[tokio::test]
async fn inline_completion_counts_its_tokens() {
    let port = mock_server(Arc::new(Mutex::new(Vec::new())), |_| {
        sse(&[
            json!({"choices": [{"delta": {"content": "group by country"}, "finish_reason": "stop"}]}),
            json!({"choices": [], "usage": {"prompt_tokens": 120, "completion_tokens": 4}}),
        ])
    })
    .await;
    let f = fixture(port, AiPolicy::default()).await;
    assert_eq!(f.ws.ai_token_totals(&f.provider, 0).unwrap(), (0, 0));
    let text = databrain_ai::ghost::complete(&f.ws, f.secrets.clone(), &ghost_req(&f), &Default::default()).await.unwrap();
    assert_eq!(text, "group by country");
    assert_eq!(f.ws.ai_token_totals(&f.provider, 0).unwrap(), (120, 4));
}

/// A model that reasons first: its 160 output tokens go to reasoning (sent
/// as `reasoning_content`) and the answer stops at the limit with no SQL.
/// It is asked once more with room for its reasoning, the answer's text
/// parts (not its thinking parts) are the suggestion, both calls count, and
/// the next suggestion starts with the room.
#[tokio::test]
async fn inline_completion_gives_a_reasoning_model_room() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_server(requests.clone(), |body| {
        if body["max_tokens"] == 160 {
            sse(&[
                json!({"choices": [{"delta": {"reasoning_content": "The user wants totals per country, so"}}]}),
                json!({"choices": [{"delta": {}, "finish_reason": "length"}], "usage": {"prompt_tokens": 100, "completion_tokens": 160}}),
            ])
        } else {
            sse(&[
                json!({"choices": [{"delta": {"content": [{"type": "thinking", "thinking": [{"type": "text", "text": "Group the sum."}]}]}}]}),
                json!({"choices": [{"delta": {"content": [{"type": "text", "text": "group by country"}]}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 100, "completion_tokens": 300}}),
            ])
        }
    })
    .await;
    let f = fixture(port, AiPolicy::default()).await;
    let text = databrain_ai::ghost::complete(&f.ws, f.secrets.clone(), &ghost_req(&f), &Default::default()).await.unwrap();
    assert_eq!(text, "group by country");
    let budgets = |r: &[Value]| r.iter().map(|b| b["max_tokens"].as_u64().unwrap()).collect::<Vec<_>>();
    assert_eq!(budgets(&requests.lock()), [160, 2048]);
    // The second call also asks it to reason as little as it may.
    let efforts: Vec<Value> = requests.lock().iter().map(|b| b["reasoning_effort"].clone()).collect();
    assert_eq!(efforts, [Value::Null, json!("low")]);
    assert_eq!(f.ws.ai_token_totals(&f.provider, 0).unwrap(), (200, 460), "both calls are billed");
    // Remembered: the next suggestion asks once, with the room.
    requests.lock().clear();
    databrain_ai::ghost::complete(&f.ws, f.secrets.clone(), &ghost_req(&f), &Default::default()).await.unwrap();
    assert_eq!(budgets(&requests.lock()), [2048]);
}

/// A model known to reason (here o4-mini) gets the room from the first
/// call; one that spends even that on reasoning says so instead of showing
/// nothing.
#[tokio::test]
async fn inline_completion_says_when_reasoning_took_every_token() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_server(requests.clone(), |_| {
        sse(&[
            json!({"choices": [{"delta": {"reasoning": "Let me think about the schema first."}}]}),
            json!({"choices": [{"delta": {}, "finish_reason": "length"}]}),
        ])
    })
    .await;
    let f = fixture(port, AiPolicy::default()).await;
    let req = databrain_ai::ghost::GhostRequest { model: Some("o4-mini".into()), exact_model: true, ..ghost_req(&f) };
    let e = databrain_ai::ghost::complete(&f.ws, f.secrets.clone(), &req, &Default::default()).await.unwrap_err();
    assert!(e.to_string().contains("o4-mini spent its 2048 output tokens before writing any SQL"), "{e}");
    let sent = requests.lock().clone();
    assert_eq!(sent.len(), 1, "no second try: it had the room");
    assert_eq!(sent[0]["max_completion_tokens"], 2048);
    assert_eq!(sent[0]["reasoning_effort"], "low", "a known reasoner is asked to reason little from the first call");
    // An answer the provider stopped says so too; one with nothing to add stays empty.
    let port = mock_server(Arc::new(Mutex::new(Vec::new())), |_| sse(&[json!({"choices": [{"delta": {}, "finish_reason": "content_filter"}]})])).await;
    let f = fixture(port, AiPolicy::default()).await;
    let e = databrain_ai::ghost::complete(&f.ws, f.secrets.clone(), &ghost_req(&f), &Default::default()).await.unwrap_err();
    assert!(e.to_string().contains("(content_filter)"), "{e}");
    let port = mock_server(Arc::new(Mutex::new(Vec::new())), |_| sse(&[json!({"choices": [{"delta": {}, "finish_reason": "stop"}]})])).await;
    let f = fixture(port, AiPolicy::default()).await;
    assert_eq!(databrain_ai::ghost::complete(&f.ws, f.secrets.clone(), &ghost_req(&f), &Default::default()).await.unwrap(), "");
}

/// A server that refuses the reasoning effort (400) is asked again without
/// it, and not told again for that model.
#[tokio::test]
async fn inline_completion_drops_a_reasoning_effort_the_server_refuses() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_server(requests.clone(), |body| {
        if body.get("reasoning_effort").is_some() {
            "HTTP-STATUS 400 {\"error\":{\"message\":\"Unrecognized request argument supplied: reasoning_effort\"}}".to_string()
        } else {
            sse(&[json!({"choices": [{"delta": {"content": "group by country"}, "finish_reason": "stop"}]})])
        }
    })
    .await;
    let f = fixture(port, AiPolicy::default()).await;
    let req = databrain_ai::ghost::GhostRequest { model: Some("deepseek-r1:7b".into()), exact_model: true, ..ghost_req(&f) };
    assert_eq!(databrain_ai::ghost::complete(&f.ws, f.secrets.clone(), &req, &Default::default()).await.unwrap(), "group by country");
    let efforts = |r: &[Value]| r.iter().map(|b| b.get("reasoning_effort").is_some()).collect::<Vec<_>>();
    assert_eq!(efforts(&requests.lock()), [true, false]);
    requests.lock().clear();
    databrain_ai::ghost::complete(&f.ws, f.secrets.clone(), &req, &Default::default()).await.unwrap();
    assert_eq!(efforts(&requests.lock()), [false], "remembered");
}

/// What a test logs, kept to read back.
#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for LogBuf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuf {
    type Writer = LogBuf;
    fn make_writer(&'a self) -> LogBuf {
        self.clone()
    }
}

/// A failed inline completion call is in the log with the provider, the
/// model and the provider's message (its key scrubbed), not the SQL; a
/// cancelled one is not.
#[tokio::test]
async fn inline_completion_failures_go_to_the_log() {
    let port = mock_server(Arc::new(Mutex::new(Vec::new())), |_| {
        "HTTP-STATUS 400 {\"error\":{\"message\":\"temperature is deprecated for this model (key sk-proj-abcdefghijklmnopqrstuvwxyz0123)\"}}".to_string()
    })
    .await;
    let f = fixture(port, AiPolicy::default()).await;
    let log = LogBuf::default();
    let sub = tracing_subscriber::fmt().with_writer(log.clone()).with_ansi(false).finish();
    let _guard = tracing::subscriber::set_default(sub);
    let e = databrain_ai::ghost::complete(&f.ws, f.secrets.clone(), &ghost_req(&f), &Default::default()).await.unwrap_err();
    assert!(e.to_string().contains("temperature is deprecated"), "{e}");
    let text = String::from_utf8(log.0.lock().clone()).unwrap();
    assert!(text.contains("WARN") && text.contains("inline completion failed") && text.contains("temperature is deprecated"), "{text}");
    assert!(text.contains("model=mock-1") && text.contains("kind=openai_compatible"), "{text}");
    assert!(!text.contains("sk-proj-abcdefghijklmnopqrstuvwxyz0123") && !text.contains("select country"), "no key, no SQL: {text}");
}

/// Typing on cancels the call before the provider's report comes: what was
/// sent and received so far is estimated and counted.
#[tokio::test]
async fn inline_completion_cut_off_midway_counts_an_estimate() {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 65536];
                let _ = s.read(&mut buf).await;
                let first = format!("data: {}\n\n", json!({"choices": [{"delta": {"content": "group by "}}]}));
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                let _ = s.write_all(format!("{head}{first}").as_bytes()).await;
                let _ = s.flush().await;
                // The rest never comes.
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            });
        }
    });
    let f = fixture(port, AiPolicy::default()).await;
    let cancel = tokio_util::sync::CancellationToken::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        stop.cancel();
    });
    let r = databrain_ai::ghost::complete(&f.ws, f.secrets.clone(), &ghost_req(&f), &cancel).await;
    assert!(matches!(r, Err(databrain_ai::AiError::Cancelled)), "{r:?}");
    let (input, output) = f.ws.ai_token_totals(&f.provider, 0).unwrap();
    assert!(input > 0 && output > 0, "estimated: {input}, {output}");
}

/// Each tool call records the rules that decided it and its audit rows:
/// the SQL review's, a re-review after an edit, and the rules around the
/// call (another connection, MCP sharing, the provider, app-only and
/// editor tools, cut-off arguments). Concurrent calls on one context (Kiro)
/// keep their own records.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_calls_record_their_rules() {
    use databrain_ai::policy::Rule;
    let port = mock_openai(Arc::new(Mutex::new(Vec::new()))).await;
    let f = fixture(port, AiPolicy::default()).await;
    let shop = f.ws.get_connection(&f.conn).unwrap();
    let ctx = |caller, host: Arc<dyn ToolHost>| databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: shop.clone(),
        session_id: Some("s".into()),
        caller,
        host,
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: Some("p1".into()),
        trace: None,
    };
    let yes = || Arc::new(Host { approvals: AtomicUsize::new(0), approve: true });
    let app = ctx(databrain_ai::Caller::Agent, yes());

    // Asked, approved: the review's rule and the audit row.
    let o = app.call("run_query", &json!({"sql": "select country from orders"})).await;
    assert!(o.content.contains("returned 3 rows"), "{}", o.content);
    assert_eq!(o.record.rules, [Rule::AskRead]);
    let audit = f.ws.list_audit(10).unwrap();
    assert!(!o.record.audit_ids.is_empty());
    for id in &o.record.audit_ids {
        assert!(audit.iter().any(|a| a.id == *id && a.tool == "run_query"), "audit row {id}");
    }
    // Refused: the rule that refused, audited as blocked.
    let o = app.call("run_query", &json!({"sql": "delete from orders"})).await;
    assert!(o.content.starts_with("ERROR"), "{}", o.content);
    assert_eq!(o.record.rules, [Rule::WritesOff { kind: databrain_connector_core::sql::StatementKind::Dml }]);
    let blocked = f.ws.list_audit(1).unwrap().remove(0);
    assert_eq!((o.record.audit_ids.as_slice(), blocked.decision.as_str()), ([blocked.id].as_slice(), "blocked"));

    // Edited in the card into a write the policy refuses: both reviews.
    struct Edits;
    #[async_trait::async_trait]
    impl ToolHost for Edits {
        async fn approve(&self, _: &str, _: &str, d: &Value) -> Option<Value> {
            let mut v = d.clone();
            v["sql"] = json!("delete from orders");
            Some(v)
        }
    }
    let o = ctx(databrain_ai::Caller::Agent, Arc::new(Edits)).call("run_query", &json!({"sql": "select 1"})).await;
    assert!(o.content.contains("edited SQL can't run"), "{}", o.content);
    assert_eq!(o.record.rules, [Rule::AskRead, Rule::WritesOff { kind: databrain_connector_core::sql::StatementKind::Dml }]);

    // Another connection: named, then its own rules (not shared with MCP;
    // a provider it doesn't allow).
    let other =
        f.ws.save_connection(ConnectionProfile {
            id: String::new(),
            name: "Other".into(),
            ai_policy: AiPolicy { run_query: RunQueryPolicy::AutoRead, allowed_providers: vec!["p2".into()], ..Default::default() },
            ..shop.clone()
        })
        .unwrap();
    let o = app.call("run_query", &json!({"sql": "select 1", "connection": "Other"})).await;
    assert!(o.content.starts_with("ERROR") && o.content.contains("allowed providers"), "{}", o.content);
    assert_eq!(o.record.rules, [Rule::OtherConnection { connection_id: other.id.clone() }, Rule::ProviderNotAllowed { connection_id: other.id.clone() }]);
    let mcp = databrain_ai::ToolContext { provider_id: None, ..ctx(databrain_ai::Caller::Mcp, yes()) };
    let o = mcp.call("run_query", &json!({"sql": "select 1", "connection": "Other"})).await;
    assert!(o.content.contains("not shared with MCP"), "{}", o.content);
    assert_eq!(o.record.rules, [Rule::OtherConnection { connection_id: other.id.clone() }, Rule::McpNotShared { connection_id: other.id.clone() }]);
    // With the provider it allows: that connection's review (it reads without asking).
    let o = databrain_ai::ToolContext { provider_id: Some("p2".into()), ..ctx(databrain_ai::Caller::Agent, yes()) }
        .call("run_query", &json!({"sql": "select 1", "connection": "Other"}))
        .await;
    assert!(o.content.contains("returned 1 row"), "{}", o.content);
    assert_eq!(o.record.rules, [Rule::OtherConnection { connection_id: other.id.clone() }, Rule::AutoRead]);

    // Around the call: app-only and editor tools over MCP, cut-off arguments.
    assert_eq!(mcp.call("run_job", &json!({"job": "x"})).await.record.rules, [Rule::AppOnlyTool]);
    assert_eq!(mcp.call("get_editor", &json!({})).await.record.rules, [Rule::EditorTool]);
    let o = app.call("run_query", &json!({"_raw": "{\"sql\": \"sel"})).await;
    assert!(o.content.contains("not a complete JSON object"), "{}", o.content);
    assert_eq!(o.record.rules, [Rule::Malformed]);
    // Running queries write their audit rows through their own scope: recorded too.
    let o = app.call("stop_query", &json!({"id": "no-such-run"})).await;
    assert!(o.content.contains("No query with id"), "{}", o.content);
    let row = f.ws.list_audit(1).unwrap().remove(0);
    assert_eq!((o.record.audit_ids.as_slice(), row.tool.as_str()), ([row.id].as_slice(), "stop_query"));
    // A tool with no rule records none, and still its audit row.
    let o = app.call("list_connections", &json!({})).await;
    assert!(o.record.rules.is_empty() && o.record.audit_ids.len() == 1, "{:?}", o.record);

    // Two calls at once on one context: each keeps its own record.
    let shared = Arc::new(databrain_ai::ToolContext { profile: f.ws.get_connection(&f.conn).unwrap(), ..ctx(databrain_ai::Caller::Agent, yes()) });
    // join! polls both in one task, in turns: each call's record is swapped in for its own polls.
    let (read, write) = (json!({"sql": "select 1"}), json!({"sql": "delete from orders"}));
    let (a, b) = tokio::join!(shared.call("run_query", &read), shared.call("run_query", &write));
    assert_eq!(a.record.rules, [Rule::AskRead]);
    assert_eq!(b.record.rules, [Rule::WritesOff { kind: databrain_connector_core::sql::StatementKind::Dml }]);
    assert!(a.record.audit_ids.iter().all(|id| !b.record.audit_ids.contains(id)));
}

/// A turn keeps its trace: the question, each model request with what the
/// provider reported, each tool call with the rule that decided it, its
/// approval and what went back to the model (column names, never values),
/// the answer and how it ended; the query's history row names its step.
/// A masked column's value and a secret in an argument are in no step.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_keeps_its_trace() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_server(requests.clone(), |req| {
        let n = req["messages"].as_array().map_or(0, |m| m.iter().filter(|m| m["role"] == "tool").count());
        match n {
            0 => tool_call("c1", "run_query", json!({"sql": "select name, email from customers -- copied from postgres://ann:sekrit-1@db/app", "purpose": "People"})),
            _ => sse(&[
                json!({"id": "gen-1", "model": "mock-1-0613", "choices": [{"delta": {"content": "Three people."}, "finish_reason": "stop"}]}),
                json!({"id": "gen-1", "model": "mock-1-0613", "choices": [], "usage": {"prompt_tokens": 120, "completion_tokens": 4, "prompt_tokens_details": {"cached_tokens": 64}}}),
            ]),
        }
    })
    .await;
    let policy = AiPolicy { share_result_rows: true, pii_columns: vec!["email".into()], ..Default::default() };
    let f = fixture(port, policy).await;
    let agent = Agent { engine: f.engine.clone(), hub: f.hub.clone(), secrets: f.secrets.clone(), max_steps: 8 };
    let host = Arc::new(Host { approvals: AtomicUsize::new(0), approve: true });
    let events = Arc::new(Events::default());
    let text = agent.run(req(&f), "turn-1".into(), host.clone(), events.clone(), Default::default()).await.unwrap();
    assert_eq!(text, "Three people.");
    let sid = f.ws.list_ai_sessions(Some(&f.conn), 10).unwrap()[0].id.clone();
    let traces = f.ws.ai_traces_of_session(&sid).unwrap();
    assert_eq!(traces.len(), 1);
    let t = &traces[0];
    assert_eq!(
        (t.id.as_str(), t.status.as_deref(), t.provider_kind.as_deref(), t.model.as_deref()),
        ("turn-1", Some("done"), Some("openai_compatible"), Some("mock-1"))
    );
    let steps = f.ws.ai_trace_steps(&t.id, None, 200).unwrap();
    let kinds: Vec<&str> = steps.iter().map(|s| s.kind.as_str()).collect();
    assert_eq!(kinds, ["user", "model", "tool", "model", "answer", "end"]);
    // The model requests: what the provider said, from its headers and body.
    let report = &steps[3].data["report"];
    assert_eq!(report["request_id"], "gen-1", "the body's generation id, after the header's");
    assert_eq!(
        (report["model"].as_str(), report["cached_input_tokens"].as_u64(), report["requests_remaining"].as_u64()),
        (Some("mock-1-0613"), Some(64), Some(99))
    );
    assert_eq!(steps[1].data["report"]["request_id"], "req-mock");
    assert_eq!(steps[1].data["tool_calls"], 1);
    assert_eq!(steps[3].data["outcome"], "ok");
    // The tool call: its rule, decision, approval and audit; what went back.
    let tool = &steps[2];
    assert_eq!((tool.tool.as_deref(), tool.connection_id.as_deref(), tool.decision.as_deref()), (Some("run_query"), Some(f.conn.as_str()), Some("executed")));
    assert_eq!(tool.rule, Some(json!([{"code": "ask_read"}])));
    assert_eq!(tool.data["approval"]["by"], "user");
    assert_eq!(tool.data["approval"]["kind"], "ask");
    assert!(tool.audit_id.is_some());
    let result = &tool.data["results"][0];
    assert_eq!((result["rows"].as_u64(), result["rows_sent"].as_u64(), result["masked"].clone()), (Some(3), Some(3), json!(["email"])));
    assert_eq!(result["whole"], false);
    // The query's history row names the step.
    let ran = f.ws.history_of_ai_step(tool.id).unwrap();
    assert_eq!(ran.len(), 1, "{ran:?}");
    assert!(ran[0].sql.starts_with("select name, email"));
    // No masked value, no secret, anywhere in the trace.
    let all = serde_json::to_string(&steps).unwrap();
    for leak in ["a@x.io", "b@x.io", "sekrit-1"] {
        assert!(!all.contains(leak), "{leak} in the trace: {all}");
    }
    assert!(all.contains("***"), "the secret is replaced");
    // The UI got each step as it was recorded.
    let sent = events.0.lock().iter().filter(|e| matches!(e, AgentEvent::TraceStep { .. })).count();
    assert!(sent >= steps.len(), "{sent} steps sent");

    // Traces off: none kept, none sent; the turn is as before.
    f.ws.set_setting(databrain_workspace::TRACE_SETTING, &json!(false)).unwrap();
    let events = Arc::new(Events::default());
    let mut again = req(&f);
    again.session_id = Some(sid.clone());
    agent.run(again, "turn-2".into(), host, events.clone(), Default::default()).await.unwrap();
    assert_eq!(f.ws.ai_traces_of_session(&sid).unwrap().len(), 1);
    assert!(!events.0.lock().iter().any(|e| matches!(e, AgentEvent::TraceStep { .. })));
}

/// The Auto-approve flag is a record only: the same answer with and
/// without it has the same outcome, a card only the user may approve too
/// (the UI never auto-answers those), and the trace says who answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_auto_flag_only_says_who_answered() {
    struct Answers(bool);
    #[async_trait::async_trait]
    impl ToolHost for Answers {
        async fn approve(&self, _: &str, _: &str, d: &Value) -> Option<Value> {
            let mut v = d.clone();
            if self.0 {
                v["__auto"] = json!(true);
            }
            Some(v)
        }
    }
    let port = mock_openai(Arc::new(Mutex::new(Vec::new()))).await;
    let f = fixture(port, AiPolicy::default()).await;
    let trace = databrain_ai::trace::Tracer::open(
        f.ws.clone(),
        databrain_workspace::NewAiTrace { id: "t-auto".into(), caller: "app".into(), owner: "app:test".into(), ..Default::default() },
        None,
    );
    let ctx = |auto: bool| databrain_ai::ToolContext {
        engine: f.engine.clone(),
        hub: f.hub.clone(),
        profile: f.ws.get_connection(&f.conn).unwrap(),
        session_id: Some("s".into()),
        caller: databrain_ai::Caller::Agent,
        host: Arc::new(Answers(auto)),
        cancel: Default::default(),
        results: Mutex::new(vec![]),
        provider_id: None,
        trace: trace.clone(),
    };
    // An ask, and a confirm (a function that could write, writes off).
    for sql in ["select country from orders", "select mystery(country) from orders"] {
        let (plain, auto) = (ctx(false).call("run_query", &json!({"sql": sql})).await, ctx(true).call("run_query", &json!({"sql": sql})).await);
        assert_eq!(plain.content.starts_with("ERROR"), auto.content.starts_with("ERROR"), "{sql}: {} / {}", plain.content, auto.content);
        assert_eq!(plain.record.rules, auto.record.rules);
        assert_eq!(plain.record.approval.as_ref().unwrap()["by"], "user");
        assert_eq!(auto.record.approval.as_ref().unwrap()["by"], "auto");
        assert_eq!(plain.record.decisions, auto.record.decisions, "{sql}");
    }
    // The flag never reaches the tool's arguments or the audit.
    assert!(f.ws.list_audit(20).unwrap().iter().all(|a| a.args.get("__auto").is_none()));
    let steps = f.ws.ai_trace_steps("t-auto", None, 200).unwrap();
    assert_eq!(steps.len(), 4);
    assert!(steps.iter().all(|s| s.kind == "tool" && s.duration_ms.is_some()));
}

/// A turn that fails says so in its trace, with the provider's error minus
/// the key it echoed; a stopped one says stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_or_stopped_turn_says_so_in_its_trace() {
    let port =
        mock_server(Arc::new(Mutex::new(Vec::new())), |_| sse(&[json!({"error": {"message": "Incorrect API key provided: sk-proj-AbCdEf0123456789xyzXYZ"}})]))
            .await;
    let f = fixture(port, AiPolicy::default()).await;
    let agent = Agent { engine: f.engine.clone(), hub: f.hub.clone(), secrets: f.secrets.clone(), max_steps: 4 };
    let host = Arc::new(Host { approvals: AtomicUsize::new(0), approve: true });
    let e = agent.run(req(&f), "bad".into(), host.clone(), Arc::new(Events::default()), Default::default()).await.unwrap_err();
    assert!(e.to_string().contains("Incorrect API key"));
    let t = f.ws.ai_trace("bad").unwrap().unwrap();
    assert_eq!(t.status.as_deref(), Some("failed"));
    let steps = f.ws.ai_trace_steps("bad", None, 200).unwrap();
    let model = steps.iter().find(|s| s.kind == "model").unwrap();
    assert_eq!(model.data["outcome"], "error");
    let all = format!("{} {}", serde_json::to_string(&steps).unwrap(), t.end_reason.clone().unwrap_or_default());
    assert!(!all.contains("AbCdEf0123456789") && all.contains("Incorrect API key provided: ***"), "{all}");
    // Stopped before the model answered.
    let cancel = tokio_util::sync::CancellationToken::new();
    cancel.cancel();
    let e = agent.run(req(&f), "stopped".into(), host, Arc::new(Events::default()), cancel).await.unwrap_err();
    assert!(matches!(e, databrain_ai::AiError::Cancelled), "{e:?}");
    assert_eq!(f.ws.ai_trace("stopped").unwrap().unwrap().status.as_deref(), Some("stopped"));
}

/// A busy MCP client: 2,500 calls leave the newest 2,000 steps in full and
/// the rest folded into summaries whose counts add up; every call is still
/// in the audit. Refused and Confirm-blocked calls say so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_mcp_client_keeps_its_newest_steps_and_summaries() {
    let port = mock_openai(Arc::new(Mutex::new(Vec::new()))).await;
    let f = fixture(port, AiPolicy { mcp_enabled: true, run_query: RunQueryPolicy::AutoRead, ..Default::default() }).await;
    let server = databrain_ai::mcp::McpServer::new(f.engine.clone(), f.hub.clone());
    let msg = |id: u64, method: &str, params: Value| json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    server.handle(&msg(1, "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "busy", "version": "9"}}))).await;
    for i in 0..2500u64 {
        server.handle(&msg(10 + i, "tools/call", json!({"name": "list_tables", "arguments": {"connection": "Shop"}}))).await.unwrap();
    }
    // A Confirm over MCP (a function that could write) is blocked, and says so.
    let r =
        server.handle(&msg(9000, "tools/call", json!({"name": "run_query", "arguments": {"connection": "Shop", "sql": "select mystery(1)"}}))).await.unwrap();
    assert_eq!(r["result"]["isError"], json!(true));
    server.end_trace("done");
    let t = f.ws.ai_mcp_traces(5).unwrap().remove(0);
    assert_eq!((t.client.as_deref(), t.status.as_deref()), (Some("busy 9"), Some("done")));
    let mut steps = Vec::new();
    let mut before = None;
    loop {
        let page = f.ws.ai_trace_steps(&t.id, before, 200).unwrap();
        let Some(first) = page.first() else { break };
        before = Some(first.seq);
        let done = first.seq == 0;
        steps.splice(0..0, page);
        if done {
            break;
        }
    }
    let full = steps.iter().filter(|s| s.kind == "tool").count();
    assert_eq!(full, 2000, "the newest 2,000 in full");
    let summary = steps.iter().find(|s| s.kind == "summary" && s.tool.as_deref() == Some("list_tables")).expect("a summary");
    let folded = summary.data["calls"].as_u64().unwrap() as usize;
    let kept = steps.iter().filter(|s| s.tool.as_deref() == Some("list_tables") && s.kind == "tool").count();
    assert_eq!(folded + kept, 2500, "the counts add up");
    let blocked = steps.iter().rfind(|s| s.tool.as_deref() == Some("run_query")).unwrap();
    assert_eq!(blocked.data["approval"]["by"], "blocked");
    assert_eq!(blocked.decision.as_deref(), Some("blocked"));
    assert_eq!(f.ws.list_audit(5000).unwrap().iter().filter(|a| a.tool == "list_tables").count(), 2500, "every call in the audit");
}

/// A running MCP server follows the trace setting: off, its calls aren't
/// recorded; on again, they are, and a server started while it was off
/// opens its trace on its first call, named by its client.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_mcp_server_follows_the_trace_setting() {
    let port = mock_openai(Arc::new(Mutex::new(Vec::new()))).await;
    let f = fixture(port, AiPolicy { mcp_enabled: true, run_query: RunQueryPolicy::AutoRead, ..Default::default() }).await;
    let msg = |id: u64, method: &str, params: Value| json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    let call = |id: u64| msg(id, "tools/call", json!({"name": "list_tables", "arguments": {"connection": "Shop"}}));
    let init = msg(1, "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "late", "version": "1"}}));
    let set = |on: bool| {
        f.ws.set_setting(databrain_workspace::TRACE_SETTING, &json!(on)).unwrap();
        // Read again at most once a second.
        std::thread::sleep(std::time::Duration::from_millis(1100));
    };
    let steps = |id: &str| f.ws.ai_trace_steps(id, None, 200).unwrap().iter().filter(|s| s.kind == "tool").count();

    let server = databrain_ai::mcp::McpServer::new(f.engine.clone(), f.hub.clone());
    server.handle(&init).await;
    server.handle(&call(2)).await;
    let id = f.ws.ai_mcp_traces(5).unwrap()[0].id.clone();
    assert_eq!(steps(&id), 1);
    set(false);
    server.handle(&call(3)).await;
    assert_eq!(steps(&id), 1, "off: not recorded");
    set(true);
    server.handle(&call(4)).await;
    assert_eq!(steps(&id), 2, "on again: recorded");

    // Started while off: its trace opens on its first call once on.
    set(false);
    let late = databrain_ai::mcp::McpServer::new(f.engine.clone(), f.hub.clone());
    late.handle(&init).await;
    late.handle(&call(5)).await;
    assert_eq!(f.ws.ai_mcp_traces(5).unwrap().len(), 1);
    set(true);
    late.handle(&call(6)).await;
    let traces = f.ws.ai_mcp_traces(5).unwrap();
    assert_eq!((traces.len(), traces[0].client.as_deref()), (2, Some("late 1")));
    assert_eq!(steps(&traces[0].id), 1);
}

// ------------------------------------------------------------------ make a bot with AI

/// "Make one with AI" sends the description only (no connection, schema or
/// data), takes the pack out of the answer, and counts its tokens.
#[tokio::test]
async fn making_a_bot_sends_the_description_only_and_returns_the_pack() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let pack = json!({"format": "databrain-bot", "version": 1, "name": "Pip", "svg": "<svg viewBox=\"0 0 100 100\"><circle r=\"9\"/></svg>", "css": ""});
    let answer = format!("Here you go:\n```json\n{pack}\n```");
    let port = mock_server(requests.clone(), move |_| {
        sse(&[
            json!({"choices": [{"delta": {"content": answer.clone()}, "finish_reason": "stop"}]}),
            json!({"choices": [], "usage": {"prompt_tokens": 3000, "completion_tokens": 400}}),
        ])
    })
    .await;
    let f = fixture(port, AiPolicy::default()).await;
    let req = databrain_ai::bot::BotRequest {
        provider_id: Some(f.provider.clone()),
        model: None,
        description: "a small bird".into(),
        base: None,
        earlier: vec![],
        retry: None,
    };
    let text = databrain_ai::bot::make(&f.ws, f.secrets.clone(), &req, &Default::default()).await.unwrap();
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), pack);
    let sent = requests.lock()[0].to_string();
    assert!(sent.contains("Make this bot: a small bird"), "{sent}");
    assert!(sent.contains("databrain-bot"), "the format goes along");
    for private in ["Shop", "orders", "customers", "a@x.io", "Vietnam"] {
        assert!(!sent.contains(private), "{private} went to the provider");
    }
    assert_eq!(requests.lock()[0]["model"], "mock-1");
    assert_eq!(f.ws.ai_token_totals(&f.provider, 0).unwrap(), (3000, 400));

    // An empty description asks nothing.
    let empty = databrain_ai::bot::BotRequest { description: "  ".into(), ..req.clone() };
    assert!(databrain_ai::bot::make(&f.ws, f.secrets.clone(), &empty, &Default::default()).await.is_err());
    assert_eq!(requests.lock().len(), 1);
}

/// A follow-up in the chat ("bigger wings") sends the bot to change and the
/// earlier asks, and still nothing from the workspace.
#[tokio::test]
async fn changing_a_bot_sends_the_bot_and_what_to_change() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_server(requests.clone(), |_| sse(&[json!({"choices": [{"delta": {"content": "{\"id\": \"pip\"}"}, "finish_reason": "stop"}]})])).await;
    let f = fixture(port, AiPolicy::default()).await;
    let base = json!({"format": "databrain-bot", "version": 1, "id": "pip", "name": "Pip", "svg": "<svg><circle r=\"9\"/></svg>", "css": ""}).to_string();
    let req = databrain_ai::bot::BotRequest {
        provider_id: Some(f.provider.clone()),
        model: None,
        description: "bigger wings".into(),
        base: Some(base),
        earlier: vec!["a small bird".into()],
        retry: None,
    };
    assert_eq!(databrain_ai::bot::make(&f.ws, f.secrets.clone(), &req, &Default::default()).await.unwrap(), "{\"id\": \"pip\"}");
    let sent = requests.lock()[0].to_string();
    assert!(sent.contains("Change it: bigger wings") && sent.contains("- a small bird") && sent.contains("\\\"name\\\":\\\"Pip\\\""), "{sent}");
    for private in ["Shop", "orders", "customers", "a@x.io", "Vietnam"] {
        assert!(!sent.contains(private), "{private} went to the provider");
    }
}

/// The model asked for is used, a retry sends the refused answer and why,
/// and the output limit stays within the provider's own setting.
#[tokio::test]
async fn making_a_bot_uses_the_model_asked_for_sends_a_retry_and_keeps_the_output_limit() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_server(requests.clone(), |_| sse(&[json!({"choices": [{"delta": {"content": "{\"a\": 1}"}, "finish_reason": "stop"}]})])).await;
    let f = fixture(port, AiPolicy::default()).await;
    let mut rec = f.ws.get_ai_provider(&f.provider).unwrap();
    let mut cfg: ProviderConfig = serde_json::from_value(rec.config.clone()).unwrap();
    cfg.max_output_tokens = Some(4_096);
    rec.config = serde_json::to_value(cfg).unwrap();
    f.ws.save_ai_provider(rec).unwrap();
    let req = databrain_ai::bot::BotRequest {
        provider_id: Some(f.provider.clone()),
        model: Some("mock-2".into()),
        description: "a frog".into(),
        base: None,
        earlier: vec![],
        retry: Some(databrain_ai::bot::BotRetry { answer: "{\"format\": \"frog\"}".into(), problem: "Not a DataBrain bot".into() }),
    };
    assert_eq!(databrain_ai::bot::make(&f.ws, f.secrets.clone(), &req, &Default::default()).await.unwrap(), "{\"a\": 1}");
    let sent = requests.lock()[0].clone();
    assert_eq!(sent["model"], "mock-2");
    assert_eq!(sent["max_tokens"], 4_096);
    let body = sent.to_string();
    assert!(body.contains("was refused: Not a DataBrain bot") && body.contains("{\\\"format\\\": \\\"frog\\\"}"), "{body}");
}

/// An answer cut off at the output limit says so (it would only read as broken JSON).
#[tokio::test]
async fn making_a_bot_cut_off_at_the_output_limit_says_so() {
    let port = mock_server(Arc::new(Mutex::new(Vec::new())), |_| {
        sse(&[json!({"choices": [{"delta": {"content": "{\"format\": \"databrain-bot\", \"svg\": \"<svg"}, "finish_reason": "length"}]})])
    })
    .await;
    let f = fixture(port, AiPolicy::default()).await;
    let req = databrain_ai::bot::BotRequest {
        provider_id: Some(f.provider.clone()),
        model: None,
        description: "a frog".into(),
        base: None,
        earlier: vec![],
        retry: None,
    };
    let e = databrain_ai::bot::make(&f.ws, f.secrets.clone(), &req, &Default::default()).await.unwrap_err();
    assert!(e.to_string().contains("ran out of output tokens"), "{e}");
}

/// Stopped half way (the dialog's Stop): Cancelled, and what was used so far counts.
#[tokio::test]
async fn making_a_bot_stopped_half_way_is_cancelled_and_counted() {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 65536];
                let _ = s.read(&mut buf).await;
                let first = format!("data: {}\n\n", json!({"choices": [{"delta": {"content": "{\"format\": "}}]}));
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                let _ = s.write_all(format!("{head}{first}").as_bytes()).await;
                let _ = s.flush().await;
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            });
        }
    });
    let f = fixture(port, AiPolicy::default()).await;
    let cancel = tokio_util::sync::CancellationToken::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        stop.cancel();
    });
    let req = databrain_ai::bot::BotRequest {
        provider_id: Some(f.provider.clone()),
        model: None,
        description: "a frog".into(),
        base: None,
        earlier: vec![],
        retry: None,
    };
    let r = databrain_ai::bot::make(&f.ws, f.secrets.clone(), &req, &cancel).await;
    assert!(matches!(r, Err(databrain_ai::AiError::Cancelled)), "{r:?}");
    let (input, output) = f.ws.ai_token_totals(&f.provider, 0).unwrap();
    assert!(input > 0 && output > 0, "estimated: {input}, {output}");
}

// ------------------------------------------------------------------ Stop

/// SQLite's connector, its connect `slow` late while set.
struct SlowConnect(Arc<std::sync::atomic::AtomicBool>);
#[async_trait::async_trait]
impl databrain_connector_core::Connector for SlowConnect {
    fn info(&self) -> databrain_connector_core::ConnectorInfo {
        databrain_connector_sqlite::SqliteConnector.info()
    }
    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        creds: Arc<dyn databrain_auth::CredentialSource>,
    ) -> databrain_connector_core::Result<Box<dyn databrain_connector_core::Session>> {
        if self.0.load(Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
        databrain_connector_sqlite::SqliteConnector.connect(cfg, creds).await
    }
}

/// How long `agent.run` takes to end when it is stopped `after` its start.
async fn stopped_after(agent: &Agent, r: AgentRequest, events: Arc<Events>, after: std::time::Duration) -> (std::time::Duration, databrain_ai::Result<String>) {
    let cancel = tokio_util::sync::CancellationToken::new();
    let c = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(after).await;
        c.cancel();
    });
    let host = Arc::new(Host { approvals: AtomicUsize::new(0), approve: true });
    let start = std::time::Instant::now();
    let r = agent.run(r, "stop".into(), host, events, cancel).await;
    (start.elapsed().saturating_sub(after), r)
}

/// Stop ends the turn at once while it waits to connect to the database
/// (a slow server, or the explorer holding the catalog session), and the
/// connect still finishes on its own, so the next question finds the session.
#[tokio::test(flavor = "multi_thread")]
async fn stop_does_not_wait_for_the_database_connect() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let port = mock_openai(requests.clone()).await;
    let slow = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let s2 = slow.clone();
    let f = fixture_with(port, AiPolicy::default(), move |reg| reg.register(Arc::new(SlowConnect(s2)))).await;
    slow.store(true, Ordering::SeqCst);
    f.engine.disconnect(&f.conn);
    let agent = Agent { engine: f.engine.clone(), hub: f.hub.clone(), secrets: f.secrets.clone(), max_steps: 8 };
    let events = Arc::new(Events::default());
    let (took, r) = stopped_after(&agent, req(&f), events.clone(), std::time::Duration::from_millis(300)).await;
    assert!(matches!(r, Err(databrain_ai::AiError::Cancelled)), "{r:?}");
    assert!(took < std::time::Duration::from_secs(1), "Stop took {took:?}");
    // Nothing went to the model.
    assert!(requests.lock().is_empty());
    // Not stopped: the same turn waits for the connect and answers.
    slow.store(false, Ordering::SeqCst);
    let host = Arc::new(Host { approvals: AtomicUsize::new(0), approve: true });
    agent.run(req(&f), "next".into(), host, events, Default::default()).await.unwrap();
}

/// With Kiro, Stop doesn't wait for `kiro-cli whoami` (a second or more on
/// a real install), which runs first in each turn.
#[tokio::test(flavor = "multi_thread")]
async fn kiro_stop_does_not_wait_for_the_sign_in_check() {
    let Some(cli) = fake_kiro() else { return eprintln!("skipped: needs python3") };
    let f = fixture(1, AiPolicy::default()).await;
    let rec =
        f.ws.save_ai_provider(AiProviderRecord {
            id: String::new(),
            kind: "kiro".into(),
            name: "Kiro".into(),
            config: serde_json::to_value(ProviderConfig {
                base_url: Some(cli),
                agents_dir: Some(f._dir.0.join("kiro-agents").to_string_lossy().into()),
                cli_env: [("FAKE_KIRO_WHOAMI_SLEEP".to_string(), "5".to_string())].into_iter().collect(),
                ..Default::default()
            })
            .unwrap(),
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    f.secrets.set(&SecretRef::for_ai_provider(&rec.id), &"ksk_test".to_string().into()).unwrap();
    let agent = Agent { engine: f.engine.clone(), hub: f.hub.clone(), secrets: f.secrets.clone(), max_steps: 8 };
    let mut r = req(&f);
    r.provider_id = Some(rec.id);
    let (took, r) = stopped_after(&agent, r, Arc::new(Events::default()), std::time::Duration::from_millis(300)).await;
    assert!(matches!(r, Err(databrain_ai::AiError::Cancelled)), "{r:?}");
    assert!(took < std::time::Duration::from_secs(1), "Stop took {took:?}");
}
