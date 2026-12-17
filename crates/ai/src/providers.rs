//! LLM provider adapters. One OpenAI-compatible adapter covers OpenAI,
//! Azure OpenAI, OpenRouter, Databricks, Snowflake Cortex, Ollama, LM
//! Studio, vLLM and llama.cpp; Anthropic and Gemini have dedicated adapters.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use databrain_auth::{CredentialSource, ExposeSecret, SecretRef, SecretStore};
use futures::StreamExt;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::sse;
use crate::types::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Openai,
    Anthropic,
    Gemini,
    AzureOpenai,
    Openrouter,
    Ollama,
    LmStudio,
    /// Any other OpenAI-compatible endpoint (vLLM, llama.cpp, gateways).
    OpenaiCompatible,
    /// A Databricks workspace's model serving endpoints (Foundation Model
    /// APIs and external models), OpenAI-compatible.
    Databricks,
    /// Snowflake Cortex's Chat Completions API (Claude, OpenAI, Llama,
    /// Mistral… run inside the Snowflake account).
    SnowflakeCortex,
    /// Kiro, driven through the local `kiro-cli` (Agent Client Protocol).
    Kiro,
}

impl ProviderKind {
    pub fn parse(s: &str) -> Option<Self> {
        serde_json::from_value(Value::String(s.to_string())).ok()
    }
    pub fn as_str(self) -> &'static str {
        match self {
            ProviderKind::Openai => "openai",
            ProviderKind::Anthropic => "anthropic",
            ProviderKind::Gemini => "gemini",
            ProviderKind::AzureOpenai => "azure_openai",
            ProviderKind::Openrouter => "openrouter",
            ProviderKind::Ollama => "ollama",
            ProviderKind::LmStudio => "lm_studio",
            ProviderKind::OpenaiCompatible => "openai_compatible",
            ProviderKind::Databricks => "databricks",
            ProviderKind::SnowflakeCortex => "snowflake_cortex",
            ProviderKind::Kiro => "kiro",
        }
    }
    pub fn default_base_url(self) -> &'static str {
        match self {
            ProviderKind::Openai => "https://api.openai.com/v1",
            ProviderKind::Anthropic => "https://api.anthropic.com/v1",
            ProviderKind::Gemini => "https://generativelanguage.googleapis.com/v1beta",
            ProviderKind::AzureOpenai => "",
            ProviderKind::Openrouter => "https://openrouter.ai/api/v1",
            ProviderKind::Ollama => "http://localhost:11434/v1",
            ProviderKind::LmStudio => "http://localhost:1234/v1",
            ProviderKind::OpenaiCompatible => "",
            ProviderKind::Databricks => "",
            ProviderKind::SnowflakeCortex => "",
            ProviderKind::Kiro => "",
        }
    }
    /// Local runtimes don't need a key.
    pub fn is_local(self) -> bool {
        matches!(self, ProviderKind::Ollama | ProviderKind::LmStudio)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum ProviderAuth {
    #[default]
    ApiKey,
    /// OpenRouter browser sign-in (PKCE) — yields a user API key.
    BrowserOpenrouter,
    /// Microsoft Entra ID token (Azure OpenAI) via `az login`.
    AzureCli,
    /// Google ADC bearer token (Vertex-style gateways / Gemini with OAuth).
    GoogleAdc,
    /// Kiro browser sign-in (`kiro-cli login` session: Builder ID, GitHub,
    /// Google, IAM Identity Center).
    KiroBrowser,
    None,
}

/// Non-secret provider settings stored in `AiProviderRecord.config`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default, ts_rs::TS)]
#[ts(export)]
#[ts(optional_fields = nullable)]
#[serde(default)]
pub struct ProviderConfig {
    pub base_url: Option<String>,
    pub auth: ProviderAuth,
    pub default_model: Option<String>,
    /// Smaller/faster model for inline edits and titles.
    pub fast_model: Option<String>,
    /// Azure deployment API version.
    pub api_version: Option<String>,
    pub extra_headers: BTreeMap<String, String>,
    pub max_output_tokens: Option<u32>,
    /// CLI providers (Kiro): extra environment for the child process.
    #[ts(as = "Option<BTreeMap<String, String>>", optional)]
    pub cli_env: BTreeMap<String, String>,
    /// Kiro: directory for the managed agent config (default ~/.kiro/agents).
    pub agents_dir: Option<String>,
}

#[async_trait]
pub trait LlmProvider: Send + Sync {
    fn kind(&self) -> ProviderKind;
    async fn list_models(&self) -> Result<Vec<ModelInfo>>;
    async fn chat_stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatEvent>>>;
    /// Agent-style providers (Kiro) run whole turns instead of chat calls.
    fn as_kiro(&self) -> Option<&crate::kiro::KiroProvider> {
        None
    }
    /// The account's credits/balance, for providers that report it with the
    /// key in use (`None`: this provider has no such API).
    async fn budget(&self) -> Result<Option<Budget>> {
        Ok(None)
    }
}

/// Resolves the API key / bearer token for a provider on each request.
#[derive(Clone)]
pub enum KeySource {
    None,
    Stored { store: Arc<dyn SecretStore>, reference: SecretRef },
    Credential(Arc<dyn CredentialSource>),
    Inline(String),
}

impl KeySource {
    pub(crate) async fn get(&self) -> Result<Option<String>> {
        Ok(match self {
            KeySource::None => None,
            KeySource::Inline(k) => Some(k.clone()),
            KeySource::Stored { store, reference } => store.get(reference)?.map(|s| s.expose_secret().to_string()).filter(|s| !s.is_empty()),
            KeySource::Credential(c) => match c.get().await? {
                databrain_auth::Credential::Bearer { token, .. } => Some(token.expose_secret().to_string()),
                _ => None,
            },
        })
    }
}

/// The one HTTP client of every provider (its connections are reused, so
/// an inline completion doesn't pay a TLS handshake each time).
/// - No redirects: a redirect to another host would carry the API key
///   (`x-api-key`, `api-key`, `x-goog-api-key` and custom headers are not
///   dropped the way `Authorization` is) and the prompt with it.
///   [`check`] says where the server pointed, for the base URL to be fixed.
/// - An idle limit, not a total one: a long answer may stream for many
///   minutes, a server that stops sending is given up on.
fn http() -> reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(20))
                .read_timeout(IDLE_TIMEOUT)
                .redirect(reqwest::redirect::Policy::none())
                .user_agent(concat!("DataBrain/", env!("CARGO_PKG_VERSION")))
                .build()
                .expect("http client")
        })
        .clone()
}

/// Longest silence from a provider (before its first byte, or between two
/// parts of a streamed answer; local models can take minutes to start).
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);

fn net(e: reqwest::Error) -> AiError {
    AiError::Network(e.to_string())
}

async fn check(resp: reqwest::Response, provider: &str) -> Result<reqwest::Response> {
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status();
    if status.is_redirection() {
        let to = resp.headers().get(reqwest::header::LOCATION).and_then(|l| l.to_str().ok()).unwrap_or("another address");
        return Err(AiError::Config(format!(
            "{provider} ({status}): the server redirects to {to}. DataBrain doesn't follow redirects with an API key: set the provider's base URL to the final address."
        )));
    }
    let body = resp.text().await.unwrap_or_default();
    let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let msg = v
        .pointer("/error/message")
        .or(v.get("message"))
        .or(v.get("error"))
        .and_then(|m| m.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| body.chars().take(400).collect());
    let err = format!("{provider} ({status}): {msg}");
    Err(if status.as_u16() == 401 || status.as_u16() == 403 { AiError::Auth(err) } else { AiError::Provider(err) })
}

/// The address requests go to: the base URL set on the provider, else the
/// kind's default. A platform's (Databricks, Snowflake) is built from the
/// workspace or account the user typed, whose host is checked, as the
/// token goes there.
pub fn base_url(kind: ProviderKind, cfg: &ProviderConfig) -> Result<String> {
    let typed = cfg.base_url.as_deref().map(str::trim).filter(|u| !u.is_empty());
    if kind == ProviderKind::Databricks {
        let w = typed.ok_or_else(|| AiError::Config("Databricks needs the workspace URL (e.g. https://dbc-1234abcd-5678.cloud.databricks.com)".into()))?;
        let origin = platform_origin(w, &[DATABRICKS_SERVING, DATABRICKS_GATEWAY], "the Databricks workspace URL")?;
        // Unity Gateway when its path is given, else the serving endpoints.
        let gateway = w.trim_end_matches('/').to_ascii_lowercase().ends_with(DATABRICKS_GATEWAY);
        return Ok(format!("{origin}{}", if gateway { DATABRICKS_GATEWAY } else { DATABRICKS_SERVING }));
    }
    if kind == ProviderKind::SnowflakeCortex {
        let a = typed.ok_or_else(|| AiError::Config("Snowflake Cortex needs the account identifier (e.g. myorg-myaccount)".into()))?;
        // Cortex AI Gateway when its path is given, else the Cortex REST API.
        let gateway = a.trim_end_matches('/').to_ascii_lowercase().ends_with(&SNOWFLAKE_GATEWAY.to_ascii_lowercase());
        return Ok(format!("{}{}", snowflake_origin(a)?, if gateway { SNOWFLAKE_GATEWAY } else { SNOWFLAKE_CORTEX }));
    }
    let base = typed.unwrap_or(kind.default_base_url()).trim_end_matches('/').to_string();
    if base.is_empty() {
        return Err(AiError::Config("this provider needs a base URL".into()));
    }
    Ok(base)
}

/// Databricks' model serving endpoints (`databricks-claude-…`, named by endpoint).
const DATABRICKS_SERVING: &str = "/serving-endpoints";
/// Databricks' Unity Gateway (model services named `catalog.schema.service`,
/// such as `system.ai.claude-sonnet-4-5`), for workspaces that govern model
/// access there instead of on serving endpoints.
const DATABRICKS_GATEWAY: &str = "/ai-gateway/mlflow/v1";

/// Snowflake's Cortex REST API (Chat Completions for every model).
const SNOWFLAKE_CORTEX: &str = "/api/v2/cortex/v1";
/// Snowflake's Cortex AI Gateway, for accounts that send AI traffic through
/// it (its access control, traces and cost attribution). Its Chat
/// Completions API serves every model but Claude, which it serves through
/// its Anthropic Messages API (`/v1/messages`).
const SNOWFLAKE_GATEWAY: &str = "/api/v2/aigateways/SNOWFLAKE/v1";

/// `https://<host>` of a platform's address as typed: a host or URL, with
/// one of `paths` the platform's own examples add (pasted from them).
/// The host must be a host name (see [`databrain_auth::host::checked_host`]):
/// anything that would send the token elsewhere is refused. `http://` only
/// for this computer (a local proxy, tests).
fn platform_origin(typed: &str, paths: &[&str], what: &str) -> Result<String> {
    let t = typed.trim();
    let plain = t.strip_prefix("http://");
    let rest = plain.or_else(|| t.strip_prefix("https://")).unwrap_or(t).trim_end_matches('/');
    let lower = rest.to_ascii_lowercase();
    let rest = paths.iter().find(|p| lower.ends_with(&p.to_ascii_lowercase())).map_or(rest, |p| &rest[..rest.len() - p.len()]);
    let host = databrain_auth::host::checked_host(rest).map_err(|e| AiError::Config(format!("{what}: {e}")))?.to_ascii_lowercase();
    let name = host.rsplit_once(':').map_or(host.as_str(), |(n, _)| n);
    if plain.is_some() {
        if !matches!(name, "localhost" | "127.0.0.1") {
            return Err(AiError::Config(format!("{what} must use https:// (the token would travel unencrypted)")));
        }
        return Ok(format!("http://{host}"));
    }
    Ok(format!("https://{host}"))
}

/// `https://<account>.snowflakecomputing.com` from an account identifier
/// (`myorg-myaccount`, `xy12345.eu-west-1.aws`) or the account's URL (also
/// with the API path Snowflake's examples use, or a privatelink host).
/// Underscores in the account name become hyphens, as Snowflake's URLs
/// have them.
fn snowflake_origin(typed: &str) -> Result<String> {
    const WHAT: &str = "the Snowflake account";
    const PATHS: [&str; 3] = ["/api/v2/cortex/v1", "/api/v2/cortex", "/api/v2/aigateways/snowflake/v1"];
    let t = typed.trim();
    let bare = t.strip_prefix("https://").or_else(|| t.strip_prefix("http://")).unwrap_or(t).trim_end_matches('/');
    let bare = bare.to_ascii_lowercase();
    let bare = PATHS.iter().find_map(|p| bare.strip_suffix(p)).unwrap_or(&bare).to_string();
    // A URL: the host as typed (checked).
    if bare.contains(".snowflakecomputing.") || t.starts_with("http://") {
        return platform_origin(t, &PATHS, WHAT);
    }
    // An account identifier: what the Snowflake connection accepts.
    if !bare.split('.').all(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')) {
        return Err(AiError::Config(format!(
            "\"{}\" is not a Snowflake account identifier: use letters, digits, '-', '_' and '.' (e.g. myorg-myaccount or xy12345.eu-west-1)",
            typed.trim()
        )));
    }
    platform_origin(&format!("{}.snowflakecomputing.com", bare.replace('_', "-")), &[], WHAT)
}

/// Build a provider from its record + key source.
pub fn build(kind: ProviderKind, cfg: &ProviderConfig, key: KeySource) -> Result<Arc<dyn LlmProvider>> {
    if kind == ProviderKind::Kiro {
        return Ok(Arc::new(crate::kiro::KiroProvider::new(cfg, key)?));
    }
    let base = base_url(kind, cfg)?;
    Ok(match kind {
        ProviderKind::Anthropic => Arc::new(Anthropic::new(base, key, cfg)),
        ProviderKind::Gemini => Arc::new(Gemini { base, key, http: http(), bearer: cfg.auth == ProviderAuth::GoogleAdc }),
        _ => Arc::new(OpenAi {
            kind,
            http: http(),
            azure_api_version: (kind == ProviderKind::AzureOpenai).then(|| cfg.api_version.clone().unwrap_or_else(|| "2024-10-21".into())),
            azure_bearer: cfg.auth == ProviderAuth::AzureCli,
            headers: cfg.extra_headers.clone(),
            model_schemas: gateway_schemas(cfg),
            // Claude through Snowflake's gateway: its Messages API, with the token as the bearer.
            claude: (kind == ProviderKind::SnowflakeCortex && base.ends_with(SNOWFLAKE_GATEWAY)).then(|| Anthropic {
                bearer: true,
                label: "snowflake_cortex",
                ..Anthropic::new(base.clone(), key.clone(), cfg)
            }),
            base,
            key,
        }),
    })
}

/// The Unity Catalog schemas whose model services a Databricks gateway
/// provider lists: Databricks' own (`system.ai`), and those of the models
/// set on the provider (`main.ai.support_bot` → `main.ai`), as the API lists
/// one schema at a time.
fn gateway_schemas(cfg: &ProviderConfig) -> Vec<String> {
    let mut out = vec!["system.ai".to_string()];
    for m in [&cfg.default_model, &cfg.fast_model].into_iter().flatten() {
        let parts: Vec<&str> = m.trim().split('.').collect();
        if let [catalog, schema, service] = parts[..]
            && ![catalog, schema, service].iter().any(|p| p.is_empty())
        {
            let s = format!("{catalog}.{schema}").to_ascii_lowercase();
            if !out.contains(&s) {
                out.push(s);
            }
        }
    }
    out
}

