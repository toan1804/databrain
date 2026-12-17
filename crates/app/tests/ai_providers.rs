//! AI providers through the app's commands: saving one checks where its
//! token would go, and a saved platform provider (Databricks, Snowflake)
//! lists its models.

use std::sync::Arc;

use databrain_app::ai_api::{self, SaveProviderArgs};
use databrain_app::api::AppState;
use databrain_auth::{MemoryStore, SecretRef};
use databrain_query_engine::{EventSink, JobEvent};
use databrain_workspace::{AiProviderRecord, Workspace};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Quiet;
impl EventSink for Quiet {
    fn emit(&self, _: JobEvent) {}
}

struct NoUi;
impl ai_api::UiBridge for NoUi {
    fn emit(&self, _: &str, _: serde_json::Value) {}
    fn open_url(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

fn state() -> AppState {
    AppState::new(Arc::new(Workspace::open_in_memory().unwrap()), Arc::new(MemoryStore::default()), Arc::new(Quiet), Arc::new(NoUi))
}

fn record(kind: &str, base_url: &str) -> AiProviderRecord {
    AiProviderRecord { id: String::new(), kind: kind.into(), name: "Workspace AI".into(), config: json!({"base_url": base_url}), created_at: 0, updated_at: 0 }
}

/// One HTTP answer per connection; the requests' first lines are kept.
async fn serve(body: &'static str) -> (String, Arc<parking_lot::Mutex<Vec<String>>>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let got = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let mut buf = vec![0u8; 16384];
            let n = s.read(&mut buf).await.unwrap_or(0);
            got.lock().push(String::from_utf8_lossy(&buf[..n]).to_string());
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            let _ = s.write_all(resp.as_bytes()).await;
        }
    });
    (url, seen)
}

/// A Databricks workspace that isn't a host name, or plain http to another
/// computer, is refused and its token is not saved; a workspace URL is saved
/// with it.
#[test]
fn saving_databricks_checks_the_workspace_before_the_token() {
    let st = state();
    for bad in ["", "dbc-1.cloud.databricks.com@evil.com", "evil.com/dbc-1.cloud.databricks.com", "http://dbc-1.cloud.databricks.com"] {
        let e = ai_api::save_provider(&st, SaveProviderArgs { record: record("databricks", bad), api_key: Some("dapi-secret".into()) }).unwrap_err();
        assert_eq!(e.kind, "config", "{bad}: {e:?}");
    }
    assert!(st.workspace.list_ai_providers().unwrap().is_empty(), "nothing saved");
    let saved = ai_api::save_provider(
        &st,
        SaveProviderArgs { record: record("databricks", "https://dbc-1234abcd-5678.cloud.databricks.com"), api_key: Some("dapi-secret".into()) },
    )
    .unwrap();
    let key = st.secrets.get(&SecretRef::for_ai_provider(&saved.id)).unwrap().unwrap();
    assert_eq!(databrain_auth::ExposeSecret::expose_secret(&key), "dapi-secret");
    // Unity Gateway's address is a workspace URL too.
    ai_api::save_provider(
        &st,
        SaveProviderArgs {
            record: record("databricks", "https://dbc-1234abcd-5678.cloud.databricks.com/ai-gateway/mlflow/v1"),
            api_key: Some("dapi-secret".into()),
        },
    )
    .unwrap();
    let e = ai_api::save_provider(&st, SaveProviderArgs { record: record("databricks", "evil.com/x/ai-gateway/mlflow/v1"), api_key: Some("dapi".into()) })
        .unwrap_err();
    assert_eq!(e.kind, "config");
}

/// The same for a Snowflake account: an account identifier is saved, a
/// host that leaves Snowflake is refused with its token.
#[test]
fn saving_snowflake_checks_the_account_before_the_token() {
    let st = state();
    for bad in ["", "acct.snowflakecomputing.com@evil.com", "evil.com/acct", "http://myorg-myaccount.snowflakecomputing.com"] {
        let e = ai_api::save_provider(&st, SaveProviderArgs { record: record("snowflake_cortex", bad), api_key: Some("pat-secret".into()) }).unwrap_err();
        assert_eq!(e.kind, "config", "{bad}: {e:?}");
    }
    assert!(st.workspace.list_ai_providers().unwrap().is_empty(), "nothing saved");
    let saved =
        ai_api::save_provider(&st, SaveProviderArgs { record: record("snowflake_cortex", "myorg-myaccount"), api_key: Some("pat-secret".into()) }).unwrap();
    assert!(st.secrets.get(&SecretRef::for_ai_provider(&saved.id)).unwrap().is_some());
    // Through Cortex AI Gateway: the account with the gateway's path.
    ai_api::save_provider(
        &st,
        SaveProviderArgs { record: record("snowflake_cortex", "myorg-myaccount/api/v2/aigateways/SNOWFLAKE/v1"), api_key: Some("pat".into()) },
    )
    .unwrap();
}

/// A saved Snowflake provider lists the models its role may use, with the token.
#[tokio::test]
async fn a_snowflake_provider_lists_its_models() {
    let (url, seen) = serve(r#"{"models":["mistral-large2","claude-sonnet-4-5"]}"#).await;
    let st = state();
    let saved = ai_api::save_provider(&st, SaveProviderArgs { record: record("snowflake_cortex", &url), api_key: Some("pat-secret".into()) }).unwrap();
    let models: Vec<String> = ai_api::list_models(&st, &saved.id).await.unwrap().into_iter().map(|m| m.id).collect();
    assert_eq!(models, ["claude-sonnet-4-5", "mistral-large2"]);
    let req = seen.lock()[0].to_ascii_lowercase();
    assert!(req.starts_with("get /api/v2/cortex/models "), "{req}");
    assert!(req.contains("authorization: bearer pat-secret"), "{req}");
}

/// A saved Databricks provider lists the workspace's chat endpoints, asking
/// with the saved token.
#[tokio::test]
async fn a_databricks_provider_lists_its_chat_endpoints() {
    let (url, seen) =
        serve(r#"{"endpoints":[{"name":"databricks-claude-sonnet-4-5","task":"llm/v1/chat"},{"name":"databricks-bge-large-en","task":"llm/v1/embeddings"}]}"#)
            .await;
    let st = state();
    let saved = ai_api::save_provider(&st, SaveProviderArgs { record: record("databricks", &url), api_key: Some("dapi-secret".into()) }).unwrap();
    let models: Vec<String> = ai_api::list_models(&st, &saved.id).await.unwrap().into_iter().map(|m| m.id).collect();
    assert_eq!(models, ["databricks-claude-sonnet-4-5"]);
    let req = seen.lock()[0].to_ascii_lowercase();
    assert!(req.starts_with("get /api/2.0/serving-endpoints "), "{req}");
    assert!(req.contains("authorization: bearer dapi-secret"), "{req}");
}