// ------------------------------------------------------------------ OpenAI-compatible

pub struct OpenAi {
    kind: ProviderKind,
    base: String,
    key: KeySource,
    http: reqwest::Client,
    azure_api_version: Option<String>,
    azure_bearer: bool,
    headers: BTreeMap<String, String>,
    /// Databricks through Unity Gateway: the schemas to list models from.
    model_schemas: Vec<String>,
    /// Snowflake through its gateway: where Claude models go.
    claude: Option<Anthropic>,
}

impl OpenAi {
    async fn req(&self, method: reqwest::Method, path: &str) -> Result<reqwest::RequestBuilder> {
        let url = match &self.azure_api_version {
            Some(v) => format!("{}{path}?api-version={v}", self.base),
            None => format!("{}{path}", self.base),
        };
        self.req_url(method, url).await
    }

    /// A request to `url` (on the provider's host) with its key and headers.
    async fn req_url(&self, method: reqwest::Method, url: String) -> Result<reqwest::RequestBuilder> {
        let mut r = self.http.request(method, url);
        if let Some(k) = self.key.get().await? {
            r = if self.azure_api_version.is_some() && !self.azure_bearer { r.header("api-key", k) } else { r.bearer_auth(k) };
        }
        if self.kind == ProviderKind::Openrouter {
            r = r.header("HTTP-Referer", "https://databrain.dev").header("X-Title", "DataBrain");
        }
        for (k, v) in &self.headers {
            r = r.header(k, v);
        }
        Ok(r)
    }
}

impl OpenAi {
    /// Databricks: the workspace's chat serving endpoints (the endpoint's
    /// name is the model). No `/models` there; embedding and completion
    /// endpoints can't hold a conversation.
    async fn databricks_models(&self) -> Result<Vec<ModelInfo>> {
        if let Some(origin) = self.base.strip_suffix(DATABRICKS_GATEWAY) {
            return self.gateway_models(origin).await;
        }
        let origin = self.base.strip_suffix(DATABRICKS_SERVING).unwrap_or(&self.base);
        let url = format!("{origin}/api/2.0/serving-endpoints");
        let v: Value = check(self.req_url(reqwest::Method::GET, url).await?.send().await.map_err(net)?, "databricks").await?.json().await.map_err(net)?;
        Ok(databricks_chat_endpoints(&v))
    }

    /// Unity Gateway: the chat model services of each schema in
    /// `model_schemas` the token may use (`GET /api/2.1/unity-catalog/
    /// model-services`, page by page). A schema it can't read is skipped;
    /// when none can be read, the first error is the answer.
    async fn gateway_models(&self, origin: &str) -> Result<Vec<ModelInfo>> {
        let mut out = Vec::new();
        let mut first_error = None;
        for schema in &self.model_schemas {
            match self.gateway_schema_models(origin, schema).await {
                Ok(m) => out.extend(m),
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }
        }
        if out.is_empty()
            && let Some(e) = first_error
        {
            return Err(e);
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out.dedup_by(|a, b| a.id == b.id);
        Ok(out)
    }

    async fn gateway_schema_models(&self, origin: &str, schema: &str) -> Result<Vec<ModelInfo>> {
        /// Enough for any schema (200 a page); a server that keeps sending
        /// a next page doesn't keep the list loading.
        const MAX_PAGES: usize = 20;
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut q = vec![("parent", format!("schemas/{schema}")), ("page_size", "200".to_string())];
            if let Some(t) = &token {
                q.push(("page_token", t.clone()));
            }
            let url =
                reqwest::Url::parse_with_params(&format!("{origin}/api/2.1/unity-catalog/model-services"), &q).map_err(|e| AiError::Config(e.to_string()))?;
            let v: Value =
                check(self.req_url(reqwest::Method::GET, url.to_string()).await?.send().await.map_err(net)?, "databricks").await?.json().await.map_err(net)?;
            out.extend(gateway_chat_services(&v));
            token = v["next_page_token"].as_str().filter(|t| !t.is_empty()).map(str::to_string);
            if token.is_none() {
                break;
            }
        }
        Ok(out)
    }

    /// Snowflake: the models the session's role may use
    /// (`GET /api/v2/cortex/models`), those that can call tools first.
    async fn snowflake_models(&self) -> Result<Vec<ModelInfo>> {
        let origin = self.base.strip_suffix(SNOWFLAKE_CORTEX).or_else(|| self.base.strip_suffix(SNOWFLAKE_GATEWAY)).unwrap_or(&self.base);
        let url = format!("{origin}/api/v2/cortex/models");
        let v: Value = check(self.req_url(reqwest::Method::GET, url).await?.send().await.map_err(net)?, "snowflake_cortex").await?.json().await.map_err(net)?;
        Ok(snowflake_models(&v))
    }

    /// OpenRouter: the key's spend and limit (`/key`), plus the account's
    /// purchased credits (`/credits`, when the key may read it).
    async fn openrouter_budget(&self) -> Result<Budget> {
        let v: Value = check(self.req(reqwest::Method::GET, "/key").await?.send().await.map_err(net)?, "key").await?.json().await.map_err(net)?;
        Ok(openrouter_budget(&v["data"], self.credits().await))
    }

    async fn credits(&self) -> Option<Value> {
        let r = self.req(reqwest::Method::GET, "/credits").await.ok()?.send().await.ok()?;
        if !r.status().is_success() {
            return None;
        }
        r.json::<Value>().await.ok().map(|v| v["data"].clone())
    }
}

/// The chat endpoints of a `GET /api/2.0/serving-endpoints` answer, by name.
pub(crate) fn databricks_chat_endpoints(v: &Value) -> Vec<ModelInfo> {
    let mut out: Vec<ModelInfo> = v["endpoints"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|e| e["task"].as_str() == Some("llm/v1/chat"))
                .filter_map(|e| Some(ModelInfo { id: e["name"].as_str()?.to_string(), name: None }))
                .collect()
        })
        .unwrap_or_default();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// The models of a `GET /api/v2/cortex/models` answer (names, or objects
/// with a name): those that can call tools first, which the assistant
/// needs; then the others (inline edits and titles don't use tools).
pub(crate) fn snowflake_models(v: &Value) -> Vec<ModelInfo> {
    let mut out: Vec<ModelInfo> = v["models"]
        .as_array()
        .or(v["data"].as_array())
        .map(|a| {
            a.iter().filter_map(|m| m.as_str().or(m["name"].as_str()).or(m["id"].as_str())).map(|id| ModelInfo { id: id.to_string(), name: None }).collect()
        })
        .unwrap_or_default();
    out.sort_by(|a, b| (!snowflake_calls_tools(&a.id), &a.id).cmp(&(!snowflake_calls_tools(&b.id), &b.id)));
    out.dedup_by(|a, b| a.id == b.id);
    out
}

/// Snowflake's Chat Completions API takes tools for its OpenAI and Claude
/// models only; others refuse a request with tools.
pub(crate) fn snowflake_calls_tools(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.starts_with("claude-") || m.starts_with("openai-")
}

/// A 403 from Snowflake's gateway: say what access it needs.
fn snowflake_gateway_refusal(e: AiError, model: &str) -> AiError {
    match e {
        AiError::Auth(m) if m.contains("403") => AiError::Auth(format!(
            "{m}. Through Cortex AI Gateway the user needs USAGE on the gateway (SNOWFLAKE) and access to the model {model} (the SNOWFLAKE.CORTEX_USER database role, or the model's own grant); ask the account admin."
        )),
        other => other,
    }
}

/// The chat model services of a `GET /api/2.1/unity-catalog/model-services`
/// page, by their three-part name (`model-services/system.ai.x` → `system.ai.x`).
/// A service that says which APIs it takes is kept only with the chat one.
pub(crate) fn gateway_chat_services(v: &Value) -> Vec<ModelInfo> {
    v["model_services"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|s| s["supported_api_types"].as_array().is_none_or(|t| t.iter().filter_map(Value::as_str).any(|t| t.ends_with("/chat/completions"))))
                .filter_map(|s| {
                    let name = s["name"].as_str()?;
                    Some(ModelInfo { id: name.strip_prefix("model-services/").unwrap_or(name).to_string(), name: None })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Tool parameters for a gateway that validates JSON Schema strictly
/// (Databricks refuses `minimum` on an integer): bounds are dropped from
/// the schema and said in the description instead. Each tool checks its
/// own arguments, so nothing it relied on is lost.
pub(crate) fn plain_schema(v: &Value) -> Value {
    let Value::Object(m) = v else { return v.clone() };
    let mut out = serde_json::Map::new();
    let mut bounds = Vec::new();
    for (k, x) in m {
        match k.as_str() {
            "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" | "minItems" | "maxItems" | "minLength" | "maxLength" => {
                bounds.push(format!("{k} {x}"));
            }
            // A map of property names to schemas: the names stay as they are.
            "properties" => {
                let props = x.as_object().map(|p| p.iter().map(|(n, s)| (n.clone(), plain_schema(s))).collect()).unwrap_or_default();
                out.insert(k.clone(), Value::Object(props));
            }
            "items" | "additionalProperties" => {
                out.insert(k.clone(), plain_schema(x));
            }
            "anyOf" | "oneOf" | "allOf" => {
                out.insert(k.clone(), x.as_array().map(|a| Value::Array(a.iter().map(plain_schema).collect())).unwrap_or_else(|| x.clone()));
            }
            _ => {
                out.insert(k.clone(), x.clone());
            }
        }
    }
    if !bounds.is_empty() {
        let said = out.get("description").and_then(Value::as_str).map(|d| format!("{d} ")).unwrap_or_default();
        out.insert("description".into(), Value::String(format!("{said}({})", bounds.join(", "))));
    }
    Value::Object(out)
}

pub(crate) fn openrouter_budget(key: &Value, credits: Option<Value>) -> Budget {
    let mut meters = Vec::new();
    if let Some(c) = credits.filter(|c| c.is_object()) {
        let (total, used) = (num(&c["total_credits"]), num(&c["total_usage"]));
        meters.push(BudgetMeter { label: "Account credits".into(), used, limit: total, remaining: total.zip(used).map(|(t, u)| t - u), unit: "USD".into() });
    }
    meters.push(BudgetMeter {
        label: "This key".into(),
        used: num(&key["usage"]),
        limit: num(&key["limit"]),
        remaining: num(&key["limit_remaining"]),
        unit: "USD".into(),
    });
    if let Some(m) = num(&key["usage_monthly"]) {
        meters.push(BudgetMeter { label: "This key, this month".into(), used: Some(m), limit: None, remaining: None, unit: "USD".into() });
    }
    let plan = if key["is_free_tier"].as_bool() == Some(true) { Some("Free tier".to_string()) } else { key["label"].as_str().map(str::to_string) };
    Budget { plan, meters, resets_on: None, manage_url: Some("https://openrouter.ai/settings/credits".into()) }
}

/// An assistant turn with no text and no tool calls (a reply the provider
/// blocked or cut off). Anthropic and Gemini refuse an empty turn, so it is
/// never sent.
pub fn is_empty_turn(m: &Message) -> bool {
    m.role == Role::Assistant && m.tool_calls.is_empty() && m.text.trim().is_empty()
}

pub fn openai_messages(system: &str, messages: &[Message]) -> Vec<Value> {
    let mut out = vec![json!({"role": "system", "content": system})];
    for m in messages {
        match m.role {
            Role::User => out.push(json!({"role": "user", "content": m.text})),
            // Nothing said and no calls (e.g. a blocked reply): not a turn.
            Role::Assistant if is_empty_turn(m) => {}
            Role::Assistant => {
                let mut v = json!({"role": "assistant", "content": if m.text.trim().is_empty() { Value::Null } else { Value::String(m.text.clone()) }});
                if !m.tool_calls.is_empty() {
                    v["tool_calls"] = m
                        .tool_calls
                        .iter()
                        .map(|c| json!({"id": c.id, "type": "function", "function": {"name": c.name, "arguments": c.arguments.to_string()}}))
                        .collect();
                }
                out.push(v);
            }
            Role::Tool => out.push(json!({"role": "tool", "tool_call_id": m.tool_call_id, "content": m.text})),
        }
    }
    out
}

#[async_trait]
impl LlmProvider for OpenAi {
    fn kind(&self) -> ProviderKind {
        self.kind
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>> {
        if self.kind == ProviderKind::AzureOpenai {
            // Azure lists deployments differently; the deployment is the model.
            return Ok(vec![]);
        }
        if self.kind == ProviderKind::Databricks {
            return self.databricks_models().await;
        }
        if self.kind == ProviderKind::SnowflakeCortex {
            return self.snowflake_models().await;
        }
        let resp = check(self.req(reqwest::Method::GET, "/models").await?.send().await.map_err(net)?, "models").await?;
        let v: Value = resp.json().await.map_err(net)?;
        let mut out: Vec<ModelInfo> = v["data"]
            .as_array()
            .or(v["models"].as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|m| Some(ModelInfo { id: m["id"].as_str().or(m["name"].as_str())?.to_string(), name: m["name"].as_str().map(str::to_string) }))
                    .collect()
            })
            .unwrap_or_default();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    async fn budget(&self) -> Result<Option<Budget>> {
        if self.kind == ProviderKind::Openrouter {
            return self.openrouter_budget().await.map(Some);
        }
        // DeepSeek (OpenAI-compatible) has a balance endpoint.
        if self.base.contains("api.deepseek.com") {
            let v: Value =
                check(self.req(reqwest::Method::GET, "/user/balance").await?.send().await.map_err(net)?, "balance").await?.json().await.map_err(net)?;
            let meters = v["balance_infos"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|b| BudgetMeter {
                            label: "Balance".into(),
                            used: None,
                            limit: None,
                            remaining: num(&b["total_balance"]),
                            unit: b["currency"].as_str().unwrap_or("").into(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            return Ok(Some(Budget { plan: None, meters, resets_on: None, manage_url: Some("https://platform.deepseek.com/usage".into()) }));
        }
        Ok(None)
    }

    async fn chat_stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatEvent>>> {
        if let Some(claude) = self.claude.as_ref().filter(|_| req.model.to_ascii_lowercase().starts_with("claude-")) {
            let model = req.model.clone();
            return claude.chat_stream(req).await.map_err(|e| snowflake_gateway_refusal(e, &model));
        }
        let path = if self.azure_api_version.is_some() { format!("/openai/deployments/{}/chat/completions", req.model) } else { "/chat/completions".into() };
        let databricks = self.kind == ProviderKind::Databricks;
        let snowflake = self.kind == ProviderKind::SnowflakeCortex;
        let mut body = json!({
            "model": req.model,
            "messages": openai_messages(&req.system, &req.messages),
            "stream": true,
        });
        // Databricks refuses fields it doesn't know ("Extra inputs are not
        // permitted"); its stream may still end with the usage.
        if !databricks {
            body["stream_options"] = json!({"include_usage": true});
        }
        if !req.tools.is_empty() {
            body["tools"] = req
                .tools
                .iter()
                .map(|t| {
                    let parameters = if databricks { plain_schema(&t.parameters) } else { t.parameters.clone() };
                    json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": parameters}})
                })
                .collect();
        }
        // Reasoning models refuse `temperature` and `max_tokens` (Databricks
        // names its endpoints `databricks-gpt-5…` and its gateway's models
        // `system.ai.gpt-5…`, Snowflake `openai-gpt-5…`).
        let bare = if databricks {
            let last = req.model.rsplit('.').next().unwrap_or(&req.model);
            Some(last.strip_prefix("databricks-").unwrap_or(last))
        } else if snowflake {
            req.model.strip_prefix("openai-")
        } else {
            None
        };
        let reasoning = openai_reasoning_model(bare.unwrap_or(&req.model));
        if let Some(t) = req.temperature.filter(|_| !reasoning && takes_temperature(&req.model)) {
            body["temperature"] = json!(t);
        }
        // Snowflake has deprecated `max_tokens` for every model.
        if let Some(m) = req.max_tokens {
            body[if reasoning || snowflake { "max_completion_tokens" } else { "max_tokens" }] = json!(m);
        }
        // "low": the one effort every OpenAI reasoning model takes (o-series,
        // GPT-5 and later); a server that refuses it is asked again without.
        if req.reasoning == ReasoningEffort::Least {
            if self.kind == ProviderKind::Openrouter {
                body["reasoning"] = json!({"effort": "low"});
            } else {
                body["reasoning_effort"] = json!("low");
            }
        }
        let resp = self.req(reqwest::Method::POST, &path).await?.json(&body).send().await.map_err(net)?;
        let resp = match check(resp, self.kind.as_str()).await {
            // Say why when tools went to a model that can't take them.
            Err(AiError::Provider(m)) if snowflake && !req.tools.is_empty() && !snowflake_calls_tools(&req.model) => {
                return Err(AiError::Provider(format!(
                    "{m}. On Snowflake only the Claude and OpenAI models (claude-…, openai-…) can call tools, which the assistant needs: pick one of them as the model."
                )));
            }
            Err(e @ AiError::Auth(_)) if snowflake && self.claude.is_some() => return Err(snowflake_gateway_refusal(e, &req.model)),
            // Unity Gateway governs each model service: say what's missing.
            Err(AiError::Auth(m)) if databricks && self.base.ends_with(DATABRICKS_GATEWAY) && m.contains("403") => {
                return Err(AiError::Auth(format!(
                    "{m}. Through Unity Gateway the token's user needs EXECUTE on the model service {} (and USE CATALOG and USE SCHEMA on its catalog and schema); ask the workspace admin.",
                    req.model
                )));
            }
            other => other?,
        };
        Ok(with_headers(resp, openai_stream))
    }
}

/// Whether `model` may be sent a temperature. Anthropic removed sampling
/// parameters from Claude Opus 4.7 on (and refuses any but the default on
/// Sonnet 5): a temperature there is a 400 for every request. A Claude
/// model is told one only when its name says it is older than 4.7, under
/// any provider's name for it (`claude-opus-4-7`, `anthropic/claude-opus-4.7`,
/// `anthropic.claude-opus-4-7-v1:0`, `databricks-claude-…`,
/// `system.ai.claude-…`, `claude-3-7-sonnet-20250219`). Other models take it.
pub(crate) fn takes_temperature(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    let Some(at) = m.find("claude") else { return true };
    // The version: its first numbers of one or two digits (not a date, not `v1`).
    let nums: Vec<u32> = m[at + "claude".len()..]
        .split(['-', '.', '_', ':', '@'])
        .filter(|p| !p.is_empty() && p.len() <= 2 && p.bytes().all(|b| b.is_ascii_digit()))
        .filter_map(|p| p.parse().ok())
        .take(2)
        .collect();
    match nums[..] {
        [major, minor] => (major, minor) < (4, 7),
        [major] => (major, 0) < (4, 7),
        // No version in the name (an alias): not sent, which every Claude model takes.
        _ => false,
    }
}

/// Parse an OpenAI chat-completions SSE stream (tool-call argument deltas
/// are assembled by index).
/// OpenAI's reasoning models (o1, o3, o4-mini, gpt-5…, also behind a
/// `vendor/` prefix): they take `max_completion_tokens` and no `temperature`.
pub(crate) fn openai_reasoning_model(model: &str) -> bool {
    let m = model.rsplit('/').next().unwrap_or(model).to_ascii_lowercase();
    ["o1", "o3", "o4", "gpt-5"].iter().any(|p| m.strip_prefix(p).is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '.', ':'])))
}

/// A response's events, after its headers' report (request id, rate limits).
fn with_headers(
    resp: reqwest::Response,
    parse: fn(BoxStream<'static, reqwest::Result<bytes::Bytes>>) -> BoxStream<'static, Result<ChatEvent>>,
) -> BoxStream<'static, Result<ChatEvent>> {
    let r = ModelReport::from_headers(resp.headers());
    let events = parse(resp.bytes_stream().boxed());
    if r.is_empty() { events } else { futures::stream::once(async move { Ok(ChatEvent::Report(r)) }).chain(events).boxed() }
}

/// Ends a provider's stream with an error when it stopped without saying
/// the reply was complete (no [`ChatEvent::Done`]): the connection closed
/// mid-answer, or the provider sent something this code doesn't read. What
/// came so far must not be saved as a finished answer.
fn complete_or_error(events: BoxStream<'static, Result<ChatEvent>>, provider: &'static str) -> BoxStream<'static, Result<ChatEvent>> {
    futures::stream::unfold((events, false, false), move |(mut ev, mut done, ended)| async move {
        if ended {
            return None;
        }
        match ev.next().await {
            Some(e) => {
                // An error is its own ending.
                done |= matches!(e, Ok(ChatEvent::Done { .. }) | Err(_));
                Some((e, (ev, done, false)))
            }
            None if done => None,
            None => Some((
                Err(AiError::Provider(format!("{provider}'s answer was cut off: the stream ended before the reply was complete. Try again."))),
                (ev, done, true),
            )),
        }
    })
    .boxed()
}

pub fn openai_stream(bytes: BoxStream<'static, reqwest::Result<bytes::Bytes>>) -> BoxStream<'static, Result<ChatEvent>> {
    let events = sse::events(bytes);
    let state: (BTreeMap<u64, (String, String, String)>, bool) = (BTreeMap::new(), false);
    futures::stream::unfold((Box::pin(events), state), |(mut ev, (mut calls, mut finished))| async move {
        loop {
            if finished {
                return None;
            }
            let Some(e) = ev.next().await else {
                // Stream ended: flush tool calls.
                finished = true;
                if !calls.is_empty() {
                    let out: Vec<Result<ChatEvent>> =
                        std::mem::take(&mut calls).into_values().map(|(id, name, args)| Ok(ChatEvent::ToolCall(parse_call(id, name, &args)))).collect();
                    return Some((futures::stream::iter(out).boxed(), (ev, (calls, finished))));
                }
                return Some((futures::stream::iter(vec![Ok(ChatEvent::Done { stop_reason: "end".into() })]).boxed(), (ev, (calls, finished))));
            };
            let e = match e {
                Ok(e) => e,
                Err(err) => return Some((futures::stream::iter(vec![Err(err.into())]).boxed(), (ev, (calls, true)))),
            };
            if e.data.trim() == "[DONE]" {
                finished = true;
                let mut out: Vec<Result<ChatEvent>> =
                    std::mem::take(&mut calls).into_values().map(|(id, name, args)| Ok(ChatEvent::ToolCall(parse_call(id, name, &args)))).collect();
                out.push(Ok(ChatEvent::Done { stop_reason: "stop".into() }));
                return Some((futures::stream::iter(out).boxed(), (ev, (calls, finished))));
            }
            let Ok(v) = serde_json::from_str::<Value>(&e.data) else { continue };
            if let Some(err) = v.pointer("/error/message").and_then(|m| m.as_str()) {
                return Some((futures::stream::iter(vec![Err(AiError::Provider(err.to_string()))]).boxed(), (ev, (calls, true))));
            }
            let mut out: Vec<Result<ChatEvent>> = Vec::new();
            if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
                out.push(Ok(ChatEvent::Usage {
                    input: u["prompt_tokens"].as_u64().unwrap_or(0) as u32,
                    output: u["completion_tokens"].as_u64().unwrap_or(0) as u32,
                }));
                // The model that answered and the generation's id (OpenRouter's
                // request id), the cache, reasoning and cost where given.
                out.push(Ok(ChatEvent::Report(ModelReport {
                    request_id: v["id"].as_str().filter(|i| !i.is_empty()).map(str::to_string),
                    model: v["model"].as_str().filter(|m| !m.is_empty()).map(str::to_string),
                    input_tokens: u["prompt_tokens"].as_u64().map(|n| n as u32),
                    output_tokens: u["completion_tokens"].as_u64().map(|n| n as u32),
                    cached_input_tokens: u.pointer("/prompt_tokens_details/cached_tokens").and_then(Value::as_u64).map(|n| n as u32),
                    reasoning_tokens: u.pointer("/completion_tokens_details/reasoning_tokens").and_then(Value::as_u64).map(|n| n as u32),
                    cost: u["cost"].as_f64(),
                    ..Default::default()
                })));
            }
            if let Some(choice) = v["choices"].get(0) {
                let d = &choice["delta"];
                let (said, reasoned) = openai_delta(d);
                if !reasoned.is_empty() {
                    out.push(Ok(ChatEvent::Reasoning(reasoned)));
                }
                if !said.is_empty() {
                    out.push(Ok(ChatEvent::TextDelta(said)));
                }
                for tc in d["tool_calls"].as_array().cloned().unwrap_or_default() {
                    // Servers that leave `index` out: a new id is a new call
                    // (else two calls would run together as one).
                    let id = tc["id"].as_str().filter(|i| !i.is_empty());
                    let idx = tc["index"].as_u64().unwrap_or_else(|| match (calls.last_key_value(), id) {
                        (Some((k, (last, _, _))), Some(id)) if !last.is_empty() && last != id => k + 1,
                        (Some((k, _)), _) => *k,
                        (None, _) => 0,
                    });
                    let entry = calls.entry(idx).or_insert_with(|| (String::new(), String::new(), String::new()));
                    if let Some(id) = id {
                        entry.0 = id.to_string();
                    }
                    // The name comes once (or in pieces); a server repeating it whole doesn't double it.
                    if let Some(n) = tc.pointer("/function/name").and_then(|n| n.as_str()).filter(|n| *n != entry.1) {
                        entry.1.push_str(n);
                    }
                    if let Some(a) = tc.pointer("/function/arguments").and_then(|n| n.as_str()) {
                        entry.2.push_str(a);
                    }
                }
                if let Some(reason) = choice["finish_reason"].as_str() {
                    out.extend(std::mem::take(&mut calls).into_values().map(|(id, name, args)| Ok(ChatEvent::ToolCall(parse_call(id, name, &args)))));
                    // Why it stopped ("content_filter", "length"…); [DONE] follows.
                    out.push(Ok(ChatEvent::Done { stop_reason: reason.to_string() }));
                }
            }
            if !out.is_empty() {
                return Some((futures::stream::iter(out).boxed(), (ev, (calls, finished))));
            }
        }
    })
    .flatten()
    .boxed()
}

/// The answer's text and the reasoning in one streamed `delta`. Servers
/// differ: the text is `content` as a string, or a list of parts (Mistral,
/// Databricks) where only `text` parts are the answer and `thinking` or
/// `reasoning` parts are reasoning; reasoning may also come on its own field
/// (`reasoning_content`: DeepSeek, vLLM; `reasoning`: OpenRouter, Ollama;
/// `reasoning_details`: OpenRouter). A part of a kind not known here is
/// left out of the answer, which goes into the user's SQL.
pub(crate) fn openai_delta(d: &Value) -> (String, String) {
    fn texts(v: &Value, out: &mut String) {
        match v {
            Value::String(s) => out.push_str(s),
            Value::Array(a) => a.iter().for_each(|x| texts(x, out)),
            Value::Object(o) => {
                for k in ["text", "thinking", "summary", "content"] {
                    if let Some(x) = o.get(k) {
                        texts(x, out);
                    }
                }
            }
            _ => {}
        }
    }
    let (mut said, mut reasoned) = (String::new(), String::new());
    match &d["content"] {
        Value::String(s) => said.push_str(s),
        Value::Array(parts) => {
            for p in parts {
                match p.as_str().map(|_| "text").or(p["type"].as_str()) {
                    Some("text" | "output_text") => texts(p.get("text").unwrap_or(p), &mut said),
                    Some("thinking" | "reasoning" | "reasoning_text" | "summary_text") => texts(p, &mut reasoned),
                    _ => {}
                }
            }
        }
        _ => {}
    }
    for k in ["reasoning_content", "reasoning", "reasoning_details"] {
        texts(&d[k], &mut reasoned);
    }
    (said, reasoned)
}

fn parse_call(id: String, name: String, args: &str) -> ToolCall {
    // Not a JSON object (cut off, or a bare value): kept as `_raw`, still an
    // object, as every provider wants a call's arguments sent back (Anthropic
    // refuses a later turn whose `input` isn't one).
    let arguments = if args.trim().is_empty() {
        json!({})
    } else {
        match serde_json::from_str::<Value>(args) {
            Ok(v @ Value::Object(_)) => v,
            _ => json!({"_raw": args}),
        }
    };
    ToolCall { id: if id.is_empty() { uuid::Uuid::new_v4().to_string() } else { id }, name, arguments }
}

// ------------------------------------------------------------------ Anthropic

pub struct Anthropic {
    base: String,
    key: KeySource,
    http: reqwest::Client,
    max_tokens: u32,
    /// The key as `Authorization: Bearer` (Snowflake's gateway), not `x-api-key`.
    bearer: bool,
    /// Who answers, in errors.
    label: &'static str,
}

impl Anthropic {
    fn new(base: String, key: KeySource, cfg: &ProviderConfig) -> Self {
        Anthropic { base, key, http: http(), max_tokens: cfg.max_output_tokens.unwrap_or(8192), bearer: false, label: "Anthropic" }
    }

    fn with_key(&self, r: reqwest::RequestBuilder, key: String) -> reqwest::RequestBuilder {
        let r = if self.bearer { r.bearer_auth(key) } else { r.header("x-api-key", key) };
        r.header("anthropic-version", "2023-06-01")
    }
}

pub fn anthropic_messages(messages: &[Message]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for m in messages {
        let (role, block) = match m.role {
            Role::User => ("user", vec![json!({"type": "text", "text": m.text})]),
            Role::Assistant => {
                if is_empty_turn(m) {
                    continue;
                }
                let mut b = Vec::new();
                // Anthropic refuses blank text blocks.
                if !m.text.trim().is_empty() {
                    b.push(json!({"type": "text", "text": m.text}));
                }
                for c in &m.tool_calls {
                    b.push(json!({"type": "tool_use", "id": c.id, "name": c.name, "input": c.arguments}));
                }
                ("assistant", b)
            }
            Role::Tool => ("user", vec![json!({"type": "tool_result", "tool_use_id": m.tool_call_id, "content": m.text})]),
        };
        // Merge consecutive same-role messages (tool results follow each other).
        match out.last_mut() {
            Some(last) if last["role"] == role => {
                if let Some(arr) = last["content"].as_array_mut() {
                    arr.extend(block);
                }
            }
            _ => out.push(json!({"role": role, "content": block})),
        }
    }
    out
}

#[async_trait]
impl LlmProvider for Anthropic {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Anthropic
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>> {
        let key = self.key.get().await?.ok_or_else(|| AiError::Auth("API key is not set".into()))?;
        let resp = self.with_key(self.http.get(format!("{}/models?limit=100", self.base)), key).send().await.map_err(net)?;
        let v: Value = check(resp, self.label).await?.json().await.map_err(net)?;
        Ok(v["data"]
            .as_array()
            .map(|a| a.iter().filter_map(|m| Some(ModelInfo { id: m["id"].as_str()?.into(), name: m["display_name"].as_str().map(str::to_string) })).collect())
            .unwrap_or_default())
    }

    async fn chat_stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatEvent>>> {
        let key = self.key.get().await?.ok_or_else(|| AiError::Auth("API key is not set".into()))?;
        let mut body = json!({
            "model": req.model,
            "system": req.system,
            "messages": anthropic_messages(&req.messages),
            "max_tokens": req.max_tokens.unwrap_or(self.max_tokens),
            "stream": true,
        });
        if !req.tools.is_empty() {
            body["tools"] = req.tools.iter().map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.parameters})).collect();
        }
        if let Some(t) = req.temperature.filter(|_| takes_temperature(&req.model)) {
            body["temperature"] = json!(t);
        }
        let resp = self.with_key(self.http.post(format!("{}/messages", self.base)), key).json(&body).send().await.map_err(net)?;
        let resp = check(resp, self.label).await?;
        Ok(with_headers(resp, anthropic_stream))
    }
}

pub fn anthropic_stream(bytes: BoxStream<'static, reqwest::Result<bytes::Bytes>>) -> BoxStream<'static, Result<ChatEvent>> {
    let events = sse::events(bytes);
    // block index -> (id, name, partial json)
    let blocks: BTreeMap<u64, (String, String, String)> = BTreeMap::new();
    let parsed = futures::stream::unfold((Box::pin(events), blocks, 0u32), |(mut ev, mut blocks, mut input_tokens)| async move {
        loop {
            let e = match ev.next().await? {
                Ok(e) => e,
                Err(err) => return Some((vec![Err(err.into())], (ev, blocks, input_tokens))),
            };
            let Ok(v) = serde_json::from_str::<Value>(&e.data) else { continue };
            let mut out: Vec<Result<ChatEvent>> = Vec::new();
            match v["type"].as_str().unwrap_or("") {
                "message_start" => {
                    input_tokens = v.pointer("/message/usage/input_tokens").and_then(|t| t.as_u64()).unwrap_or(0) as u32;
                    let cached = v.pointer("/message/usage/cache_read_input_tokens").and_then(Value::as_u64).map(|n| n as u32);
                    out.push(Ok(ChatEvent::Report(ModelReport {
                        model: v.pointer("/message/model").and_then(Value::as_str).map(str::to_string),
                        input_tokens: Some(input_tokens),
                        cached_input_tokens: cached,
                        ..Default::default()
                    })));
                }
                "content_block_start" => {
                    let idx = v["index"].as_u64().unwrap_or(0);
                    let b = &v["content_block"];
                    if b["type"] == "tool_use" {
                        blocks.insert(idx, (b["id"].as_str().unwrap_or("").into(), b["name"].as_str().unwrap_or("").into(), String::new()));
                    }
                }
                "content_block_delta" => {
                    let d = &v["delta"];
                    match d["type"].as_str() {
                        Some("text_delta") => out.push(Ok(ChatEvent::TextDelta(d["text"].as_str().unwrap_or("").into()))),
                        Some("thinking_delta") => out.push(Ok(ChatEvent::Reasoning(d["thinking"].as_str().unwrap_or("").into()))),
                        Some("input_json_delta") => {
                            if let Some(b) = blocks.get_mut(&v["index"].as_u64().unwrap_or(0)) {
                                b.2.push_str(d["partial_json"].as_str().unwrap_or(""));
                            }
                        }
                        _ => {}
                    }
                }
                "content_block_stop" => {
                    if let Some((id, name, args)) = blocks.remove(&v["index"].as_u64().unwrap_or(0)) {
                        out.push(Ok(ChatEvent::ToolCall(parse_call(id, name, &args))));
                    }
                }
                "message_delta" => {
                    // Why it stopped ("refusal", "max_tokens"…); message_stop follows.
                    if let Some(r) = v.pointer("/delta/stop_reason").and_then(|r| r.as_str()) {
                        out.push(Ok(ChatEvent::Done { stop_reason: r.to_string() }));
                    }
                    if let Some(o) = v.pointer("/usage/output_tokens").and_then(|t| t.as_u64()) {
                        out.push(Ok(ChatEvent::Usage { input: input_tokens, output: o as u32 }));
                        out.push(Ok(ChatEvent::Report(ModelReport { output_tokens: Some(o as u32), ..Default::default() })));
                    }
                }
                "message_stop" => out.push(Ok(ChatEvent::Done { stop_reason: "stop".into() })),
                "error" => out.push(Err(AiError::Provider(v.pointer("/error/message").and_then(|m| m.as_str()).unwrap_or("error").into()))),
                _ => {}
            }
            if !out.is_empty() {
                return Some((out, (ev, blocks, input_tokens)));
            }
        }
    })
    .flat_map(futures::stream::iter)
    .boxed();
    complete_or_error(parsed, "Anthropic")
}

// ------------------------------------------------------------------ Gemini

pub struct Gemini {
    base: String,
    key: KeySource,
    http: reqwest::Client,
    bearer: bool,
}

/// Gemini's least thinking: a level for Gemini 3 and later, else a budget
/// (0 turns it off; 2.5 Pro can't, and takes 128 at the least).
fn gemini_least_thinking(model: &str) -> Value {
    let m = model.rsplit('/').next().unwrap_or(model).to_ascii_lowercase();
    if m.starts_with("gemini-2") { json!({"thinkingBudget": if m.contains("pro") { 128 } else { 0 }}) } else { json!({"thinkingLevel": "low"}) }
}

/// Gemini accepts a subset of JSON Schema; strip unsupported keywords.
fn gemini_schema(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .filter(|(k, _)| !matches!(k.as_str(), "additionalProperties" | "$schema" | "default" | "examples"))
                .map(|(k, v)| (k.clone(), gemini_schema(v)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(gemini_schema).collect()),
        other => other.clone(),
    }
}

pub fn gemini_contents(messages: &[Message]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for m in messages {
        let (role, parts) = match m.role {
            Role::User => ("user", vec![json!({"text": m.text})]),
            Role::Assistant => {
                if is_empty_turn(m) {
                    continue;
                }
                let mut p = Vec::new();
                if !m.text.trim().is_empty() {
                    p.push(json!({"text": m.text}));
                }
                for c in &m.tool_calls {
                    p.push(json!({"functionCall": {"name": c.name, "args": c.arguments}}));
                }
                ("model", p)
            }
            Role::Tool => ("user", vec![json!({"functionResponse": {"name": m.tool_name, "response": {"result": m.text}}})]),
        };
        match out.last_mut() {
            Some(last) if last["role"] == role => {
                if let Some(arr) = last["parts"].as_array_mut() {
                    arr.extend(parts);
                }
            }
            _ => out.push(json!({"role": role, "parts": parts})),
        }
    }
    out
}

impl Gemini {
    async fn auth(&self, r: reqwest::RequestBuilder) -> Result<reqwest::RequestBuilder> {
        let key = self.key.get().await?.ok_or_else(|| AiError::Auth("API key is not set".into()))?;
        Ok(if self.bearer { r.bearer_auth(key) } else { r.header("x-goog-api-key", key) })
    }
}

#[async_trait]
impl LlmProvider for Gemini {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Gemini
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>> {
        let r = self.auth(self.http.get(format!("{}/models?pageSize=200", self.base))).await?;
        let v: Value = check(r.send().await.map_err(net)?, "Gemini").await?.json().await.map_err(net)?;
        Ok(v["models"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|m| m["supportedGenerationMethods"].as_array().is_some_and(|x| x.iter().any(|s| s == "generateContent")))
                    .filter_map(|m| {
                        Some(ModelInfo { id: m["name"].as_str()?.trim_start_matches("models/").into(), name: m["displayName"].as_str().map(str::to_string) })
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn chat_stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatEvent>>> {
        let mut body = json!({
            "systemInstruction": {"parts": [{"text": req.system}]},
            "contents": gemini_contents(&req.messages),
        });
        if !req.tools.is_empty() {
            body["tools"] = json!([{"functionDeclarations": req.tools.iter().map(|t| json!({"name": t.name, "description": t.description, "parameters": gemini_schema(&t.parameters)})).collect::<Vec<_>>()}]);
        }
        let mut gen_cfg = json!({});
        if let Some(t) = req.temperature {
            gen_cfg["temperature"] = json!(t);
        }
        if let Some(m) = req.max_tokens {
            gen_cfg["maxOutputTokens"] = json!(m);
        }
        if req.reasoning == ReasoningEffort::Least {
            gen_cfg["thinkingConfig"] = gemini_least_thinking(&req.model);
        }
        body["generationConfig"] = gen_cfg;
        let r = self.auth(self.http.post(format!("{}/models/{}:streamGenerateContent?alt=sse", self.base, req.model))).await?;
        let resp = check(r.json(&body).send().await.map_err(net)?, "Gemini").await?;
        Ok(with_headers(resp, gemini_stream))
    }
}

pub fn gemini_stream(bytes: BoxStream<'static, reqwest::Result<bytes::Bytes>>) -> BoxStream<'static, Result<ChatEvent>> {
    let parsed = sse::events(bytes)
        .map(|e| -> Vec<Result<ChatEvent>> {
            let e = match e {
                Ok(e) => e,
                Err(err) => return vec![Err(err.into())],
            };
            let Ok(v) = serde_json::from_str::<Value>(&e.data) else { return vec![] };
            // An error in the stream (quota, overload) and a blocked
            // prompt carry no candidate: said, not read as "nothing more".
            if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
                let msg = err.get("message").and_then(|m| m.as_str()).map(str::to_string).unwrap_or_else(|| err.to_string());
                return vec![Err(AiError::Provider(format!("Gemini: {msg}")))];
            }
            if let Some(r) = v.pointer("/promptFeedback/blockReason").and_then(|r| r.as_str()) {
                return vec![Ok(ChatEvent::Done { stop_reason: r.to_lowercase() })];
            }
            let mut out = Vec::new();
            for p in v.pointer("/candidates/0/content/parts").and_then(|p| p.as_array()).cloned().unwrap_or_default() {
                // A thought summary (`thought: true`) is reasoning, not the answer.
                if let Some(t) = p["text"].as_str() {
                    out.push(Ok(if p["thought"].as_bool() == Some(true) { ChatEvent::Reasoning(t.into()) } else { ChatEvent::TextDelta(t.into()) }));
                }
                if let Some(fc) = p.get("functionCall") {
                    out.push(Ok(ChatEvent::ToolCall(ToolCall {
                        id: uuid::Uuid::new_v4().to_string(),
                        name: fc["name"].as_str().unwrap_or("").into(),
                        arguments: match fc.get("args") {
                            Some(a @ Value::Object(_)) => a.clone(),
                            None | Some(Value::Null) => json!({}),
                            Some(other) => json!({"_raw": other.to_string()}),
                        },
                    })));
                }
            }
            if let Some(u) = v.get("usageMetadata")
                && v.pointer("/candidates/0/finishReason").is_some()
            {
                out.push(Ok(ChatEvent::Usage {
                    input: u["promptTokenCount"].as_u64().unwrap_or(0) as u32,
                    output: u["candidatesTokenCount"].as_u64().unwrap_or(0) as u32,
                }));
                out.push(Ok(ChatEvent::Report(ModelReport {
                    request_id: v["responseId"].as_str().map(str::to_string),
                    model: v["modelVersion"].as_str().map(str::to_string),
                    input_tokens: u["promptTokenCount"].as_u64().map(|n| n as u32),
                    output_tokens: u["candidatesTokenCount"].as_u64().map(|n| n as u32),
                    cached_input_tokens: u["cachedContentTokenCount"].as_u64().map(|n| n as u32),
                    reasoning_tokens: u["thoughtsTokenCount"].as_u64().map(|n| n as u32),
                    ..Default::default()
                })));
            }
            if let Some(r) = v.pointer("/candidates/0/finishReason").and_then(|r| r.as_str()) {
                out.push(Ok(ChatEvent::Done { stop_reason: r.to_lowercase() }));
            }
            out
        })
        .flat_map(futures::stream::iter)
        .boxed();
    complete_or_error(parsed, "Gemini")
}

// ------------------------------------------------------------------ OpenRouter browser sign-in

/// OpenRouter PKCE sign-in: opens the browser, receives a code on a loopback
/// redirect and exchanges it for a user-controlled API key.
pub async fn openrouter_sign_in(interaction: &dyn databrain_auth::Interaction) -> Result<String> {
    // OpenRouter accepts any localhost callback: a free port, and a random
    // path standing in for `state` (OpenRouter doesn't send one back), so
    // only the redirect of this sign-in is taken.
    let nonce = databrain_auth::oauth::random_token(24);
    let lb = databrain_auth::loopback::Loopback::bind("localhost", 0, &format!("/callback/{nonce}")).await?;
    let callback = lb.redirect_uri();
    let p = databrain_auth::oauth::pkce();
    let url = format!("https://openrouter.ai/auth?callback_url={}&code_challenge={}&code_challenge_method=S256", urlencode(&callback), p.challenge);
    interaction.open_url(&url).await?;
    let params = lb.wait(None, &interaction.cancel_token(), Duration::from_secs(300)).await;
    interaction.finished().await;
    let code = params?.get("code").cloned().ok_or_else(|| AiError::Auth("OpenRouter did not return a code".into()))?;
    let resp = http()
        .post("https://openrouter.ai/api/v1/auth/keys")
        .json(&json!({"code": code, "code_verifier": p.verifier, "code_challenge_method": "S256"}))
        .send()
        .await
        .map_err(net)?;
    let v: Value = check(resp, "OpenRouter").await?.json().await.map_err(net)?;
    v["key"].as_str().map(str::to_string).ok_or_else(|| AiError::Auth("OpenRouter did not return a key".into()))
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_openrouter_budget() {
        let b = openrouter_budget(
            &json!({"label": "sk-or-v1-abc", "usage": 1.25, "limit": 10, "limit_remaining": 8.75, "usage_monthly": 0.5, "is_free_tier": false}),
            Some(json!({"total_credits": 20, "total_usage": 4.5})),
        );
        assert_eq!(b.meters[0], BudgetMeter { label: "Account credits".into(), used: Some(4.5), limit: Some(20.0), remaining: Some(15.5), unit: "USD".into() });
        assert_eq!((b.meters[1].used, b.meters[1].limit, b.meters[1].remaining), (Some(1.25), Some(10.0), Some(8.75)));
        let unlimited = openrouter_budget(&json!({"usage": 3, "limit": null, "is_free_tier": true}), None);
        assert_eq!((unlimited.meters[0].limit, unlimited.plan.as_deref()), (None, Some("Free tier")));
    }

    use super::*;

    fn bytes_stream(chunks: Vec<&'static str>) -> BoxStream<'static, reqwest::Result<bytes::Bytes>> {
        futures::stream::iter(chunks.into_iter().map(|c| Ok(bytes::Bytes::from(c)))).boxed()
    }

    #[tokio::test]
    async fn parses_openai_stream_with_tool_calls() {
        let s = openai_stream(bytes_stream(vec![
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"run_query\",\"arguments\":\"{\\\"sq\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"l\\\":\\\"select 1\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\ndata: [DONE]\n\n",
        ]));
        let evs: Vec<ChatEvent> = s.map(|e| e.unwrap()).filter(|e| futures::future::ready(!matches!(e, ChatEvent::Report(_)))).collect().await;
        assert_eq!(evs[0], ChatEvent::TextDelta("Hel".into()));
        assert_eq!(evs[2], ChatEvent::ToolCall(ToolCall { id: "c1".into(), name: "run_query".into(), arguments: json!({"sql": "select 1"}) }));
        assert_eq!(evs[3], ChatEvent::Done { stop_reason: "tool_calls".into() });
        assert_eq!(evs[4], ChatEvent::Usage { input: 10, output: 5 });
        assert!(matches!(evs.last(), Some(ChatEvent::Done { .. })));
    }

    #[tokio::test]
    async fn parses_anthropic_stream() {
        let s = anthropic_stream(bytes_stream(vec![
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"describe_table\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"table\\\": \\\"users\\\"}\"}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":1}\n\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":7}}\n\ndata: {\"type\":\"message_stop\"}\n\n",
        ]));
        let evs: Vec<ChatEvent> = s.map(|e| e.unwrap()).filter(|e| futures::future::ready(!matches!(e, ChatEvent::Report(_)))).collect().await;
        assert_eq!(evs[0], ChatEvent::TextDelta("Hi".into()));
        assert_eq!(evs[1], ChatEvent::ToolCall(ToolCall { id: "t1".into(), name: "describe_table".into(), arguments: json!({"table": "users"}) }));
        assert_eq!(evs[2], ChatEvent::Usage { input: 12, output: 7 });
    }

    #[test]
    fn message_translation() {
        let call = ToolCall { id: "c".into(), name: "f".into(), arguments: json!({"a": 1}) };
        let msgs = vec![Message::user("q"), Message::assistant("", vec![call.clone()]), Message::tool(&call, "r1"), Message::tool(&call, "r2")];
        let a = anthropic_messages(&msgs);
        assert_eq!(a.len(), 3);
        assert_eq!(a[2]["content"].as_array().unwrap().len(), 2);
        let o = openai_messages("sys", &msgs);
        assert_eq!(o[0]["role"], "system");
        assert_eq!(o[2]["tool_calls"][0]["function"]["arguments"], "{\"a\":1}");
        let g = gemini_contents(&msgs);
        assert_eq!(g[1]["role"], "model");
        assert_eq!(g[2]["parts"].as_array().unwrap().len(), 2);
        assert_eq!(gemini_schema(&json!({"type":"object","additionalProperties":false})), json!({"type":"object"}));
    }

    /// An empty assistant turn (no text, no tool calls: e.g. a reply the
    /// provider blocked) saved by an older version must not become an empty
    /// `content`/`parts` list, which Anthropic and Gemini refuse with a 400.
    #[test]
    fn empty_assistant_turns_are_not_sent() {
        let call = ToolCall { id: "c".into(), name: "f".into(), arguments: json!({}) };
        let msgs = vec![
            Message::user("q"),
            Message::assistant("", vec![]),
            Message::user("again"),
            Message::assistant(" \n", vec![call.clone()]),
            Message::tool(&call, "r"),
        ];
        let a = anthropic_messages(&msgs);
        assert_eq!(a.iter().map(|m| m["role"].as_str().unwrap()).collect::<Vec<_>>(), ["user", "assistant", "user"]);
        assert!(a.iter().all(|m| !m["content"].as_array().unwrap().is_empty()), "{a:?}");
        assert!(a.iter().flat_map(|m| m["content"].as_array().unwrap()).all(|b| b["type"] != "text" || !b["text"].as_str().unwrap().trim().is_empty()));
        assert_eq!(a[0]["content"].as_array().unwrap().len(), 2, "the two user turns are merged");
        let g = gemini_contents(&msgs);
        assert_eq!(g.iter().map(|m| m["role"].as_str().unwrap()).collect::<Vec<_>>(), ["user", "model", "user"]);
        assert!(g.iter().all(|m| !m["parts"].as_array().unwrap().is_empty()), "{g:?}");
        assert_eq!(g[1]["parts"].as_array().unwrap().len(), 1, "no blank text part");
        let o = openai_messages("sys", &msgs);
        assert_eq!(o.iter().map(|m| m["role"].as_str().unwrap()).collect::<Vec<_>>(), ["system", "user", "user", "assistant", "tool"]);
        assert!(o[3]["content"].is_null());
    }

    /// Why a reply stopped reaches the agent: the specific reason comes first.
    /// A stream that ends without saying the reply is complete, an error
    /// sent inside it and a blocked prompt are reported, not read as the
    /// end of a finished answer.
    #[tokio::test]
    async fn cut_off_and_failed_streams_are_errors() {
        let all = |s: BoxStream<'static, Result<ChatEvent>>| async move {
            s.filter(|e| futures::future::ready(!matches!(e, Ok(ChatEvent::Report(_))))).collect::<Vec<_>>().await
        };
        // Anthropic: text, then the connection closes before message_stop.
        let evs = all(anthropic_stream(bytes_stream(vec![
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Half an ans\"}}\n\n",
        ])))
        .await;
        assert!(matches!(&evs[0], Ok(ChatEvent::TextDelta(t)) if t == "Half an ans"), "{evs:?}");
        assert!(matches!(evs.last(), Some(Err(AiError::Provider(m))) if m.contains("cut off")), "{evs:?}");
        assert_eq!(evs.len(), 2);
        // Gemini: an error object mid-stream.
        let evs = all(gemini_stream(bytes_stream(vec![
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Half\"}]}}]}\n\n",
            "data: {\"error\":{\"code\":429,\"message\":\"Quota exceeded\"}}\n\n",
        ])))
        .await;
        assert!(matches!(evs.last(), Some(Err(AiError::Provider(m))) if m.contains("Quota exceeded")), "{evs:?}");
        assert_eq!(evs.len(), 2, "the error ends it, once: {evs:?}");
        // Gemini: a blocked prompt says why; a complete answer is unchanged.
        let evs = all(gemini_stream(bytes_stream(vec!["data: {\"promptFeedback\":{\"blockReason\":\"SAFETY\"}}\n\n"]))).await;
        assert!(matches!(evs.as_slice(), [Ok(ChatEvent::Done { stop_reason })] if stop_reason == "safety"), "{evs:?}");
        let evs = all(gemini_stream(bytes_stream(vec![
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hi\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":3,\"candidatesTokenCount\":1}}\n\n",
        ])))
        .await;
        assert_eq!(evs.len(), 3, "{evs:?}");
        assert!(evs.iter().all(|e| e.is_ok()));
    }

    /// Tool calls sent without `index` are told apart by their id, and a
    /// name sent again whole isn't doubled.
    #[tokio::test]
    async fn openai_tool_calls_without_an_index() {
        let s = openai_stream(bytes_stream(vec![
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"a\",\"function\":{\"name\":\"run_query\",\"arguments\":\"{\\\"sql\\\":\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"a\",\"function\":{\"name\":\"run_query\",\"arguments\":\"\\\"select 1\\\"}\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"b\",\"function\":{\"name\":\"list_tables\",\"arguments\":\"{}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n",
        ]));
        let calls: Vec<ToolCall> = s.filter_map(|e| async move { if let Ok(ChatEvent::ToolCall(c)) = e { Some(c) } else { None } }).collect().await;
        assert_eq!(
            calls,
            vec![
                ToolCall { id: "a".into(), name: "run_query".into(), arguments: json!({"sql": "select 1"}) },
                ToolCall { id: "b".into(), name: "list_tables".into(), arguments: json!({}) },
            ]
        );
    }

    /// Arguments cut off mid-stream, or a value that isn't an object, are
    /// kept as `{"_raw": …}`: an object, as a later turn must send them back.
    #[tokio::test]
    async fn malformed_tool_arguments_stay_an_object() {
        let s = openai_stream(bytes_stream(vec![
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"run_query\",\"arguments\":\"{\\\"sql\\\":\\\"sel\"}}]},\"finish_reason\":\"length\"}]}\n\ndata: [DONE]\n\n",
        ]));
        let calls: Vec<ToolCall> = s.filter_map(|e| async move { if let Ok(ChatEvent::ToolCall(c)) = e { Some(c) } else { None } }).collect().await;
        assert_eq!(calls, vec![ToolCall { id: "c1".into(), name: "run_query".into(), arguments: json!({"_raw": "{\"sql\":\"sel"}) }]);
        // Anthropic: an `input` that is a string, then one that is an array.
        let s = anthropic_stream(bytes_stream(vec![
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"run_query\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"select 1\\\"\"}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"t2\",\"name\":\"list_tables\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"[1]\"}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":1}\n\ndata: {\"type\":\"message_stop\"}\n\n",
        ]));
        let calls: Vec<ToolCall> = s.filter_map(|e| async move { if let Ok(ChatEvent::ToolCall(c)) = e { Some(c) } else { None } }).collect().await;
        assert_eq!(calls.iter().map(|c| c.arguments.clone()).collect::<Vec<_>>(), [json!({"_raw": "\"select 1\""}), json!({"_raw": "[1]"})]);
        // Sent back as an object.
        let msgs = vec![Message::user("q"), Message::assistant("", calls.clone()), Message::tool(&calls[0], "r"), Message::tool(&calls[1], "r")];
        let a = anthropic_messages(&msgs);
        assert!(a[1]["content"].as_array().unwrap().iter().all(|b| b["input"].is_object()), "{a:?}");
        // Gemini: `args` that aren't an object.
        let s = gemini_stream(bytes_stream(vec![
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"run_query\",\"args\":\"select 1\"}}]},\"finishReason\":\"STOP\"}]}\n\n",
        ]));
        let calls: Vec<ToolCall> = s.filter_map(|e| async move { if let Ok(ChatEvent::ToolCall(c)) = e { Some(c) } else { None } }).collect().await;
        assert_eq!(calls[0].arguments, json!({"_raw": "\"select 1\""}));
    }

    /// A local server answering every request with `head` (status line and
    /// headers) and `body`; the requests it got, as text.
    async fn http_mock(head: &'static str, body: &'static str) -> (String, Arc<parking_lot::Mutex<Vec<String>>>) {
        http_mock_seq(head, vec![body]).await
    }

    /// [`http_mock`] answering each request with the next body (the last one again after that).
    async fn http_mock_seq(head: &'static str, bodies: Vec<&'static str>) -> (String, Arc<parking_lot::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let got = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut buf = vec![0u8; 65536];
                let mut n = 0;
                // The headers, then the body its length says.
                while let Ok(k) = s.read(&mut buf[n..]).await {
                    n += k;
                    let text = String::from_utf8_lossy(&buf[..n]).to_string();
                    let done = text.find("\r\n\r\n").is_some_and(|h| {
                        let len = text[..h]
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)));
                        n >= h + 4 + len.unwrap_or(0)
                    });
                    if k == 0 || done {
                        break;
                    }
                }
                let body = {
                    let mut g = got.lock();
                    g.push(String::from_utf8_lossy(&buf[..n]).to_string());
                    bodies[(g.len() - 1).min(bodies.len() - 1)]
                };
                let resp = format!("{head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });
        (url, seen)
    }

    /// A provider's error answers: a redirect isn't followed (the key would
    /// go with it) and says where it pointed; 401/403 are sign-in errors; a
    /// body that isn't JSON is cut to 400 characters.
    #[tokio::test]
    async fn provider_errors_redirects_and_long_bodies() {
        let (elsewhere, reached) = http_mock("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream", "data: [DONE]\n\n").await;
        let location: &'static str = Box::leak(format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {elsewhere}/v1/chat/completions").into_boxed_str());
        let (base, asked) = http_mock(location, "").await;
        let chat = || ChatRequest {
            model: "m".into(),
            system: "s".into(),
            messages: vec![Message::user("q")],
            tools: vec![],
            temperature: None,
            max_tokens: None,
            reasoning: ReasoningEffort::Default,
        };
        let provider = |base: &str, kind: ProviderKind| {
            build(kind, &ProviderConfig { base_url: Some(format!("{base}/v1")), ..Default::default() }, KeySource::Inline("sk-secret".into())).unwrap()
        };
        for kind in [ProviderKind::OpenaiCompatible, ProviderKind::Anthropic] {
            let e = provider(&base, kind).chat_stream(chat()).await.err().expect("a redirect is an error");
            assert!(matches!(&e, AiError::Config(m) if m.contains("redirects to") && m.contains(&elsewhere)), "{kind:?}: {e:?}");
        }
        assert_eq!(asked.lock().len(), 2);
        assert!(asked.lock().iter().all(|r| r.contains("sk-secret")), "the key went to the configured server only");
        assert!(reached.lock().is_empty(), "the redirect target was never contacted");

        for (head, auth) in [("HTTP/1.1 401 Unauthorized", true), ("HTTP/1.1 403 Forbidden", true), ("HTTP/1.1 500 Internal Server Error", false)] {
            let (base, _) = http_mock(head, "{\"error\":{\"message\":\"bad key\"}}").await;
            let e = provider(&base, ProviderKind::OpenaiCompatible).chat_stream(chat()).await.err().unwrap();
            match (&e, auth) {
                (AiError::Auth(m), true) | (AiError::Provider(m), false) => assert!(m.contains("bad key"), "{m}"),
                _ => panic!("{head}: {e:?}"),
            }
        }
        let long: &'static str = Box::leak(format!("<html>{}</html>", "x".repeat(1000)).into_boxed_str());
        let (base, _) = http_mock("HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/html", long).await;
        let e = provider(&base, ProviderKind::OpenaiCompatible).chat_stream(chat()).await.err().unwrap();
        let AiError::Provider(m) = e else { panic!("{e:?}") };
        let said = m.split_once(": ").unwrap().1;
        assert_eq!(said.chars().count(), 400, "{m}");
        assert!(said.starts_with("<html>xxx"));
    }

    #[test]
    fn reasoning_models_are_told_apart() {
        for m in ["o1", "o3-mini", "o4-mini-2025-04-16", "gpt-5", "gpt-5.1", "openai/gpt-5-mini", "GPT-5"] {
            assert!(openai_reasoning_model(m), "{m}");
        }
        for m in ["gpt-4o", "gpt-4.1-mini", "olympus", "o1x", "llama3", "claude-sonnet", "gpt-50"] {
            assert!(!openai_reasoning_model(m), "{m}");
        }
    }

    #[tokio::test]
    async fn streams_report_why_a_reply_stopped() {
        let s = anthropic_stream(bytes_stream(vec![
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":3}}}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"refusal\"},\"usage\":{\"output_tokens\":0}}\n\ndata: {\"type\":\"message_stop\"}\n\n",
        ]));
        let evs: Vec<ChatEvent> = s.map(|e| e.unwrap()).filter(|e| futures::future::ready(!matches!(e, ChatEvent::Report(_)))).collect().await;
        let first = evs.iter().find_map(|e| if let ChatEvent::Done { stop_reason } = e { Some(stop_reason.as_str()) } else { None });
        assert_eq!(first, Some("refusal"), "{evs:?}");
        let s = openai_stream(bytes_stream(vec!["data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"content_filter\"}]}\n\ndata: [DONE]\n\n"]));
        let evs: Vec<ChatEvent> = s.map(|e| e.unwrap()).filter(|e| futures::future::ready(!matches!(e, ChatEvent::Report(_)))).collect().await;
        let first = evs.iter().find_map(|e| if let ChatEvent::Done { stop_reason } = e { Some(stop_reason.as_str()) } else { None });
        assert_eq!(first, Some("content_filter"), "{evs:?}");
    }

    /// What each provider's stream says about the request, merged as the
    /// agent merges it; a field the stream doesn't give stays empty.
    #[tokio::test]
    async fn each_provider_reports_what_its_api_gives() {
        let report = |s: BoxStream<'static, Result<ChatEvent>>| async move {
            let mut r = ModelReport::default();
            for e in s.collect::<Vec<_>>().await.into_iter().flatten() {
                if let ChatEvent::Report(x) = e {
                    r.merge(x);
                }
            }
            r
        };
        // OpenAI (and Azure, OpenRouter, Ollama… on the same adapter): the
        // model, cache and reasoning tokens, OpenRouter's cost.
        let r = report(openai_stream(bytes_stream(vec![
            "data: {\"id\":\"gen-9\",\"model\":\"openai/gpt-5\",\"choices\":[{\"delta\":{\"content\":\"x\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"id\":\"gen-9\",\"model\":\"openai/gpt-5\",\"choices\":[],\"usage\":{\"prompt_tokens\":50,\"completion_tokens\":9,\"cost\":0.0021,\"prompt_tokens_details\":{\"cached_tokens\":32},\"completion_tokens_details\":{\"reasoning_tokens\":5}}}\n\ndata: [DONE]\n\n",
        ])))
        .await;
        assert_eq!(
            r,
            ModelReport {
                request_id: Some("gen-9".into()),
                model: Some("openai/gpt-5".into()),
                input_tokens: Some(50),
                output_tokens: Some(9),
                cached_input_tokens: Some(32),
                reasoning_tokens: Some(5),
                cost: Some(0.0021),
                ..Default::default()
            }
        );
        // A local server that sends only the usage: only that.
        let r = report(openai_stream(bytes_stream(vec!["data: {\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":2}}\n\ndata: [DONE]\n\n"])))
            .await;
        assert_eq!(r, ModelReport { input_tokens: Some(4), output_tokens: Some(2), ..Default::default() });
        // Databricks (not asked with stream_options): the usage on the last chunk, with its id and model.
        let r = report(openai_stream(bytes_stream(vec![
            "data: {\"id\":\"chatcmpl_1\",\"model\":\"databricks-claude-sonnet-4-5\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":30,\"completion_tokens\":8}}\n\ndata: [DONE]\n\n",
        ])))
        .await;
        assert_eq!(
            r,
            ModelReport {
                request_id: Some("chatcmpl_1".into()),
                model: Some("databricks-claude-sonnet-4-5".into()),
                input_tokens: Some(30),
                output_tokens: Some(8),
                ..Default::default()
            }
        );
        // A server that sends no usage at all: nothing.
        assert!(report(openai_stream(bytes_stream(vec!["data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\ndata: [DONE]\n\n"]))).await.is_empty());
        // Anthropic: the model and cache reads from message_start, output at the end.
        let r = report(anthropic_stream(bytes_stream(vec![
            "data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-sonnet-4\",\"usage\":{\"input_tokens\":20,\"cache_read_input_tokens\":16}}}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":7}}\n\ndata: {\"type\":\"message_stop\"}\n\n",
        ])))
        .await;
        assert_eq!(
            r,
            ModelReport {
                model: Some("claude-sonnet-4".into()),
                input_tokens: Some(20),
                output_tokens: Some(7),
                cached_input_tokens: Some(16),
                ..Default::default()
            }
        );
        let r = report(anthropic_stream(bytes_stream(vec![
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":3}}}\n\ndata: {\"type\":\"message_stop\"}\n\n",
        ])))
        .await;
        assert_eq!((r.model, r.cached_input_tokens, r.input_tokens), (None, None, Some(3)));
        // Gemini: the response id, model version, cached and thinking tokens.
        let r = report(gemini_stream(bytes_stream(vec![
            "data: {\"responseId\":\"resp-3\",\"modelVersion\":\"gemini-2.5-pro\",\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"x\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":11,\"candidatesTokenCount\":3,\"cachedContentTokenCount\":8,\"thoughtsTokenCount\":40}}\n\n",
        ])))
        .await;
        assert_eq!(
            r,
            ModelReport {
                request_id: Some("resp-3".into()),
                model: Some("gemini-2.5-pro".into()),
                input_tokens: Some(11),
                output_tokens: Some(3),
                cached_input_tokens: Some(8),
                reasoning_tokens: Some(40),
                ..Default::default()
            }
        );
        let r = report(gemini_stream(bytes_stream(vec![
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"x\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":1,\"candidatesTokenCount\":1}}\n\n",
        ])))
        .await;
        assert_eq!((r.request_id, r.cached_input_tokens, r.reasoning_tokens), (None, None, None));
    }

    /// The request id and rate limits in each provider's headers.
    #[test]
    fn headers_give_the_request_id_and_rate_limits() {
        use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
        let h = |pairs: &[(&'static str, &'static str)]| {
            let mut m = HeaderMap::new();
            for (k, v) in pairs {
                m.insert(HeaderName::from_static(k), HeaderValue::from_static(v));
            }
            ModelReport::from_headers(&m)
        };
        let openai = h(&[("x-request-id", "req_1"), ("x-ratelimit-remaining-requests", "499"), ("x-ratelimit-remaining-tokens", "29000")]);
        assert_eq!((openai.request_id.as_deref(), openai.requests_remaining, openai.tokens_remaining), (Some("req_1"), Some(499), Some(29000)));
        assert_eq!(h(&[("apim-request-id", "az-2")]).request_id.as_deref(), Some("az-2"), "Azure");
        let anthropic = h(&[("request-id", "req_011"), ("anthropic-ratelimit-requests-remaining", "49"), ("anthropic-ratelimit-tokens-remaining", "7000")]);
        assert_eq!((anthropic.request_id.as_deref(), anthropic.requests_remaining, anthropic.tokens_remaining), (Some("req_011"), Some(49), Some(7000)));
        assert!(h(&[("content-type", "text/event-stream")]).is_empty(), "none of them: nothing");
    }

    /// What the Databricks provider accepts as the workspace, and the
    /// addresses it refuses because the token would go elsewhere (or travel
    /// unencrypted).
    #[test]
    fn databricks_workspace_url_and_what_is_refused() {
        let base = |u: &str| base_url(ProviderKind::Databricks, &ProviderConfig { base_url: Some(u.into()), ..Default::default() });
        for (typed, want) in [
            ("https://dbc-1234abcd-5678.cloud.databricks.com", "https://dbc-1234abcd-5678.cloud.databricks.com/serving-endpoints"),
            ("adb-1.12.azuredatabricks.net", "https://adb-1.12.azuredatabricks.net/serving-endpoints"),
            (" https://ADB-1.azuredatabricks.net/ ", "https://adb-1.azuredatabricks.net/serving-endpoints"),
            ("https://dbc-1.cloud.databricks.com/serving-endpoints/", "https://dbc-1.cloud.databricks.com/serving-endpoints"),
            ("http://127.0.0.1:8080", "http://127.0.0.1:8080/serving-endpoints"),
            // Unity Gateway, when its path is given.
            ("https://dbc-1.cloud.databricks.com/ai-gateway/mlflow/v1", "https://dbc-1.cloud.databricks.com/ai-gateway/mlflow/v1"),
            ("dbc-1.cloud.databricks.com/AI-Gateway/mlflow/v1/", "https://dbc-1.cloud.databricks.com/ai-gateway/mlflow/v1"),
        ] {
            assert_eq!(base(typed).unwrap(), want, "{typed}");
        }
        for typed in [
            "",
            "  ",
            "evil.com/a",
            "dbc-1.cloud.databricks.com@evil.com",
            "evil.com#dbc-1.cloud.databricks.com",
            "dbc-1.cloud.databricks.com?x",
            "https://dbc-1.cloud.databricks.com/api/2.0",
            "https://dbc-1.cloud.databricks.com/ai-gateway",
            "evil.com/x/ai-gateway/mlflow/v1",
            "http://dbc-1.cloud.databricks.com",
        ] {
            assert!(matches!(base(typed), Err(AiError::Config(_))), "{typed}");
        }
        assert!(build(ProviderKind::Databricks, &ProviderConfig::default(), KeySource::None).is_err(), "no workspace: no provider");
        // Other kinds keep their base URL as it was.
        assert_eq!(base_url(ProviderKind::Openai, &ProviderConfig::default()).unwrap(), "https://api.openai.com/v1");
        assert_eq!(
            base_url(ProviderKind::OpenaiCompatible, &ProviderConfig { base_url: Some("http://gpu:8000/v1/".into()), ..Default::default() }).unwrap(),
            "http://gpu:8000/v1"
        );
    }

    /// Bounds leave the schema for the description; property names that
    /// happen to be keywords, and everything else, stay.
    #[test]
    fn plain_schema_moves_bounds_into_the_description() {
        let s = json!({"type": "object", "properties": {
            "limit": {"type": "integer", "minimum": 1, "maximum": 20, "description": "Rows"},
            "minimum": {"type": "string"},
            "days": {"type": "array", "minItems": 1, "items": {"type": "integer", "minimum": 0, "maximum": 6}},
            "pick": {"anyOf": [{"type": "integer", "exclusiveMinimum": 0}, {"type": "string", "maxLength": 9}]}
        }, "required": ["limit"]});
        assert_eq!(
            plain_schema(&s),
            json!({"type": "object", "properties": {
                "limit": {"type": "integer", "description": "Rows (minimum 1, maximum 20)"},
                "minimum": {"type": "string"},
                "days": {"type": "array", "description": "(minItems 1)", "items": {"type": "integer", "description": "(minimum 0, maximum 6)"}},
                "pick": {"anyOf": [{"type": "integer", "description": "(exclusiveMinimum 0)"}, {"type": "string", "description": "(maxLength 9)"}]}
            }, "required": ["limit"]})
        );
        // Every tool DataBrain gives a model passes through without a bound left.
        for t in crate::tools::specs(true) {
            let p = plain_schema(&t.parameters).to_string();
            assert!(!p.contains("\"minimum\":") && !p.contains("\"maximum\":") && !p.contains("\"minItems\":"), "{}: {p}", t.name);
        }
    }

    /// Databricks lists its chat serving endpoints (with the token, on the
    /// workspace's REST API): embedding and completion endpoints are left out.
    #[tokio::test]
    async fn databricks_models_are_its_chat_endpoints() {
        let (url, seen) = http_mock(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json",
            r#"{"endpoints":[
                {"name":"databricks-meta-llama-3-3-70b-instruct","task":"llm/v1/chat","state":{"ready":"READY"}},
                {"name":"databricks-gte-large-en","task":"llm/v1/embeddings"},
                {"name":"databricks-claude-sonnet-4-5","task":"llm/v1/chat"},
                {"name":"my-sklearn-model"},
                {"name":"legacy-completions","task":"llm/v1/completions"}
            ]}"#,
        )
        .await;
        let p =
            build(ProviderKind::Databricks, &ProviderConfig { base_url: Some(url), ..Default::default() }, KeySource::Inline("dapi-secret".into())).unwrap();
        let ids: Vec<String> = p.list_models().await.unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["databricks-claude-sonnet-4-5", "databricks-meta-llama-3-3-70b-instruct"]);
        let req = seen.lock()[0].clone();
        assert!(req.starts_with("GET /api/2.0/serving-endpoints HTTP/1.1"), "{req}");
        assert!(req.to_ascii_lowercase().contains("authorization: bearer dapi-secret"), "{req}");
    }

    /// A Databricks chat: no `stream_options` (it refuses unknown fields),
    /// tool parameters without bounds, GPT-5 endpoints get
    /// `max_completion_tokens` and no temperature; the answer's text, tool
    /// call and usage are read as from OpenAI.
    #[tokio::test]
    async fn databricks_chat_request_and_answer() {
        let (url, seen) = http_mock(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream",
            concat!(
                "data: {\"id\":\"r1\",\"model\":\"databricks-gpt-5\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Looking\"}}]}\n\n",
                "data: {\"id\":\"r1\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"get_sample_rows\",\"arguments\":\"{\\\"table\\\":\\\"t\\\"}\"}}]}}]}\n\n",
                "data: {\"id\":\"r1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":5}}\n\n",
                "data: [DONE]\n\n"
            ),
        )
        .await;
        let p =
            build(ProviderKind::Databricks, &ProviderConfig { base_url: Some(url), ..Default::default() }, KeySource::Inline("dapi-secret".into())).unwrap();
        let tool = ToolSpec {
            name: "get_sample_rows".into(),
            description: "Sample rows".into(),
            parameters: json!({"type": "object", "properties": {"table": {"type": "string"}, "limit": {"type": "integer", "minimum": 1, "maximum": 20}}}),
        };
        let req = ChatRequest {
            model: "databricks-gpt-5".into(),
            system: "s".into(),
            messages: vec![Message::user("q")],
            tools: vec![tool],
            temperature: Some(0.2),
            max_tokens: Some(1000),
            reasoning: ReasoningEffort::Default,
        };
        let evs: Vec<ChatEvent> = p.chat_stream(req).await.unwrap().map(|e| e.unwrap()).collect().await;
        assert!(evs.iter().any(|e| matches!(e, ChatEvent::TextDelta(t) if t == "Looking")), "{evs:?}");
        assert!(evs.iter().any(|e| matches!(e, ChatEvent::ToolCall(c) if c.id == "call_1" && c.arguments == json!({"table": "t"}))), "{evs:?}");
        assert!(evs.iter().any(|e| matches!(e, ChatEvent::Usage { input: 12, output: 5 })), "{evs:?}");
        let sent = seen.lock()[0].clone();
        assert!(sent.starts_with("POST /serving-endpoints/chat/completions HTTP/1.1"), "{sent}");
        let body: Value = serde_json::from_str(&sent[sent.find("\r\n\r\n").unwrap() + 4..]).unwrap();
        assert!(body.get("stream_options").is_none(), "{body}");
        assert_eq!(body["stream"], true);
        assert_eq!(body["tools"][0]["function"]["parameters"]["properties"]["limit"], json!({"type": "integer", "description": "(minimum 1, maximum 20)"}));
        assert_eq!(body["max_completion_tokens"], 1000);
        assert!(body.get("max_tokens").is_none() && body.get("temperature").is_none(), "{body}");
        // Other OpenAI-compatible providers still ask for the usage and get the schema as written.
        let (url, seen) = http_mock("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream", "data: [DONE]\n\n").await;
        let p = build(ProviderKind::OpenaiCompatible, &ProviderConfig { base_url: Some(url), ..Default::default() }, KeySource::None).unwrap();
        let tool = ToolSpec {
            name: "t".into(),
            description: "".into(),
            parameters: json!({"type": "object", "properties": {"n": {"type": "integer", "minimum": 1}}}),
        };
        let req = ChatRequest {
            model: "m".into(),
            system: "s".into(),
            messages: vec![Message::user("q")],
            tools: vec![tool],
            temperature: None,
            max_tokens: None,
            reasoning: ReasoningEffort::Default,
        };
        let _ = p.chat_stream(req).await.unwrap().collect::<Vec<_>>().await;
        let sent = seen.lock()[0].clone();
        let body: Value = serde_json::from_str(&sent[sent.find("\r\n\r\n").unwrap() + 4..]).unwrap();
        assert_eq!(body["stream_options"], json!({"include_usage": true}));
        assert_eq!(body["tools"][0]["function"]["parameters"]["properties"]["n"]["minimum"], 1);
    }

    /// What the Snowflake provider accepts as the account, and what it
    /// refuses because the token would go elsewhere (or unencrypted).
    #[test]
    fn snowflake_account_and_what_is_refused() {
        let base = |u: &str| base_url(ProviderKind::SnowflakeCortex, &ProviderConfig { base_url: Some(u.into()), ..Default::default() });
        for (typed, want) in [
            ("myorg-myaccount", "https://myorg-myaccount.snowflakecomputing.com/api/v2/cortex/v1"),
            (" MyOrg-My_Account ", "https://myorg-my-account.snowflakecomputing.com/api/v2/cortex/v1"),
            ("xy12345.eu-west-1.aws", "https://xy12345.eu-west-1.aws.snowflakecomputing.com/api/v2/cortex/v1"),
            ("https://myorg-myaccount.snowflakecomputing.com/", "https://myorg-myaccount.snowflakecomputing.com/api/v2/cortex/v1"),
            ("https://myorg-myaccount.snowflakecomputing.com/api/v2/cortex/v1", "https://myorg-myaccount.snowflakecomputing.com/api/v2/cortex/v1"),
            ("xy12345.privatelink.snowflakecomputing.com", "https://xy12345.privatelink.snowflakecomputing.com/api/v2/cortex/v1"),
            ("http://127.0.0.1:9000", "http://127.0.0.1:9000/api/v2/cortex/v1"),
            // Cortex AI Gateway, when its path is given (with an account or a URL).
            ("myorg-myaccount/api/v2/aigateways/SNOWFLAKE/v1", "https://myorg-myaccount.snowflakecomputing.com/api/v2/aigateways/SNOWFLAKE/v1"),
            (
                "https://MyOrg-MyAccount.snowflakecomputing.com/api/v2/aigateways/snowflake/v1/",
                "https://myorg-myaccount.snowflakecomputing.com/api/v2/aigateways/SNOWFLAKE/v1",
            ),
            (
                "xy12345.privatelink.snowflakecomputing.com/api/v2/aigateways/SNOWFLAKE/v1",
                "https://xy12345.privatelink.snowflakecomputing.com/api/v2/aigateways/SNOWFLAKE/v1",
            ),
            // Read as an account name: it stays on Snowflake's domain.
            ("acct.evil.com/", "https://acct.evil.com.snowflakecomputing.com/api/v2/cortex/v1"),
        ] {
            assert_eq!(base(typed).unwrap(), want, "{typed}");
        }
        for typed in [
            "",
            "acct.evil.com/x",
            "x@evil.com",
            "acct?x",
            "my account",
            "acct.snowflakecomputing.com@evil.com",
            "evil.com/acct.snowflakecomputing.com",
            "http://myorg-myaccount.snowflakecomputing.com",
            "https://myorg-myaccount.snowflakecomputing.com/api/v2/statements",
            "https://myorg-myaccount.snowflakecomputing.com/api/v2/aigateways/OTHER/v1",
            "evil.com/x/api/v2/aigateways/SNOWFLAKE/v1",
        ] {
            assert!(matches!(base(typed), Err(AiError::Config(_))), "{typed}");
        }
    }

    /// Snowflake lists the models the role may use, those that can call
    /// tools first; asked with the token at `/api/v2/cortex/models`.
    #[tokio::test]
    async fn snowflake_models_put_the_ones_with_tools_first() {
        let (url, seen) = http_mock(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json",
            r#"{"models":["llama3.1-70b","claude-sonnet-4-5","mistral-large2","openai-gpt-4.1","claude-sonnet-4-5"]}"#,
        )
        .await;
        let p = build(ProviderKind::SnowflakeCortex, &ProviderConfig { base_url: Some(url), ..Default::default() }, KeySource::Inline("pat-secret".into()))
            .unwrap();
        let ids: Vec<String> = p.list_models().await.unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["claude-sonnet-4-5", "openai-gpt-4.1", "llama3.1-70b", "mistral-large2"]);
        let req = seen.lock()[0].clone();
        assert!(req.starts_with("GET /api/v2/cortex/models HTTP/1.1"), "{req}");
        assert!(req.to_ascii_lowercase().contains("authorization: bearer pat-secret"), "{req}");
        // Objects with a name are read too.
        assert_eq!(snowflake_models(&json!({"models": [{"name": "openai-gpt-5"}]}))[0].id, "openai-gpt-5");
        assert!(snowflake_calls_tools("Claude-Opus-4-7") && snowflake_calls_tools("openai-gpt-5") && !snowflake_calls_tools("llama4-maverick"));
    }

    /// A Snowflake chat: `max_completion_tokens` (its `max_tokens` is
    /// deprecated), the usage asked for, `openai-gpt-5` treated as a reasoning
    /// model, the schema as written; the answer is read as from OpenAI.
    #[tokio::test]
    async fn snowflake_chat_request_and_answer() {
        let (url, seen) = http_mock(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream",
            concat!(
                "data: {\"id\":\"c1\",\"model\":\"claude-sonnet-4-5\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hi\"}}]}\n\n",
                "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: {\"id\":\"c1\",\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":1}}\n\n",
                "data: [DONE]\n\n"
            ),
        )
        .await;
        let p = build(ProviderKind::SnowflakeCortex, &ProviderConfig { base_url: Some(url), ..Default::default() }, KeySource::Inline("pat-secret".into()))
            .unwrap();
        let tool = ToolSpec {
            name: "t".into(),
            description: "".into(),
            parameters: json!({"type": "object", "properties": {"n": {"type": "integer", "minimum": 1}}}),
        };
        let chat = |model: &str| ChatRequest {
            model: model.into(),
            system: "s".into(),
            messages: vec![Message::user("q")],
            tools: vec![tool.clone()],
            temperature: Some(0.2),
            max_tokens: Some(800),
            reasoning: ReasoningEffort::Default,
        };
        let evs: Vec<ChatEvent> = p.chat_stream(chat("claude-sonnet-4-5")).await.unwrap().map(|e| e.unwrap()).collect().await;
        assert!(evs.iter().any(|e| matches!(e, ChatEvent::TextDelta(t) if t == "Hi")), "{evs:?}");
        assert!(evs.iter().any(|e| matches!(e, ChatEvent::Usage { input: 9, output: 1 })), "{evs:?}");
        let body = |i: usize| -> Value {
            let sent = seen.lock()[i].clone();
            assert!(sent.starts_with("POST /api/v2/cortex/v1/chat/completions HTTP/1.1"), "{sent}");
            serde_json::from_str(&sent[sent.find("\r\n\r\n").unwrap() + 4..]).unwrap()
        };
        let b = body(0);
        assert_eq!(b["max_completion_tokens"], 800);
        assert!(b.get("max_tokens").is_none(), "{b}");
        assert!(b["temperature"].as_f64().is_some_and(|t| (t - 0.2).abs() < 1e-6), "{b}");
        assert_eq!(b["stream_options"], json!({"include_usage": true}));
        assert_eq!(b["tools"][0]["function"]["parameters"]["properties"]["n"]["minimum"], 1);
        let _ = p.chat_stream(chat("openai-gpt-5")).await.unwrap().collect::<Vec<_>>().await;
        let b = body(1);
        assert_eq!(b["max_completion_tokens"], 800);
        assert!(b.get("temperature").is_none(), "a reasoning model: {b}");
    }

    /// A model that can't take tools, sent tools: Snowflake's refusal comes
    /// with what to pick instead. Without tools (inline edits), or for a
    /// Claude model, the refusal is passed on as it is.
    #[tokio::test]
    async fn snowflake_says_which_models_can_call_tools() {
        let (url, _) = http_mock("HTTP/1.1 400 Bad Request\r\nContent-Type: application/json", r#"{"message":"tools are not supported for this model"}"#).await;
        let p = build(ProviderKind::SnowflakeCortex, &ProviderConfig { base_url: Some(url), ..Default::default() }, KeySource::Inline("pat".into())).unwrap();
        let tool = ToolSpec { name: "t".into(), description: "".into(), parameters: json!({"type": "object"}) };
        let chat = |model: &str, tools: Vec<ToolSpec>| ChatRequest {
            model: model.into(),
            system: "s".into(),
            messages: vec![Message::user("q")],
            tools,
            temperature: None,
            max_tokens: None,
            reasoning: ReasoningEffort::Default,
        };
        let e = p.chat_stream(chat("llama3.1-70b", vec![tool.clone()])).await.err().unwrap().to_string();
        assert!(e.contains("tools are not supported") && e.contains("only the Claude and OpenAI models"), "{e}");
        let e = p.chat_stream(chat("llama3.1-70b", vec![])).await.err().unwrap().to_string();
        assert!(!e.contains("only the Claude"), "{e}");
        let e = p.chat_stream(chat("claude-sonnet-4-5", vec![tool])).await.err().unwrap().to_string();
        assert!(!e.contains("only the Claude"), "{e}");
    }

    /// Through Unity Gateway: the chat model services of `system.ai` and of
    /// the provider's own models' schemas, page by page, by their
    /// three-part names; embedding services are left out.
    #[tokio::test]
    async fn databricks_gateway_lists_model_services() {
        let (url, seen) = http_mock_seq(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json",
            vec![
                r#"{"model_services":[
                    {"name":"model-services/system.ai.claude-sonnet-4-5","supported_api_types":["mlflow/v1/chat/completions","anthropic/v1/messages"]},
                    {"name":"model-services/system.ai.gte-large-en","supported_api_types":["mlflow/v1/embeddings"]}
                ],"next_page_token":"p/2=="}"#,
                r#"{"model_services":[{"name":"model-services/system.ai.gpt-5-6-sol","supported_api_types":["openai/v1/chat/completions"]}]}"#,
                r#"{"model_services":[{"name":"model-services/main.ai.support_bot"}]}"#,
            ],
        )
        .await;
        let cfg = ProviderConfig {
            base_url: Some(format!("{url}/ai-gateway/mlflow/v1")),
            default_model: Some("main.ai.support_bot".into()),
            fast_model: Some("system.ai.claude-haiku-4-5".into()),
            ..Default::default()
        };
        let p = build(ProviderKind::Databricks, &cfg, KeySource::Inline("dapi-secret".into())).unwrap();
        let ids: Vec<String> = p.list_models().await.unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["main.ai.support_bot", "system.ai.claude-sonnet-4-5", "system.ai.gpt-5-6-sol"]);
        let asked: Vec<String> = seen.lock().iter().map(|r| r.lines().next().unwrap().to_string()).collect();
        assert_eq!(
            asked,
            [
                "GET /api/2.1/unity-catalog/model-services?parent=schemas%2Fsystem.ai&page_size=200 HTTP/1.1",
                "GET /api/2.1/unity-catalog/model-services?parent=schemas%2Fsystem.ai&page_size=200&page_token=p%2F2%3D%3D HTTP/1.1",
                "GET /api/2.1/unity-catalog/model-services?parent=schemas%2Fmain.ai&page_size=200 HTTP/1.1",
            ]
        );
        assert!(seen.lock()[0].to_ascii_lowercase().contains("authorization: bearer dapi-secret"));
        // Only system.ai when the provider names no model of another schema.
        assert_eq!(gateway_schemas(&ProviderConfig { default_model: Some("databricks-claude-sonnet-4-5".into()), ..Default::default() }), ["system.ai"]);
        assert_eq!(
            gateway_schemas(&ProviderConfig { default_model: Some("Main.AI.bot".into()), fast_model: Some("main.ai.other".into()), ..Default::default() }),
            ["system.ai", "main.ai"]
        );
    }

    /// Through Unity Gateway, chat goes to its Chat Completions API with the
    /// model service's name (GPT-5 there is a reasoning model too), and a
    /// 403 says the user needs EXECUTE on that model service.
    #[tokio::test]
    async fn databricks_gateway_chat_and_its_refusal() {
        let (url, seen) = http_mock(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
        )
        .await;
        let cfg = ProviderConfig { base_url: Some(format!("{url}/ai-gateway/mlflow/v1")), ..Default::default() };
        let p = build(ProviderKind::Databricks, &cfg, KeySource::Inline("dapi".into())).unwrap();
        let chat = |model: &str| ChatRequest {
            model: model.into(),
            system: "s".into(),
            messages: vec![Message::user("q")],
            tools: vec![],
            temperature: Some(0.3),
            max_tokens: Some(100),
            reasoning: ReasoningEffort::Default,
        };
        let _ = p.chat_stream(chat("system.ai.gpt-5-6-sol")).await.unwrap().collect::<Vec<_>>().await;
        let sent = seen.lock()[0].clone();
        assert!(sent.starts_with("POST /ai-gateway/mlflow/v1/chat/completions HTTP/1.1"), "{sent}");
        let body: Value = serde_json::from_str(&sent[sent.find("\r\n\r\n").unwrap() + 4..]).unwrap();
        assert_eq!(body["model"], "system.ai.gpt-5-6-sol");
        assert_eq!(body["max_completion_tokens"], 100);
        assert!(body.get("temperature").is_none() && body.get("stream_options").is_none(), "{body}");

        let (url, _) = http_mock(
            "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json",
            r#"{"error_code":"PERMISSION_DENIED","message":"User does not have EXECUTE"}"#,
        )
        .await;
        let gw = build(
            ProviderKind::Databricks,
            &ProviderConfig { base_url: Some(format!("{url}/ai-gateway/mlflow/v1")), ..Default::default() },
            KeySource::Inline("dapi".into()),
        )
        .unwrap();
        let e = gw.chat_stream(chat("main.ai.support_bot")).await.err().unwrap();
        assert!(
            matches!(&e, AiError::Auth(m) if m.contains("User does not have EXECUTE") && m.contains("EXECUTE on the model service main.ai.support_bot")),
            "{e}"
        );
        // Serving endpoints keep Databricks' message as it is.
        let se = build(ProviderKind::Databricks, &ProviderConfig { base_url: Some(url), ..Default::default() }, KeySource::Inline("dapi".into())).unwrap();
        let e = se.chat_stream(chat("databricks-claude-sonnet-4-5")).await.err().unwrap().to_string();
        assert!(!e.contains("model service"), "{e}");
    }

    /// Through Snowflake's Cortex AI Gateway: Claude goes to its Messages
    /// API (the token as the bearer, not `x-api-key`), every other model to
    /// its Chat Completions API, and the model list is the account's.
    #[tokio::test]
    async fn snowflake_gateway_sends_claude_to_its_messages_api() {
        let (url, seen) = http_mock_seq(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream",
            vec![
                concat!(
                    "data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-sonnet-4-5\",\"usage\":{\"input_tokens\":11}}}\n\n",
                    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}\n\n",
                    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
                    "data: {\"type\":\"message_stop\"}\n\n"
                ),
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hi\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                r#"{"models":["openai-gpt-5","claude-sonnet-4-5"]}"#,
            ],
        )
        .await;
        let cfg = ProviderConfig { base_url: Some(format!("{url}/api/v2/aigateways/SNOWFLAKE/v1")), ..Default::default() };
        let p = build(ProviderKind::SnowflakeCortex, &cfg, KeySource::Inline("pat-secret".into())).unwrap();
        let tool = ToolSpec { name: "t".into(), description: "d".into(), parameters: json!({"type": "object"}) };
        let chat = |model: &str| ChatRequest {
            model: model.into(),
            system: "sys".into(),
            messages: vec![Message::user("q")],
            tools: vec![tool.clone()],
            temperature: None,
            max_tokens: Some(500),
            reasoning: ReasoningEffort::Default,
        };
        let evs: Vec<ChatEvent> = p.chat_stream(chat("claude-sonnet-4-5")).await.unwrap().map(|e| e.unwrap()).collect().await;
        assert!(evs.iter().any(|e| matches!(e, ChatEvent::TextDelta(t) if t == "Hello")), "{evs:?}");
        assert!(evs.iter().any(|e| matches!(e, ChatEvent::Done { .. })), "{evs:?}");
        let sent = seen.lock()[0].clone();
        assert!(sent.starts_with("POST /api/v2/aigateways/SNOWFLAKE/v1/messages HTTP/1.1"), "{sent}");
        let head = sent[..sent.find("\r\n\r\n").unwrap()].to_ascii_lowercase();
        assert!(head.contains("authorization: bearer pat-secret") && !head.contains("x-api-key"), "{head}");
        let body: Value = serde_json::from_str(&sent[sent.find("\r\n\r\n").unwrap() + 4..]).unwrap();
        assert_eq!((body["system"].as_str(), body["max_tokens"].as_u64()), (Some("sys"), Some(500)));
        assert_eq!(body["tools"][0]["input_schema"], json!({"type": "object"}));

        let _ = p.chat_stream(chat("openai-gpt-5")).await.unwrap().collect::<Vec<_>>().await;
        assert!(seen.lock()[1].starts_with("POST /api/v2/aigateways/SNOWFLAKE/v1/chat/completions HTTP/1.1"), "{}", seen.lock()[1]);

        let ids: Vec<String> = p.list_models().await.unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["claude-sonnet-4-5", "openai-gpt-5"]);
        assert!(seen.lock()[2].starts_with("GET /api/v2/cortex/models HTTP/1.1"), "{}", seen.lock()[2]);

        // The Cortex REST API takes Claude on Chat Completions: nothing goes to /messages there.
        let (url, seen) = http_mock("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream", "data: [DONE]\n\n").await;
        let rest =
            build(ProviderKind::SnowflakeCortex, &ProviderConfig { base_url: Some(url), ..Default::default() }, KeySource::Inline("pat".into())).unwrap();
        let _ = rest.chat_stream(chat("claude-sonnet-4-5")).await.unwrap().collect::<Vec<_>>().await;
        assert!(seen.lock()[0].starts_with("POST /api/v2/cortex/v1/chat/completions HTTP/1.1"), "{}", seen.lock()[0]);
    }

    /// A 403 through the gateway, on either API, says the user needs USAGE
    /// on it and access to the model; the REST API's 403 is passed on as it is.
    #[tokio::test]
    async fn snowflake_gateway_says_what_access_it_needs() {
        let (url, _) = http_mock("HTTP/1.1 403 Forbidden\r\nContent-Type: application/json", r#"{"message":"Insufficient privileges"}"#).await;
        let gw = build(
            ProviderKind::SnowflakeCortex,
            &ProviderConfig { base_url: Some(format!("{url}/api/v2/aigateways/SNOWFLAKE/v1")), ..Default::default() },
            KeySource::Inline("pat".into()),
        )
        .unwrap();
        let chat = |model: &str| ChatRequest {
            model: model.into(),
            system: "s".into(),
            messages: vec![Message::user("q")],
            tools: vec![],
            temperature: None,
            max_tokens: None,
            reasoning: ReasoningEffort::Default,
        };
        for model in ["claude-sonnet-4-5", "openai-gpt-5"] {
            let e = gw.chat_stream(chat(model)).await.err().unwrap();
            assert!(
                matches!(&e, AiError::Auth(m) if m.contains("Insufficient privileges") && m.contains("USAGE on the gateway") && m.contains(model) && m.starts_with("snowflake_cortex")),
                "{model}: {e}"
            );
        }
        let rest =
            build(ProviderKind::SnowflakeCortex, &ProviderConfig { base_url: Some(url), ..Default::default() }, KeySource::Inline("pat".into())).unwrap();
        let e = rest.chat_stream(chat("openai-gpt-5")).await.err().unwrap().to_string();
        assert!(!e.contains("USAGE on the gateway"), "{e}");
    }

    /// Anthropic itself still gets its key as `x-api-key`.
    #[tokio::test]
    async fn anthropic_keeps_its_api_key_header() {
        let (url, seen) = http_mock("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream", "data: {\"type\":\"message_stop\"}\n\n").await;
        let p = build(ProviderKind::Anthropic, &ProviderConfig { base_url: Some(url), ..Default::default() }, KeySource::Inline("sk-ant".into())).unwrap();
        let req = ChatRequest {
            model: "claude-sonnet-4-5".into(),
            system: "s".into(),
            messages: vec![Message::user("q")],
            tools: vec![],
            temperature: None,
            max_tokens: None,
            reasoning: ReasoningEffort::Default,
        };
        let _ = p.chat_stream(req).await.unwrap().collect::<Vec<_>>().await;
        let head = seen.lock()[0].to_ascii_lowercase();
        assert!(head.contains("x-api-key: sk-ant") && !head.contains("authorization:"), "{head}");
    }

    /// The answer's text and the reasoning, however a server streams them:
    /// `content` as a string or as parts, reasoning on its own field or as
    /// thinking parts. Only text parts are the answer.
    #[test]
    fn openai_deltas_tell_the_answer_from_the_reasoning() {
        let d = |v: Value| openai_delta(&v);
        let both = |a: &str, r: &str| (a.to_string(), r.to_string());
        assert_eq!(d(json!({"content": "group by"})), both("group by", ""));
        assert_eq!(d(json!({"content": null, "reasoning_content": "first, the"})), both("", "first, the"));
        assert_eq!(d(json!({"reasoning": "hmm"})), both("", "hmm"));
        assert_eq!(d(json!({"reasoning_details": [{"type": "reasoning.text", "text": "a"}, {"type": "reasoning.summary", "summary": "b"}]})), both("", "ab"));
        // Mistral: thinking parts, then text parts.
        assert_eq!(
            d(json!({"content": [{"type": "thinking", "thinking": [{"type": "text", "text": "plan"}]}, {"type": "text", "text": " from orders"}]})),
            both(" from orders", "plan")
        );
        // Databricks (Claude with reasoning): reasoning parts with a summary.
        assert_eq!(
            d(json!({"content": [{"type": "reasoning", "summary": [{"type": "summary_text", "text": "why"}]}, {"type": "text", "text": "x"}]})),
            both("x", "why")
        );
        // A part of an unknown kind isn't put into the SQL.
        assert_eq!(d(json!({"content": [{"type": "image_url", "image_url": {"url": "u"}}, "plain"]})), both("plain", ""));
        assert_eq!(d(json!({})), both("", ""));
    }

    /// Reasoning reaches the stream as `Reasoning`, from each adapter; the
    /// answer's text stays `TextDelta`.
    #[tokio::test]
    async fn every_adapter_streams_reasoning_apart_from_the_answer() {
        let kinds = |evs: Vec<Result<ChatEvent>>| -> Vec<String> {
            evs.into_iter()
                .filter_map(|e| match e.unwrap() {
                    ChatEvent::TextDelta(t) => Some(format!("text:{t}")),
                    ChatEvent::Reasoning(t) => Some(format!("reasoning:{t}")),
                    _ => None,
                })
                .collect()
        };
        let openai = openai_stream(bytes_stream(vec![
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":[{\"type\":\"text\",\"text\":\"sql\"}]},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
        ]))
        .collect::<Vec<_>>()
        .await;
        assert_eq!(kinds(openai), ["reasoning:think", "text:sql"]);
        let anthropic = anthropic_stream(bytes_stream(vec![
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"think\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"sql\"}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        ]))
        .collect::<Vec<_>>()
        .await;
        assert_eq!(kinds(anthropic), ["reasoning:think", "text:sql"]);
        let gemini = gemini_stream(bytes_stream(vec![
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"think\",\"thought\":true},{\"text\":\"sql\"}]},\"finishReason\":\"STOP\"}]}\n\n",
        ]))
        .collect::<Vec<_>>()
        .await;
        assert_eq!(kinds(gemini), ["reasoning:think", "text:sql"]);
    }

    /// How each adapter asks a reasoning model to reason as little as it
    /// may; nothing is sent by default.
    #[tokio::test]
    async fn least_reasoning_is_asked_the_way_each_api_takes_it() {
        let sent_body = |sent: &str| -> Value { serde_json::from_str(&sent[sent.find("\r\n\r\n").unwrap() + 4..]).unwrap() };
        let chat = |model: &str, reasoning| ChatRequest {
            model: model.into(),
            system: "s".into(),
            messages: vec![Message::user("q")],
            tools: vec![],
            temperature: None,
            max_tokens: None,
            reasoning,
        };
        for (kind, model, field, want) in [
            (ProviderKind::Openai, "gpt-5-mini", "/reasoning_effort", json!("low")),
            (ProviderKind::OpenaiCompatible, "deepseek-r1", "/reasoning_effort", json!("low")),
            (ProviderKind::Openrouter, "openai/o4-mini", "/reasoning", json!({"effort": "low"})),
        ] {
            let (url, seen) = http_mock("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream", "data: [DONE]\n\n").await;
            let p = build(kind, &ProviderConfig { base_url: Some(url), ..Default::default() }, KeySource::None).unwrap();
            let _ = p.chat_stream(chat(model, ReasoningEffort::Least)).await.unwrap().collect::<Vec<_>>().await;
            let _ = p.chat_stream(chat(model, ReasoningEffort::Default)).await.unwrap().collect::<Vec<_>>().await;
            let sent = seen.lock().clone();
            let (least, default) = (sent_body(&sent[0]), sent_body(&sent[1]));
            assert_eq!(least.pointer(field), Some(&want), "{model}: {least}");
            assert!(default.get("reasoning_effort").is_none() && default.get("reasoning").is_none(), "{model}: {default}");
        }
        for (model, want) in [
            ("gemini-2.5-flash", json!({"thinkingBudget": 0})),
            ("gemini-2.5-pro", json!({"thinkingBudget": 128})),
            ("gemini-3-pro-preview", json!({"thinkingLevel": "low"})),
        ] {
            let (url, seen) = http_mock(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream",
                "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"x\"}]},\"finishReason\":\"STOP\"}]}\n\n",
            )
            .await;
            let p = build(ProviderKind::Gemini, &ProviderConfig { base_url: Some(url), ..Default::default() }, KeySource::Inline("k".into())).unwrap();
            let _ = p.chat_stream(chat(model, ReasoningEffort::Least)).await.unwrap().collect::<Vec<_>>().await;
            let _ = p.chat_stream(chat(model, ReasoningEffort::Default)).await.unwrap().collect::<Vec<_>>().await;
            let sent = seen.lock().clone();
            assert_eq!(sent_body(&sent[0])["generationConfig"]["thinkingConfig"], want, "{model}");
            assert!(sent_body(&sent[1])["generationConfig"].get("thinkingConfig").is_none(), "{model}");
        }
    }

    /// Claude 4.7 and later refuse a temperature, under every provider's
    /// name for them; older Claude models and other models still get it.
    #[test]
    fn claude_4_7_and_later_get_no_temperature() {
        for m in [
            "claude-opus-4-7",
            "claude-opus-4-8",
            "claude-sonnet-5",
            "claude-opus-5-20261101",
            "anthropic/claude-opus-4.7",
            "anthropic.claude-opus-4-7-v1:0",
            "databricks-claude-opus-4-7",
            "system.ai.claude-sonnet-5",
            "claude-latest",
        ] {
            assert!(!takes_temperature(m), "{m}");
        }
        for m in [
            "claude-sonnet-4-5",
            "claude-sonnet-4-5-20250929",
            "claude-opus-4-6",
            "claude-opus-4-20250514",
            "claude-haiku-4-5",
            "claude-3-7-sonnet-20250219",
            "anthropic/claude-sonnet-4.5",
            "anthropic.claude-3-5-sonnet-20241022-v2:0",
            "databricks-claude-sonnet-4-5",
            "gpt-4.1",
            "gemini-2.5-flash",
            "llama3.1-70b",
        ] {
            assert!(takes_temperature(m), "{m}");
        }
    }

    /// The request itself: no temperature for Claude Opus 4.7 from the
    /// Anthropic adapter or an OpenAI-compatible one; Sonnet 4.5 keeps it.
    #[tokio::test]
    async fn claude_requests_leave_the_temperature_out_from_4_7() {
        let body = |sent: &str| -> Value { serde_json::from_str(&sent[sent.find("\r\n\r\n").unwrap() + 4..]).unwrap() };
        let chat = |model: &str| ChatRequest {
            model: model.into(),
            system: "s".into(),
            messages: vec![Message::user("q")],
            tools: vec![],
            temperature: Some(0.2),
            max_tokens: Some(100),
            reasoning: ReasoningEffort::Default,
        };
        for kind in [ProviderKind::Anthropic, ProviderKind::Openrouter] {
            let stream = if kind == ProviderKind::Anthropic { "data: {\"type\":\"message_stop\"}\n\n" } else { "data: [DONE]\n\n" };
            let (url, seen) = http_mock("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream", stream).await;
            let p = build(kind, &ProviderConfig { base_url: Some(url), ..Default::default() }, KeySource::Inline("k".into())).unwrap();
            let name = |m: &str| if kind == ProviderKind::Openrouter { format!("anthropic/{m}") } else { m.to_string() };
            let _ = p.chat_stream(chat(&name("claude-opus-4-7"))).await.unwrap().collect::<Vec<_>>().await;
            let _ = p.chat_stream(chat(&name("claude-sonnet-4-5"))).await.unwrap().collect::<Vec<_>>().await;
            let sent = seen.lock().clone();
            assert!(body(&sent[0]).get("temperature").is_none(), "{kind:?}: {}", body(&sent[0]));
            assert!(body(&sent[1])["temperature"].as_f64().is_some_and(|t| (t - 0.2).abs() < 1e-6), "{kind:?}: {}", body(&sent[1]));
        }
    }
}
