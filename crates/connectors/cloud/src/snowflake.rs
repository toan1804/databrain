//! Snowflake via the driver REST protocol (the same endpoints the official
//! connectors use): `session/v1/login-request` + `queries/v1/query-request`.
//!
//! Auth: password (+ MFA push/passcode), key pair (`SNOWFLAKE_JWT`),
//! programmatic access token, OAuth (Snowflake OAuth security integration or
//! External OAuth via your IdP, browser + PKCE) and `externalbrowser` SAML
//! SSO. Results are requested as JSON (`JSON` result format) and large
//! results are downloaded chunk by chunk.

use std::io::Read;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use databrain_auth::{AuthContext, AuthMethodKind, ClientAuthStyle, Credential, CredentialSource, Interaction, OAuthConfig, now_secs};
use databrain_connector_core::value::Column;
use databrain_connector_core::{
    Capabilities, ColType, ColumnInfo, ConnectionConfig, Connector, ConnectorError, ConnectorInfo, ConnectorKind, CostEstimate, DbObject, ErrorKind,
    ExecOptions, ExecSummary, FieldSpec, ForeignKey, ObjectDetail, ObjectKind, QueryStream, Result, SchemaInfo, Session, StreamEvent, StreamSender,
    TableColumns, Value, quote_ident,
};
use secrecy::ExposeSecret;
use serde_json::json;
use tokio::sync::Mutex;

use crate::common::{Backoff, RowSink, http, net_err, truncate};

/// A string literal in Snowflake's own escaping: a backslash is an escape
/// there, so a name holding `\'` must not end the literal early.
fn quote_literal(s: &str) -> String {
    databrain_connector_core::sql::quote_string(s, databrain_connector_core::ConnectorKind::Snowflake)
}

#[derive(Debug, Default)]
pub struct SnowflakeConnector;

impl SnowflakeConnector {
    pub fn new() -> Self {
        Self
    }
}

/// Account locator/org-account as used in the URL (`xy12345.eu-west-1`, `myorg-myacct`).
fn account(cfg: &ConnectionConfig) -> Result<String> {
    let a = cfg
        .opt("account")
        .map(str::to_string)
        .or_else(|| cfg.host.as_deref().map(|h| h.trim_end_matches(".snowflakecomputing.com").to_string()))
        .map(|a| a.trim().trim_start_matches("https://").trim_end_matches('/').trim_end_matches(".snowflakecomputing.com").to_string())
        .filter(|a| !a.is_empty())
        .ok_or_else(|| ConnectorError::config("Snowflake account identifier is required (e.g. myorg-myaccount)"))?;
    // It becomes the host the password or key goes to: nothing that could
    // end the host name (`acct.evil.com/`, `x@evil.com`).
    if !a.split('.').all(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')) {
        return Err(ConnectorError::config(format!(
            "\"{a}\" is not a Snowflake account identifier: use letters, digits, '-', '_' and '.' (e.g. myorg-myaccount or xy12345.eu-west-1)"
        )));
    }
    Ok(a)
}

/// The host requests and credentials go to: the host set on the connection
/// (checked, see [`crate::common::checked_host`]), else the account's.
fn host(cfg: &ConnectionConfig, account: &str) -> Result<String> {
    match cfg.host.as_deref().filter(|h| h.contains('.')) {
        Some(h) => crate::common::checked_host(h).map_err(ConnectorError::config),
        None => Ok(format!("{account}.snowflakecomputing.com")),
    }
}

/// Account name for JWT claims: upper-cased, without region/cloud segments.
fn jwt_account(account: &str) -> String {
    let a = account.split('.').next().unwrap_or(account);
    a.to_ascii_uppercase()
}

#[async_trait]
impl Connector for SnowflakeConnector {
    fn validate(&self, cfg: &ConnectionConfig) -> std::result::Result<(), String> {
        if cfg.opt("account").is_none() && cfg.host.as_deref().is_none_or(str::is_empty) {
            return Err("Snowflake account identifier is required".into());
        }
        let acct = account(cfg).map_err(|e| e.message)?;
        host(cfg, &acct).map_err(|e| e.message)?;
        Ok(())
    }

    fn info(&self) -> ConnectorInfo {
        ConnectorInfo {
            kind: ConnectorKind::Snowflake,
            traits: ConnectorKind::Snowflake.traits(),
            display_name: "Snowflake",
            default_port: None,
            uses_file: false,
            auth_methods: vec![
                AuthMethodKind::ExternalBrowser,
                AuthMethodKind::OauthBrowser,
                AuthMethodKind::ApiToken,
                AuthMethodKind::KeyPair,
                AuthMethodKind::Password,
            ],
            capabilities: Capabilities { ssh: false },
            fields: vec![
                FieldSpec::new("account", "Account identifier").required().placeholder("myorg-myaccount or xy12345.eu-west-1"),
                FieldSpec::new("warehouse", "Warehouse").placeholder("COMPUTE_WH"),
                FieldSpec::new("database", "Database").placeholder("(optional)"),
                FieldSpec::new("schema", "Schema").placeholder("PUBLIC"),
                FieldSpec::new(ARRAY_BINDS_OPTION, "Array binds for loads (beta)").placeholder("off").help(
                    "on: job loads and \"Load into…\" send the rows as arrays bound to one INSERT (as the official drivers' executemany), much faster than INSERTs of SQL text. Off by default until it has been tried against live accounts.",
                ),
                FieldSpec::new("role", "Role").placeholder("(optional)"),
                FieldSpec::new("authenticator", "Okta URL")
                    .placeholder("(optional) https://myorg.okta.com for native SSO")
                    .help("Leave empty for external browser SSO"),
            ],
            note: Some("Browser SSO uses your identity provider via Snowflake. OAuth needs a security integration client ID."),
        }
    }

    fn auth_context(&self, cfg: &ConnectionConfig) -> AuthContext {
        // Nowhere to sign in when the account or host isn't one (validate says why).
        let h = account(cfg).and_then(|a| host(cfg, &a)).unwrap_or_default();
        let p = cfg.auth.oauth_params().cloned().unwrap_or_default();
        let mut scopes: Vec<String> = p.scopes.as_deref().map(|s| s.split_whitespace().map(str::to_string).collect()).unwrap_or_default();
        if scopes.is_empty() {
            if let Some(r) = cfg.opt("role") {
                scopes.push(format!("session:role:{r}"));
            }
            scopes.push("refresh_token".into());
        }
        AuthContext {
            oauth: Some(OAuthConfig {
                provider: "Snowflake".into(),
                authorize_url: p.authorize_url.clone().unwrap_or_else(|| format!("https://{h}/oauth/authorize")),
                token_url: p.token_url.clone().unwrap_or_else(|| format!("https://{h}/oauth/token-request")),
                device_url: None,
                revoke_url: None,
                client_id: p.client_id.unwrap_or_default(),
                client_secret: None,
                scopes,
                redirect_host: "127.0.0.1".into(),
                redirect_port: p.redirect_port,
                redirect_path: "/".into(),
                extra_authorize_params: vec![],
                client_auth: ClientAuthStyle::Basic,
            }),
            cli: None,
            google_scopes: vec![],
        }
    }

    async fn connect(&self, cfg: &ConnectionConfig, creds: Arc<dyn CredentialSource>) -> Result<Box<dyn Session>> {
        let acct = account(cfg)?;
        let base = format!("https://{}", host(cfg, &acct)?);
        let http = http();
        let token = login(&http, &base, &acct, cfg, creds.as_ref()).await?;
        let inner = Arc::new(Inner {
            base,
            http,
            token: Mutex::new(token),
            request_seq: std::sync::atomic::AtomicU64::new(1),
            state: databrain_connector_core::conn_state::ConnState::new(),
            array_binds: cfg.opt(ARRAY_BINDS_OPTION).is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "on" | "true" | "yes" | "1")),
        });
        Ok(Box::new(SfSession(inner)))
    }
}

struct Tokens {
    session: String,
    master: String,
    /// `CLIENT_STAGE_ARRAY_BINDING_THRESHOLD` from the login: past this many
    /// bound values the official drivers stage the binds in files.
    bind_threshold: Option<usize>,
}

/// A session parameter from the login response's `parameters` list.
fn login_parameter(v: &serde_json::Value, name: &str) -> Option<usize> {
    let p = v.pointer("/data/parameters")?.as_array()?.iter().find(|p| p["name"].as_str() == Some(name))?;
    p["value"].as_u64().map(|n| n as usize).or_else(|| p["value"].as_str().and_then(|s| s.parse().ok()))
}

fn client_env() -> serde_json::Value {
    json!({
        "APPLICATION": "DataBrain",
        "OS": std::env::consts::OS,
        "OS_VERSION": "",
        "OCSP_MODE": "FAIL_OPEN",
    })
}

async fn login(http: &reqwest::Client, base: &str, acct: &str, cfg: &ConnectionConfig, creds: &dyn CredentialSource) -> Result<Tokens> {
    let mut data = json!({
        "CLIENT_APP_ID": "DataBrain",
        "CLIENT_APP_VERSION": env!("CARGO_PKG_VERSION"),
        "ACCOUNT_NAME": jwt_account(acct),
        "CLIENT_ENVIRONMENT": client_env(),
        "SESSION_PARAMETERS": {
            "CLIENT_SESSION_KEEP_ALIVE": true,
            "QUERY_RESULT_FORMAT": "JSON",
            "TIMESTAMP_OUTPUT_FORMAT": "YYYY-MM-DD HH24:MI:SS.FF6 TZHTZM",
        },
    });
    match creds.get().await? {
        Credential::Password { user, password } => {
            data["LOGIN_NAME"] = user.into();
            data["PASSWORD"] = password.expose_secret().into();
            if let Some(code) = cfg.opt("passcode") {
                data["EXT_AUTHN_DUO_METHOD"] = "passcode".into();
                data["PASSCODE"] = code.into();
            }
        }
        Credential::Bearer { token, user } => {
            // PAT and OAuth tokens both use the OAUTH authenticator.
            data["AUTHENTICATOR"] = if cfg.auth.kind() == AuthMethodKind::ApiToken { "PROGRAMMATIC_ACCESS_TOKEN" } else { "OAUTH" }.into();
            data["TOKEN"] = token.expose_secret().into();
            if let Some(u) = user {
                data["LOGIN_NAME"] = u.into();
            }
        }
        Credential::KeyPair { user, private_key_pem, passphrase } => {
            let key = databrain_auth::jwt::parse_private_key(private_key_pem.expose_secret(), passphrase.as_ref().map(|p| p.expose_secret()))
                .map_err(|e| ConnectorError::new(ErrorKind::Auth, e.to_string()))?;
            let fp = databrain_auth::jwt::public_key_fingerprint(&key).map_err(|e| ConnectorError::new(ErrorKind::Auth, e.to_string()))?;
            let qual = format!("{}.{}", jwt_account(acct), user.to_ascii_uppercase());
            let now = now_secs();
            let jwt = databrain_auth::jwt::sign_rs256(
                &key,
                &json!({"alg": "RS256", "typ": "JWT"}),
                &json!({"iss": format!("{qual}.{fp}"), "sub": qual, "iat": now, "exp": now + 3540}),
            )
            .map_err(|e| ConnectorError::new(ErrorKind::Auth, e.to_string()))?;
            data["AUTHENTICATOR"] = "SNOWFLAKE_JWT".into();
            data["LOGIN_NAME"] = user.into();
            data["TOKEN"] = jwt.into();
        }
        Credential::ExternalBrowser { user, interaction } => {
            let (token, proof) = external_browser(http, base, acct, &user, interaction.as_ref()).await?;
            data["AUTHENTICATOR"] = "EXTERNALBROWSER".into();
            data["LOGIN_NAME"] = user.into();
            data["TOKEN"] = token.into();
            data["PROOF_KEY"] = proof.into();
        }
        Credential::None => return Err(ConnectorError::config("Snowflake requires authentication")),
    }
    let mut q: Vec<(&str, String)> = vec![("request_id", uuid::Uuid::new_v4().to_string())];
    for (k, param) in [("warehouse", "warehouse"), ("databaseName", "database"), ("schemaName", "schema"), ("roleName", "role")] {
        let v = if param == "database" { cfg.opt("database").or(cfg.database.as_deref().filter(|d| !d.is_empty())) } else { cfg.opt(param) };
        if let Some(v) = v {
            q.push((k, v.to_string()));
        }
    }
    let resp = http
        .post(format!("{base}/session/v1/login-request"))
        .query(&q)
        .header("Accept", "application/json")
        .json(&json!({ "data": data }))
        .send()
        .await
        .map_err(net_err)?;
    let v: serde_json::Value = resp.json().await.map_err(net_err)?;
    if !v["success"].as_bool().unwrap_or(false) {
        let code = v["code"].as_str().unwrap_or_default();
        let msg = v["message"].as_str().unwrap_or("login failed");
        let kind = if code == "390100" || code == "390144" || code == "394304" { ErrorKind::Auth } else { ErrorKind::Connection };
        if matches!(code, "390303" | "390318") {
            creds.invalidate().await;
        }
        return Err(ConnectorError::new(kind, msg.to_string()).with_code(code.to_string()));
    }
    Ok(Tokens {
        session: v.pointer("/data/token").and_then(|t| t.as_str()).unwrap_or_default().to_string(),
        master: v.pointer("/data/masterToken").and_then(|t| t.as_str()).unwrap_or_default().to_string(),
        bind_threshold: login_parameter(&v, "CLIENT_STAGE_ARRAY_BINDING_THRESHOLD"),
    })
}

/// `externalbrowser` SAML SSO: ask Snowflake for the IdP URL, open it, and
/// receive the SAML token on a loopback listener.
async fn external_browser(http: &reqwest::Client, base: &str, acct: &str, user: &str, ui: &dyn Interaction) -> Result<(String, String)> {
    if !ui.interactive() {
        return Err(ConnectorError::new(ErrorKind::Auth, "sign-in required"));
    }
    // Snowflake's SSO page hands the token over from its own origin.
    let lb = databrain_auth::loopback::Loopback::bind("localhost", 0, "/").await?.allow_origins(&[".snowflakecomputing.com", ".snowflakecomputing.cn"]);
    let port = lb.port();
    let resp = http
        .post(format!("{base}/session/authenticator-request"))
        .json(&json!({ "data": {
            "ACCOUNT_NAME": jwt_account(acct),
            "LOGIN_NAME": user,
            "AUTHENTICATOR": "EXTERNALBROWSER",
            "BROWSER_MODE_REDIRECT_PORT": port.to_string(),
            "CLIENT_APP_ID": "DataBrain",
            "CLIENT_APP_VERSION": env!("CARGO_PKG_VERSION"),
        }}))
        .send()
        .await
        .map_err(net_err)?;
    let v: serde_json::Value = resp.json().await.map_err(net_err)?;
    if !v["success"].as_bool().unwrap_or(false) {
        return Err(ConnectorError::new(ErrorKind::Auth, v["message"].as_str().unwrap_or("SSO request failed").to_string()));
    }
    let sso = v.pointer("/data/ssoUrl").and_then(|s| s.as_str()).unwrap_or_default().to_string();
    let proof = v.pointer("/data/proofKey").and_then(|s| s.as_str()).unwrap_or_default().to_string();
    ui.open_url(&sso).await?;
    let params = lb.wait(None, &ui.cancel_token(), Duration::from_secs(300)).await;
    ui.finished().await;
    let params = params?;
    let token = params.get("token").cloned().ok_or_else(|| ConnectorError::new(ErrorKind::Auth, "the SSO redirect did not include a token"))?;
    Ok((token, proof))
}

pub struct SfSession(Arc<Inner>);

/// Rows an INSERT says it inserted (`number of rows inserted`).
fn inserted_rows(data: &serde_json::Value) -> Option<u64> {
    let v = data.pointer("/rowset/0/0")?;
    v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

struct Inner {
    base: String,
    http: reqwest::Client,
    token: Mutex<Tokens>,
    request_seq: std::sync::atomic::AtomicU64,
    /// Transactions and settings, followed from the statements run.
    state: databrain_connector_core::conn_state::ConnState,
    /// Loads bind arrays of rows ([`ARRAY_BINDS_OPTION`]).
    array_binds: bool,
}

/// Connection option: loads send their rows as array binds (one INSERT,
/// each column's values bound as an array), not INSERTs of SQL text. Off
/// by default until tried against live accounts.
pub const ARRAY_BINDS_OPTION: &str = "array_binds";

fn col_type(rt: &serde_json::Value) -> (ColType, String) {
    let t = rt["type"].as_str().unwrap_or("text").to_ascii_lowercase();
    let scale = rt["scale"].as_i64().unwrap_or(0);
    let precision = rt["precision"].as_i64().unwrap_or(38);
    let ct = match t.as_str() {
        "fixed" if scale == 0 && precision <= 18 => ColType::Int64,
        "fixed" => ColType::Utf8,
        "real" => ColType::Float64,
        "boolean" => ColType::Bool,
        "date" => ColType::Date,
        "time" => ColType::Time,
        "timestamp_ntz" => ColType::Timestamp,
        "timestamp_ltz" | "timestamp_tz" => ColType::TimestampTz,
        "binary" => ColType::Binary,
        _ => ColType::Utf8,
    };
    let db = match t.as_str() {
        "fixed" if scale == 0 => format!("number({precision})"),
        "fixed" => format!("number({precision},{scale})"),
        "text" => match rt["length"].as_i64() {
            Some(n) if n > 0 && n < 16_777_216 => format!("varchar({n})"),
            _ => "varchar".into(),
        },
        other => other.to_string(),
    };
    (ct, db)
}

/// Snowflake JSON rowsets encode dates/times as epoch numbers in strings.
fn sf_cell(t: ColType, v: &serde_json::Value) -> Value {
    let Some(s) = v.as_str() else {
        return if v.is_null() { Value::Null } else { Value::Text(v.to_string()) };
    };
    let secs_to_micros = |s: &str| -> Option<i64> {
        let (i, f) = s.split_once('.').unwrap_or((s, ""));
        let whole: i64 = i.parse().ok()?;
        let mut frac = f.chars().take(6).collect::<String>();
        while frac.len() < 6 {
            frac.push('0');
        }
        let fr: i64 = frac.parse().unwrap_or(0);
        Some(whole * 1_000_000 + if whole < 0 || i.starts_with('-') { -fr } else { fr })
    };
    match t {
        ColType::Int64 => s.parse().map(Value::Int).unwrap_or_else(|_| Value::Text(s.into())),
        ColType::Float64 => s.parse().map(Value::Float).unwrap_or_else(|_| Value::Text(s.into())),
        ColType::Bool => Value::Bool(s == "1" || s.eq_ignore_ascii_case("true")),
        ColType::Date => s.parse::<i32>().map(Value::Date).unwrap_or_else(|_| Value::Text(s.into())),
        ColType::Time => secs_to_micros(s).map(Value::Time).unwrap_or_else(|| Value::Text(s.into())),
        ColType::Timestamp => secs_to_micros(s).map(Value::Timestamp).unwrap_or_else(|| Value::Text(s.into())),
        ColType::TimestampTz => {
            // timestamp_tz: "<epoch.frac> <offset minutes + 1440>"
            let epoch = s.split_whitespace().next().unwrap_or(s);
            secs_to_micros(epoch).map(Value::TimestampTz).unwrap_or_else(|| Value::Text(s.into()))
        }
        ColType::Binary => crate::common::decode_hex(s).map(Value::Bytes).unwrap_or_else(|| Value::Text(s.into())),
        _ => Value::Text(s.to_string()),
    }
}

impl Inner {
    async fn post(&self, path: &str, body: serde_json::Value) -> Result<serde_json::Value> {
        self.post_as(path, &uuid::Uuid::new_v4().to_string(), body).await
    }

    /// POST with this `requestId`, the one an abort names (one per request:
    /// `path` carries none of its own).
    async fn post_as(&self, path: &str, request_id: &str, body: serde_json::Value) -> Result<serde_json::Value> {
        let tok = self.token.lock().await.session.clone();
        let resp = self
            .http
            .post(format!("{}{path}", self.base))
            .query(&[("requestId", request_id)])
            .header("Accept", "application/snowflake")
            .header("Authorization", format!("Snowflake Token=\"{tok}\""))
            .json(&body)
            .send()
            .await
            .map_err(net_err)?;
        let status = resp.status();
        let text = resp.text().await.map_err(net_err)?;
        let v: serde_json::Value =
            serde_json::from_str(&text).map_err(|_| ConnectorError::connection(format!("Snowflake ({status}): {}", truncate(&text, 300))))?;
        // Session expired: renew with the master token and retry once.
        if v["code"].as_str() == Some("390112") {
            self.renew().await?;
            return Box::pin(self.post_as(path, request_id, body)).await;
        }
        Ok(v)
    }

    async fn get(&self, path: &str) -> Result<serde_json::Value> {
        let tok = self.token.lock().await.session.clone();
        let resp = self
            .http
            .get(format!("{}{path}", self.base))
            .header("Accept", "application/snowflake")
            .header("Authorization", format!("Snowflake Token=\"{tok}\""))
            .send()
            .await
            .map_err(net_err)?;
        resp.json().await.map_err(net_err)
    }

    async fn renew(&self) -> Result<()> {
        let mut t = self.token.lock().await;
        let resp = self
            .http
            .post(format!("{}/session/token-request", self.base))
            .query(&[("requestId", uuid::Uuid::new_v4().to_string())])
            .header("Accept", "application/snowflake")
            .header("Authorization", format!("Snowflake Token=\"{}\"", t.master))
            .json(&json!({ "oldSessionToken": t.session, "requestType": "RENEW" }))
            .send()
            .await
            .map_err(net_err)?;
        let v: serde_json::Value = resp.json().await.map_err(net_err)?;
        if !v["success"].as_bool().unwrap_or(false) {
            return Err(ConnectorError::new(ErrorKind::Connection, "Snowflake session expired; reconnect"));
        }
        t.session = v.pointer("/data/sessionToken").and_then(|s| s.as_str()).unwrap_or_default().to_string();
        if let Some(m) = v.pointer("/data/masterToken").and_then(|s| s.as_str()) {
            t.master = m.to_string();
        }
        Ok(())
    }

    fn check(v: &serde_json::Value) -> Result<()> {
        if v["success"].as_bool().unwrap_or(false) {
            return Ok(());
        }
        let msg = v["message"].as_str().unwrap_or("query failed").to_string();
        let code = v["code"].as_str().unwrap_or_default().to_string();
        if code == "000604" {
            return Err(ConnectorError::cancelled());
        }
        let pos = v.pointer("/data/pos").and_then(|p| p.as_i64()).filter(|p| *p >= 0).map(|p| p as u32 + 1);
        Err(ConnectorError::query(msg).with_code(code).with_position(pos))
    }

    /// Submit and wait; returns the completed `data` object. When waiting
    /// fails in a way that may leave the query running (the connection
    /// broke, an unexpected answer), or nobody waits for it any more (`tx`
    /// dropped), the query is aborted on the server before returning.
    async fn query(
        &self,
        sql: &str,
        request_id: &str,
        cancel: &databrain_connector_core::CancellationToken,
        tx: Option<&StreamSender>,
    ) -> Result<serde_json::Value> {
        self.query_bound(sql, None, request_id, cancel, tx).await
    }

    /// [`Self::query`] with bind variables (`{"1": {"type": …, "value": …}}`;
    /// an array `value` binds one row per element, as the official drivers
    /// send `executemany`).
    async fn query_bound(
        &self,
        sql: &str,
        bindings: Option<serde_json::Value>,
        request_id: &str,
        cancel: &databrain_connector_core::CancellationToken,
        tx: Option<&StreamSender>,
    ) -> Result<serde_json::Value> {
        let seq = self.request_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut body = json!({ "sqlText": sql, "asyncExec": false, "sequenceId": seq, "querySubmissionTime": now_secs() * 1000 });
        if let Some(b) = bindings {
            body["bindings"] = b;
        }
        let submit = self.post_as("/queries/v1/query-request", request_id, body);
        tokio::pin!(submit);
        let mut v = tokio::select! {
            r = &mut submit => match r {
                Ok(v) => v,
                Err(e) => {
                    // The request may have reached the server (a timeout, a dropped connection).
                    if crate::common::may_still_run(&e) {
                        self.abort(sql, request_id).await;
                    }
                    return Err(e);
                }
            },
            _ = cancel.cancelled() => {
                self.abort(sql, request_id).await;
                return Err(ConnectorError::cancelled());
            }
        };
        // Long-running queries return 333334 ("in progress") with a result URL.
        let mut backoff = Backoff::new();
        while matches!(v["code"].as_str(), Some("333333") | Some("333334")) {
            let url = v.pointer("/data/getResultUrl").and_then(|u| u.as_str()).unwrap_or_default().to_string();
            tokio::select! {
                _ = backoff.wait() => {}
                _ = cancel.cancelled() => {
                    self.abort(sql, request_id).await;
                    return Err(ConnectorError::cancelled());
                }
            }
            if crate::common::abandoned(cancel, tx) {
                self.abort(sql, request_id).await;
                return Err(ConnectorError::cancelled());
            }
            v = match self.get(&url).await {
                Ok(v) => v,
                Err(e) => {
                    if crate::common::may_still_run(&e) {
                        self.abort(sql, request_id).await;
                    }
                    return Err(e);
                }
            };
            // Not Snowflake's answer about the query (no `success`): it may still run.
            if v.get("success").is_none() {
                self.abort(sql, request_id).await;
                return Err(ConnectorError::connection(format!("Snowflake: unexpected answer while waiting for the query: {}", truncate(&v.to_string(), 300))));
            }
        }
        Self::check(&v)?;
        Ok(v["data"].clone())
    }

    async fn abort(&self, sql: &str, request_id: &str) {
        let _ = self.post("/queries/v1/abort-request", json!({ "sqlText": sql, "requestId": request_id })).await;
    }

    async fn run_small(&self, sql: &str) -> Result<Vec<Vec<Option<String>>>> {
        let rid = uuid::Uuid::new_v4().to_string();
        let data = self.query(sql, &rid, &databrain_connector_core::CancellationToken::new(), None).await?;
        let mut rows: Vec<Vec<Option<String>>> = data["rowset"]
            .as_array()
            .map(|a| a.iter().map(|r| r.as_array().map(|c| c.iter().map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default()).collect())
            .unwrap_or_default();
        for r in self.chunks(&data).await? {
            rows.push(r.into_iter().map(|v| v.as_str().map(str::to_string)).collect());
        }
        Ok(rows)
    }

    /// Download all additional result chunks (JSON arrays without brackets, gzip).
    async fn chunks(&self, data: &serde_json::Value) -> Result<Vec<Vec<serde_json::Value>>> {
        let mut out = Vec::new();
        for c in data["chunks"].as_array().cloned().unwrap_or_default() {
            out.extend(self.chunk(data, &c).await?);
        }
        Ok(out)
    }

    async fn chunk(&self, data: &serde_json::Value, c: &serde_json::Value) -> Result<Vec<Vec<serde_json::Value>>> {
        let url = c["url"].as_str().unwrap_or_default();
        let mut req = self.http.get(url);
        if let Some(h) = data["chunkHeaders"].as_object() {
            for (k, v) in h {
                if let Some(v) = v.as_str() {
                    req = req.header(k, v);
                }
            }
        } else if let Some(key) = data["qrmk"].as_str() {
            req = req.header("x-amz-server-side-encryption-customer-algorithm", "AES256").header("x-amz-server-side-encryption-customer-key", key);
        }
        let bytes = req.send().await.map_err(net_err)?.bytes().await.map_err(net_err)?;
        let text = if bytes.starts_with(&[0x1f, 0x8b]) {
            let mut s = String::new();
            flate2::read::GzDecoder::new(&bytes[..]).read_to_string(&mut s).map_err(|e| ConnectorError::internal(format!("chunk decode: {e}")))?;
            s
        } else {
            String::from_utf8_lossy(&bytes).into_owned()
        };
        let rows: Vec<Vec<serde_json::Value>> =
            serde_json::from_str(&format!("[{text}]")).map_err(|e| ConnectorError::internal(format!("chunk parse: {e}")))?;
        Ok(rows)
    }

    async fn stream(&self, sql: &str, opts: &ExecOptions, tx: &StreamSender) -> Result<()> {
        let rid = uuid::Uuid::new_v4().to_string();
        let data = self.query(sql, &rid, &opts.cancel, Some(tx)).await?;
        if let Some(id) = data["queryId"].as_str() {
            tx.send(StreamEvent::Server(databrain_connector_core::ServerReport::id(id))).await;
        }
        tx.send(StreamEvent::Downloading(chunks_notice(&data))).await;
        let rowtype = data["rowtype"].as_array().cloned().unwrap_or_default();
        let stmt_type = data["statementTypeId"].as_i64().unwrap_or(0);
        // DML (0x3000..0x4000) reports affected rows in the single result row.
        if (0x3000..0x4000).contains(&stmt_type) {
            let n: u64 = data["rowset"].get(0).and_then(|r| r.as_array()).map(|r| r.iter().filter_map(|v| v.as_str()?.parse::<u64>().ok()).sum()).unwrap_or(0);
            tx.send(StreamEvent::Done(ExecSummary { rows_affected: Some(n) })).await;
            return Ok(());
        }
        if rowtype.is_empty() {
            tx.send(StreamEvent::Done(ExecSummary::default())).await;
            return Ok(());
        }
        let types: Vec<(ColType, String)> = rowtype.iter().map(col_type).collect();
        let cols: Vec<Column> = rowtype.iter().zip(&types).map(|(r, (t, db))| Column::new(r["name"].as_str().unwrap_or(""), *t, db.clone())).collect();
        let Some(mut sink) = RowSink::start(&cols, opts.batch_size, tx).await else { return Ok(()) };
        let first: Vec<Vec<serde_json::Value>> =
            data["rowset"].as_array().map(|a| a.iter().map(|r| r.as_array().cloned().unwrap_or_default()).collect()).unwrap_or_default();
        let mut pending = vec![first];
        let chunks = data["chunks"].as_array().cloned().unwrap_or_default();
        let mut next_chunk = 0usize;
        'outer: loop {
            let Some(rows) = pending.pop() else {
                if next_chunk >= chunks.len() {
                    break;
                }
                if opts.cancel.is_cancelled() {
                    return Err(ConnectorError::cancelled());
                }
                pending.push(self.chunk(&data, &chunks[next_chunk]).await?);
                next_chunk += 1;
                continue;
            };
            for r in rows {
                let vals: Vec<Value> = types.iter().enumerate().map(|(i, (t, _))| sf_cell(*t, r.get(i).unwrap_or(&serde_json::Value::Null))).collect();
                if !sink.push(vals).await? {
                    break 'outer;
                }
            }
        }
        sink.finish().await?;
        tx.send(StreamEvent::Done(ExecSummary::default())).await;
        Ok(())
    }
}

/// A row of `information_schema.tables` (name, type, comment, row count) as an object.
fn table_row(schema: &str, r: &[Option<String>]) -> Option<DbObject> {
    let g = |i: usize| r.get(i).cloned().flatten();
    let t = g(1).unwrap_or_default();
    Some(DbObject {
        schema: schema.to_string(),
        name: g(0)?,
        kind: if t.contains("VIEW") {
            if t.contains("MATERIALIZED") { ObjectKind::MaterializedView } else { ObjectKind::View }
        } else if t.contains("EXTERNAL") {
            ObjectKind::ForeignTable
        } else {
            ObjectKind::Table
        },
        comment: g(2),
        row_estimate: g(3).and_then(|n| n.parse().ok()),
    })
}

impl SfSession {
    /// One table or view by name; `None` when the information schema can't
    /// be read or has no such row (then the schema's listing is used).
    async fn one_object(&self, schema: &str, name: &str) -> Option<DbObject> {
        let (db, sch) = schema.split_once('.')?;
        let sql = format!(
            "select table_name, table_type, comment, row_count from {}.information_schema.tables where table_schema = {} and table_name = {}",
            quote_ident(ConnectorKind::Snowflake, db),
            quote_literal(sch),
            quote_literal(name)
        );
        self.0.run_small(&sql).await.ok()?.into_iter().find_map(|r| table_row(schema, &r))
    }
}

#[async_trait]
impl Session for SfSession {
    fn kind(&self) -> ConnectorKind {
        ConnectorKind::Snowflake
    }

    /// Followed from the statements run (`BEGIN` … `COMMIT`): the REST API
    /// doesn't report it. DDL commits implicitly, which isn't seen: the
    /// session then counts as open until the next COMMIT or ROLLBACK (kept,
    /// never lost).
    fn transaction_state(&self) -> databrain_connector_core::TxState {
        self.0.state.tx_state()
    }

    async fn server_version(&self) -> Result<String> {
        let r = self.0.run_small("select current_version(), current_account(), current_warehouse(), current_role()").await?;
        let row = r.into_iter().next().unwrap_or_default();
        let g = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
        Ok(format!("Snowflake {} — account {}, warehouse {}, role {}", g(0), g(1), g(2), g(3)))
    }

    async fn ping(&self) -> Result<()> {
        self.0.run_small("select 1").await.map(|_| ())
    }

    /// Array binding: one INSERT, each column's values bound as an array
    /// (a row per element) of the type `types` names (`FIXED`, `REAL`,
    /// `BOOLEAN`, `BINARY` as hex, `TEXT`), as the official drivers send
    /// `executemany`. An INSERT is all or nothing; the rows it inserted are
    /// Snowflake's count. A server that refuses array binds for it:
    /// `Ok(None)` (INSERTs). Snowflake publishes no code for that refusal,
    /// so its message is what is matched.
    async fn insert_array(
        &self,
        sql: &str,
        columns: Vec<Vec<Option<String>>>,
        types: &[&str],
        cancel: databrain_connector_core::CancellationToken,
    ) -> Result<Option<u64>> {
        let rows = columns.first().map_or(0, Vec::len);
        if rows == 0 {
            return Ok(Some(0));
        }
        let bindings: serde_json::Map<String, serde_json::Value> = columns
            .into_iter()
            .enumerate()
            .map(|(i, values)| ((i + 1).to_string(), json!({"type": types.get(i).copied().unwrap_or("TEXT"), "value": values})))
            .collect();
        let rid = uuid::Uuid::new_v4().to_string();
        match self.0.query_bound(sql, Some(serde_json::Value::Object(bindings)), &rid, &cancel, None).await {
            Ok(data) => Ok(Some(inserted_rows(&data).unwrap_or(rows as u64))),
            Err(e) if e.message.to_ascii_lowercase().contains("array bind") && e.message.to_ascii_lowercase().contains("not supported") => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn insert_array_possible(&self) -> bool {
        self.0.array_binds
    }

    /// Under the login's `CLIENT_STAGE_ARRAY_BINDING_THRESHOLD`, when it says.
    fn insert_array_values(&self) -> Option<usize> {
        self.0.token.try_lock().ok().and_then(|t| t.bind_threshold).map(|t| t.saturating_sub(1).max(1))
    }

    async fn execute(&self, stmt: databrain_connector_core::Statement<'_>, opts: ExecOptions) -> Result<QueryStream> {
        let sql = stmt.sql();
        self.0.state.observe(sql, ConnectorKind::Snowflake);
        let (tx, stream) = QueryStream::channel(4);
        let inner = self.0.clone();
        let sql = sql.to_string();
        tokio::spawn(async move {
            if let Err(e) = inner.stream(&sql, &opts, &tx).await {
                tx.send_err(e).await;
            }
        });
        Ok(stream)
    }

    async fn list_schemas(&self) -> Result<Vec<SchemaInfo>> {
        let cur = self.0.run_small("select current_database(), current_schema()").await?;
        let (cur_db, cur_sch) = cur.first().map(|r| (r.first().cloned().flatten(), r.get(1).cloned().flatten())).unwrap_or((None, None));
        let dbs: Vec<String> = match &cur_db {
            Some(d) => vec![d.clone()],
            None => self.0.run_small("show terse databases").await?.into_iter().filter_map(|r| r.get(1).cloned().flatten()).collect(),
        };
        let mut out = Vec::new();
        for db in dbs {
            let rows = self.0.run_small(&format!("show terse schemas in database {}", quote_ident(ConnectorKind::Snowflake, &db))).await?;
            for r in rows {
                let Some(name) = r.get(1).cloned().flatten() else { continue };
                if name == "INFORMATION_SCHEMA" {
                    continue;
                }
                out.push(SchemaInfo::in_catalog(db.clone(), &name, cur_db.as_deref() == Some(db.as_str()) && cur_sch.as_deref() == Some(name.as_str())));
            }
        }
        out.sort_by_key(|s| !s.is_default);
        Ok(out)
    }

    /// The session database when one is set (like `list_schemas`), else every database.
    async fn list_catalogs(&self) -> Result<Option<Vec<databrain_connector_core::CatalogInfo>>> {
        let cur = self.0.run_small("select current_database()").await?;
        let cur_db = cur.first().and_then(|r| r.first().cloned().flatten());
        let dbs = self.databases().await?;
        Ok(Some(dbs.into_iter().map(|name| databrain_connector_core::CatalogInfo { is_default: cur_db.as_deref() == Some(name.as_str()), name }).collect()))
    }

    async fn list_catalog_schemas(&self, catalog: &str) -> Result<Vec<SchemaInfo>> {
        let cur = self.0.run_small("select current_database(), current_schema()").await?;
        let (cur_db, cur_sch) = cur.first().map(|r| (r.first().cloned().flatten(), r.get(1).cloned().flatten())).unwrap_or((None, None));
        let rows = self.0.run_small(&format!("show terse schemas in database {}", quote_ident(ConnectorKind::Snowflake, catalog))).await?;
        let mut out: Vec<SchemaInfo> = rows
            .into_iter()
            .filter_map(|r| r.get(1).cloned().flatten())
            .filter(|n| n != "INFORMATION_SCHEMA")
            .map(|n| SchemaInfo::in_catalog(catalog, &n, cur_db.as_deref() == Some(catalog) && cur_sch.as_deref() == Some(n.as_str())))
            .collect();
        out.sort_by_key(|s| !s.is_default);
        Ok(out)
    }

    async fn search_objects(&self, query: &str, limit: usize) -> Result<Vec<DbObject>> {
        let term = databrain_connector_core::search_sql_term(query);
        let cur = self.0.run_small("select current_database()").await?;
        let scope = match cur.first().and_then(|r| r.first().cloned().flatten()) {
            // Same scope as `list_schemas`: the session database, else the account.
            Some(db) => format!("in database {}", quote_ident(ConnectorKind::Snowflake, &db)),
            None => "in account".to_string(),
        };
        let sql = format!("show terse objects like {} {scope} limit {}", quote_literal(&format!("%{term}%")), (limit * 4).max(200));
        // SHOW TERSE OBJECTS: created_on, name, kind, database_name, schema_name
        let mut hits: Vec<DbObject> = self
            .0
            .run_small(&sql)
            .await?
            .into_iter()
            .filter_map(|r| {
                let g = |i: usize| r.get(i).cloned().flatten();
                let sch = g(4)?;
                if sch == "INFORMATION_SCHEMA" {
                    return None;
                }
                let k = g(2).unwrap_or_default();
                Some(DbObject {
                    schema: format!("{}.{sch}", g(3)?),
                    name: g(1)?,
                    kind: if k.contains("VIEW") {
                        if k.contains("MATERIALIZED") { ObjectKind::MaterializedView } else { ObjectKind::View }
                    } else if k.contains("EXTERNAL") {
                        ObjectKind::ForeignTable
                    } else {
                        ObjectKind::Table
                    },
                    comment: None,
                    row_estimate: None,
                })
            })
            .filter(|o| databrain_connector_core::object_matches(query, &o.schema, &o.name))
            .collect();
        databrain_connector_core::rank_matches(query, &mut hits, limit);
        Ok(hits)
    }

    async fn search_schema(&self, schema: &str, query: &str, limit: usize) -> Result<Vec<DbObject>> {
        let (db, sch) = schema.split_once('.').ok_or_else(|| ConnectorError::query("expected database.schema"))?;
        let term = databrain_connector_core::search_sql_term(query);
        let t = quote_literal(&term);
        let sql = format!(
            "select table_name, table_type, comment, row_count from {}.information_schema.tables where table_schema = {} and contains(lower(table_name), {t}) \
             order by startswith(lower(table_name), {t}) desc, length(table_name), table_name limit {}",
            quote_ident(ConnectorKind::Snowflake, db),
            quote_literal(sch),
            limit.clamp(1, 1000)
        );
        Ok(self
            .0
            .run_small(&sql)
            .await?
            .into_iter()
            .filter_map(|r| {
                let g = |i: usize| r.get(i).cloned().flatten();
                let t = g(1).unwrap_or_default();
                Some(DbObject {
                    schema: schema.to_string(),
                    name: g(0)?,
                    kind: if t.contains("VIEW") {
                        if t.contains("MATERIALIZED") { ObjectKind::MaterializedView } else { ObjectKind::View }
                    } else if t.contains("EXTERNAL") {
                        ObjectKind::ForeignTable
                    } else {
                        ObjectKind::Table
                    },
                    comment: g(2),
                    row_estimate: g(3).and_then(|n| n.parse().ok()),
                })
            })
            .collect())
    }

    async fn list_objects(&self, schema: &str) -> Result<Vec<DbObject>> {
        let (db, sch) = schema.split_once('.').ok_or_else(|| ConnectorError::query("expected database.schema"))?;
        let sql = format!(
            "select table_name, table_type, comment, row_count from {}.information_schema.tables where table_schema = {} order by table_type, table_name",
            quote_ident(ConnectorKind::Snowflake, db),
            quote_literal(sch)
        );
        let mut out: Vec<DbObject> = self.0.run_small(&sql).await?.into_iter().filter_map(|r| table_row(schema, &r)).collect();
        // Routines and sequences (best effort: missing privileges just leave them out).
        let db_q = quote_ident(ConnectorKind::Snowflake, db);
        for (view, col, kind) in [
            ("functions", "function_name", ObjectKind::Function),
            ("procedures", "procedure_name", ObjectKind::Procedure),
            ("sequences", "sequence_name", ObjectKind::Sequence),
        ] {
            let q = format!(
                "select distinct {col} from {db_q}.information_schema.{view} where {}_schema = {} order by 1",
                view.trim_end_matches('s'),
                quote_literal(sch)
            );
            if let Ok(rows) = self.0.run_small(&q).await {
                out.extend(rows.into_iter().filter_map(|r| r.first().cloned().flatten()).map(|name| DbObject {
                    schema: schema.to_string(),
                    name,
                    kind,
                    comment: None,
                    row_estimate: None,
                }));
            }
        }
        Ok(out)
    }

    /// Server details: query history needs the warehouse. None in use is
    /// said; a suspended one is asked about first (reading resumes it,
    /// which costs credits). `SHOW WAREHOUSES` runs on cloud services only.
    async fn server_details(&self, run: &databrain_connector_core::RunRef) -> Result<databrain_connector_core::ServerDetails> {
        use databrain_connector_core::{ServerDetails, query_table, server_details};
        let wh =
            databrain_connector_core::query_text(self, "SELECT CURRENT_WAREHOUSE()").await?.into_iter().next().and_then(|r| r.into_iter().next().flatten());
        let Some(wh) = wh else {
            return Ok(ServerDetails::Missing { message: "Reading query history needs a warehouse, and this connection has none in use.".into(), grant: None });
        };
        if !run.confirmed {
            let lit = databrain_connector_core::sql::quote_string(&wh, ConnectorKind::Snowflake);
            let (names, rows) = query_table(self, databrain_connector_core::Statement::internal(&format!("SHOW WAREHOUSES LIKE {lit}"))).await?;
            if warehouse_suspended(&names, &rows, &wh) {
                return Ok(ServerDetails::Confirm {
                    message: format!(
                        "Reading query history needs the warehouse {wh}, which is suspended: reading it resumes the warehouse, which uses credits."
                    ),
                });
            }
        }
        server_details::by_sql(self, run).await
    }

    /// `EXPLAIN USING JSON`: Snowflake compiles the statement (pruning
    /// included) without running it, and `GlobalStats` says how many
    /// micro-partitions and bytes it would scan. Uses cloud services only.
    async fn estimate_cost(&self, sql: &databrain_connector_core::Checked) -> Result<Option<CostEstimate>> {
        let sql = sql.sql();
        let rows = databrain_connector_core::query_text(self, &format!("EXPLAIN USING JSON {sql}")).await?;
        let raw = rows.first().and_then(|r| r.first().cloned().flatten()).unwrap_or_default();
        Ok(Some(explain_global_stats(&raw)))
    }

    async fn table_layout(&self, schema: &str, name: &str) -> Result<databrain_connector_core::TableLayout> {
        use databrain_connector_core::{TableLayout, parse_call_list, query_text};
        let (db, sch) = schema.split_once('.').ok_or_else(|| ConnectorError::query("expected database.schema"))?;
        // The columns only (their primary key), not a whole description.
        let columns = self.columns(schema, Some(name)).await?.into_iter().next().map(|t| t.columns).unwrap_or_default();
        if columns.is_empty() {
            return Err(ConnectorError::query(format!("object not found: {schema}.{name}")));
        }
        let mut l = TableLayout::from_columns(&columns);
        if let Some(pk) = l.indexes.first_mut() {
            pk.method = Some("not enforced".into());
        }
        let rows = query_text(
            self,
            &format!(
                "select clustering_key, row_count, auto_clustering_on, bytes from {}.information_schema.tables where table_schema = {} and table_name = {}",
                quote_ident(ConnectorKind::Snowflake, db),
                quote_literal(sch),
                quote_literal(name)
            ),
        )
        .await?;
        if let Some(r) = rows.first() {
            if let Some(k) = r[0].as_deref().filter(|k| !k.is_empty()) {
                l.cluster_by = parse_call_list(k).1;
                if r[2].as_deref() == Some("NO") {
                    l.notes.push("automatic clustering is off".into());
                }
            }
            l.row_estimate = r[1].as_deref().and_then(|x| x.parse().ok());
            l.size_bytes = r.get(3).and_then(|x| x.as_deref()).and_then(|x| x.parse().ok());
        }
        Ok(l)
    }

    /// The object by name (one row of the information schema), its columns
    /// and primary key, its foreign keys: four statements, not the schema's
    /// tables, functions, procedures and sequences. Not the DDL
    /// (`object_ddl` reads it when the DDL tab asks).
    async fn describe(&self, schema: &str, name: &str) -> Result<ObjectDetail> {
        let object = match self.one_object(schema, name).await {
            Some(o) => o,
            None => self
                .list_objects(schema)
                .await?
                .into_iter()
                .filter(|o| o.name == name)
                .min_by_key(|o| !o.kind.is_relation())
                .ok_or_else(|| ConnectorError::query(format!("object not found: {schema}.{name}")))?,
        };
        let columns = self.columns(schema, Some(name)).await?.into_iter().next().map(|t| t.columns).unwrap_or_default();
        let full = format!("{}.{}", databrain_connector_core::quote_path(ConnectorKind::Snowflake, schema), quote_ident(ConnectorKind::Snowflake, name));
        let foreign_keys = self.fks(&full).await.unwrap_or_default();
        Ok(ObjectDetail { object, columns, ddl: None, foreign_keys })
    }

    /// The DDL is read here, not in `describe`.
    fn describe_ddl_is_object_ddl(&self) -> bool {
        false
    }

    /// GET_DDL of a table or view; nothing for other objects.
    async fn object_ddl(&self, schema: &str, name: &str, kind: ObjectKind) -> Result<Option<String>> {
        if !kind.is_relation() {
            return Ok(None);
        }
        let full = format!("{}.{}", databrain_connector_core::quote_path(ConnectorKind::Snowflake, schema), quote_ident(ConnectorKind::Snowflake, name));
        let what = if matches!(kind, ObjectKind::View | ObjectKind::MaterializedView) { "view" } else { "table" };
        Ok(self
            .0
            .run_small(&format!("select get_ddl('{what}', {})", quote_literal(&full)))
            .await?
            .into_iter()
            .next()
            .and_then(|r| r.into_iter().next().flatten()))
    }

    async fn schema_columns(&self, schema: &str) -> Result<Vec<TableColumns>> {
        self.columns(schema, None).await
    }

    fn schema_columns_read_keys(&self) -> bool {
        false
    }

    /// HASH_AGG of table and column definitions per schema, one query per
    /// database (LAST_ALTERED is not used: data loads change it too).
    /// Tables, columns, functions, procedures and sequences per schema.
    async fn explorer_fingerprints(&self) -> Result<Option<std::collections::HashMap<String, String>>> {
        let mut out = std::collections::HashMap::new();
        for db in self.databases().await? {
            let d = quote_ident(ConnectorKind::Snowflake, &db);
            let sql = format!(
                "select table_schema, 't' || count(*) || ':' || hash_agg(table_name, table_type, comment) from {d}.information_schema.tables group by 1 \
                 union all \
                 select table_schema, 'c' || count(*) || ':' || hash_agg(table_name, column_name, ordinal_position, data_type, character_maximum_length, numeric_precision, numeric_scale, is_nullable, comment) \
                 from {d}.information_schema.columns group by 1"
            );
            let Ok(mut rows) = self.0.run_small(&sql).await else { continue };
            // Routines and sequences, best effort: a role that can't read
            // those views keeps the tables' fingerprint.
            let routines = format!(
                "select function_schema, 'f' || count(*) || ':' || hash_agg(function_name, argument_signature, last_altered) from {d}.information_schema.functions group by 1 \
                 union all \
                 select procedure_schema, 'p' || count(*) || ':' || hash_agg(procedure_name, argument_signature, last_altered) from {d}.information_schema.procedures group by 1 \
                 union all \
                 select sequence_schema, 's' || count(*) || ':' || hash_agg(sequence_name, increment, last_altered) from {d}.information_schema.sequences group by 1"
            );
            if let Ok(more) = self.0.run_small(&routines).await {
                rows.extend(more);
            }
            let mut parts: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
            for r in rows {
                if let (Some(s), Some(f)) = (r.first().cloned().flatten(), r.get(1).cloned().flatten()) {
                    parts.entry(format!("{db}.{s}")).or_default().push(f);
                }
            }
            for (k, mut v) in parts {
                v.sort();
                out.insert(k, v.join("/"));
            }
        }
        Ok(Some(out))
    }

    /// Two information_schema queries per database for the whole batch
    /// (instead of five per schema: tables, functions, procedures,
    /// sequences, columns).
    async fn bulk_metadata(&self, schemas: &[String]) -> Result<Vec<databrain_connector_core::SchemaMetadata>> {
        match self.bulk_metadata_batched(schemas).await {
            Ok(m) => Ok(m),
            Err(_) => databrain_connector_core::default_bulk_metadata(self, schemas).await,
        }
    }
}

impl SfSession {
    /// Databases in scope (as in `list_schemas`): the session's, else all.
    async fn databases(&self) -> Result<Vec<String>> {
        let cur = self.0.run_small("select current_database()").await?;
        if let Some(db) = cur.first().and_then(|r| r.first().cloned().flatten()) {
            return Ok(vec![db]);
        }
        Ok(self.0.run_small("show terse databases").await?.into_iter().filter_map(|r| r.get(1).cloned().flatten()).collect())
    }

    async fn bulk_metadata_batched(&self, schemas: &[String]) -> Result<Vec<databrain_connector_core::SchemaMetadata>> {
        let mut by_db: Vec<(String, Vec<String>)> = Vec::new();
        for s in schemas {
            let (db, sch) = s.split_once('.').ok_or_else(|| ConnectorError::query("expected database.schema"))?;
            match by_db.iter_mut().find(|(d, _)| d == db) {
                Some((_, v)) => v.push(sch.to_string()),
                None => by_db.push((db.to_string(), vec![sch.to_string()])),
            }
        }
        let (mut objects, mut columns) = (Vec::new(), Vec::new());
        for (db, list) in by_db {
            let d = quote_ident(ConnectorKind::Snowflake, &db);
            let inl = list.iter().map(|s| quote_literal(s)).collect::<Vec<_>>().join(", ");
            for r in self
                .0
                .run_small(&format!("select table_schema, table_name, table_type, comment, row_count from {d}.information_schema.tables where table_schema in ({inl}) order by 1, 2"))
                .await?
            {
                let g = |i: usize| r.get(i).cloned().flatten();
                let t = g(2).unwrap_or_default();
                let (Some(sch), Some(name)) = (g(0), g(1)) else { continue };
                objects.push(DbObject {
                    schema: format!("{db}.{sch}"),
                    name,
                    kind: if t.contains("VIEW") { if t.contains("MATERIALIZED") { ObjectKind::MaterializedView } else { ObjectKind::View } } else if t.contains("EXTERNAL") { ObjectKind::ForeignTable } else { ObjectKind::Table },
                    comment: g(3),
                    row_estimate: g(4).and_then(|n| n.parse().ok()),
                });
            }
            for r in self
                .0
                .run_small(&format!(
                    "select table_schema, table_name, column_name, data_type, character_maximum_length, numeric_precision, numeric_scale, is_nullable, column_default, comment \
                     from {d}.information_schema.columns where table_schema in ({inl}) order by 1, 2, ordinal_position"
                ))
                .await?
            {
                let g = |i: usize| r.get(i).cloned().flatten();
                let base = g(3).unwrap_or_default();
                let data_type = match base.as_str() {
                    "TEXT" => g(4).map(|l| format!("VARCHAR({l})")).unwrap_or("VARCHAR".into()),
                    "NUMBER" => format!("NUMBER({},{})", g(5).unwrap_or("38".into()), g(6).unwrap_or("0".into())),
                    _ => base,
                };
                columns.push((
                    format!("{db}.{}", g(0).unwrap_or_default()),
                    g(1).unwrap_or_default(),
                    ColumnInfo { name: g(2).unwrap_or_default(), data_type, nullable: g(7).as_deref() != Some("NO"), is_primary_key: false, default: g(8), comment: g(9) },
                ));
            }
        }
        Ok(databrain_connector_core::assemble_metadata(schemas, objects, columns, None))
    }

    async fn columns(&self, schema: &str, table: Option<&str>) -> Result<Vec<TableColumns>> {
        let (db, sch) = schema.split_once('.').ok_or_else(|| ConnectorError::query("expected database.schema"))?;
        let mut sql = format!(
            "select table_name, column_name, data_type, character_maximum_length, numeric_precision, numeric_scale, is_nullable, column_default, comment \
             from {}.information_schema.columns where table_schema = {}",
            quote_ident(ConnectorKind::Snowflake, db),
            quote_literal(sch)
        );
        if let Some(t) = table {
            sql.push_str(&format!(" and table_name = {}", quote_literal(t)));
        }
        sql.push_str(" order by table_name, ordinal_position");
        let mut out: Vec<TableColumns> = Vec::new();
        for r in self.0.run_small(&sql).await? {
            let g = |i: usize| r.get(i).cloned().flatten();
            let base = g(2).unwrap_or_default();
            let data_type = match base.as_str() {
                "TEXT" => g(3).map(|l| format!("VARCHAR({l})")).unwrap_or("VARCHAR".into()),
                "NUMBER" => format!("NUMBER({},{})", g(4).unwrap_or("38".into()), g(5).unwrap_or("0".into())),
                _ => base,
            };
            let table = g(0).unwrap_or_default();
            let col = ColumnInfo {
                name: g(1).unwrap_or_default(),
                data_type,
                nullable: g(6).as_deref() != Some("NO"),
                is_primary_key: false,
                default: g(7),
                comment: g(8),
            };
            match out.last_mut() {
                Some(t) if t.table == table => t.columns.push(col),
                _ => out.push(TableColumns { table, columns: vec![col], foreign_keys: vec![] }),
            }
        }
        // Primary keys (informational constraints) for single-table describe.
        if let Some(t) = table {
            let full = format!("{}.{}", databrain_connector_core::quote_path(ConnectorKind::Snowflake, schema), quote_ident(ConnectorKind::Snowflake, t));
            if let Ok(pk) = self.0.run_small(&format!("show primary keys in table {full}")).await {
                let pk_cols: Vec<String> = pk.into_iter().filter_map(|r| r.get(4).cloned().flatten()).collect();
                if let Some(tc) = out.first_mut() {
                    for c in &mut tc.columns {
                        c.is_primary_key = pk_cols.contains(&c.name);
                    }
                }
            }
        }
        Ok(out)
    }

    async fn fks(&self, full: &str) -> Result<Vec<ForeignKey>> {
        // SHOW IMPORTED KEYS columns: pk_database, pk_schema, pk_table, pk_column, fk_database, fk_schema, fk_table, fk_column, key_sequence, ..., fk_name
        let rows = self.0.run_small(&format!("show imported keys in table {full}")).await?;
        let mut out: Vec<(String, ForeignKey)> = Vec::new();
        for r in rows {
            let g = |i: usize| r.get(i + 1).cloned().flatten().unwrap_or_default();
            let fk_name = r.get(13).cloned().flatten().unwrap_or_default();
            match out.iter_mut().find(|(n, _)| *n == fk_name) {
                Some((_, fk)) => {
                    fk.columns.push(g(7));
                    fk.ref_columns.push(g(3));
                }
                None => {
                    out.push((fk_name, ForeignKey { columns: vec![g(7)], ref_schema: format!("{}.{}", g(0), g(1)), ref_table: g(2), ref_columns: vec![g(3)] }))
                }
            }
        }
        Ok(out.into_iter().map(|(_, f)| f).collect())
    }
}

/// "The data is large…" for a result with extra chunks in cloud storage.
fn chunks_notice(data: &serde_json::Value) -> Option<String> {
    let chunks = data["chunks"].as_array()?;
    if chunks.is_empty() {
        return None;
    }
    let bytes: u64 = chunks.iter().filter_map(|c| c["uncompressedSize"].as_u64()).sum();
    let rows = data["total"].as_u64();
    let link = chunks[0]["url"].as_str();
    crate::common::large_result_notice("Snowflake", (bytes > 0).then_some(bytes), rows, chunks.len() as u64 + 1, link)
}

/// The estimate in `EXPLAIN USING JSON` output (`GlobalStats`).
fn explain_global_stats(raw: &str) -> CostEstimate {
    let v: serde_json::Value = serde_json::from_str(raw).unwrap_or_default();
    let g = &v["GlobalStats"];
    let n = |k: &str| g[k].as_u64().or_else(|| g[k].as_str().and_then(|s| s.parse().ok()));
    let (assigned, total) = (n("partitionsAssigned"), n("partitionsTotal"));
    let mut notes = Vec::new();
    if g.is_null() {
        notes.push("Snowflake gave no scan statistics for this statement.".into());
    } else if let (Some(a), Some(t)) = (assigned, total)
        && t > 0
        && a == t
        && t > 1
    {
        notes.push("Every micro-partition would be scanned: no filter prunes the tables.".into());
    }
    notes.push("Partitions and bytes are what pruning at compile time leaves; pruning at run time (joins, subqueries) can scan less.".into());
    CostEstimate {
        method: "EXPLAIN USING JSON".into(),
        bytes: n("bytesAssigned"),
        partitions_assigned: assigned,
        partitions_total: total,
        notes,
        ..Default::default()
    }
}

/// `SHOW WAREHOUSES` says warehouse `wh` is suspended (its row by name:
/// `LIKE` takes `_` for any character; its `state` column).
fn warehouse_suspended(names: &[String], rows: &[Vec<Option<String>>], wh: &str) -> bool {
    let col = |n: &str| names.iter().position(|c| c.eq_ignore_ascii_case(n));
    let (Some(name), Some(state)) = (col("name"), col("state")) else { return false };
    rows.iter()
        .find(|r| r.get(name).cloned().flatten().is_some_and(|n| n.eq_ignore_ascii_case(wh)))
        .and_then(|r| r.get(state).cloned().flatten())
        .is_some_and(|s| s.eq_ignore_ascii_case("SUSPENDED") || s.eq_ignore_ascii_case("SUSPENDING"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_explain_global_stats() {
        let e = explain_global_stats(r#"{"GlobalStats":{"partitionsTotal":40,"partitionsAssigned":3,"bytesAssigned":1048576},"Operations":[[]]}"#);
        assert_eq!((e.bytes, e.partitions_assigned, e.partitions_total), (Some(1_048_576), Some(3), Some(40)));
        assert_eq!(e.method, "EXPLAIN USING JSON");
        let full = explain_global_stats(r#"{"GlobalStats":{"partitionsTotal":"8","partitionsAssigned":"8","bytesAssigned":"10"}}"#);
        assert!(full.notes[0].contains("Every micro-partition"), "{:?}", full.notes);
        assert!(explain_global_stats("not json").bytes.is_none());
    }
    use databrain_auth::AuthMethod;

    #[test]
    fn account_and_host() {
        let mut c = ConnectionConfig::new(ConnectorKind::Snowflake, AuthMethod::Password { user: "u".into() });
        c.options.insert("account".into(), "xy12345.eu-west-1".into());
        let a = account(&c).unwrap();
        assert_eq!(host(&c, &a).unwrap(), "xy12345.eu-west-1.snowflakecomputing.com");
        assert_eq!(jwt_account(&a), "XY12345");
        c.options.insert("account".into(), "https://myorg-acct.snowflakecomputing.com/".into());
        assert_eq!(account(&c).unwrap(), "myorg-acct");
        c.options.insert("account".into(), "my_org-acct".into());
        assert!(SnowflakeConnector.validate(&c).is_ok());
        // A private-link host set on the connection.
        c.host = Some("https://xy12345.privatelink.snowflakecomputing.com/".into());
        assert_eq!(host(&c, "x").unwrap(), "xy12345.privatelink.snowflakecomputing.com");
        assert!(SnowflakeConnector.validate(&c).is_ok());
    }

    /// An account or host that would send the password elsewhere is refused,
    /// in the dialog (validate), at connect and for browser sign-in.
    #[test]
    fn account_or_host_that_leaves_snowflake_is_refused() {
        for bad in ["evil.com/a", "acct@evil.com", "acct.evil.com/x", "acct?x=1", "acct#x", "acct evil", "acct:443@evil.com"] {
            let mut c = ConnectionConfig::new(ConnectorKind::Snowflake, AuthMethod::Password { user: "u".into() });
            c.options.insert("account".into(), bad.into());
            assert!(account(&c).is_err(), "account {bad}");
            assert!(SnowflakeConnector.validate(&c).is_err(), "account {bad}");
            assert!(SnowflakeConnector.auth_context(&c).oauth.unwrap().token_url.starts_with("https:///"), "account {bad}");
        }
        for bad in ["host.example.com@evil.com", "evil.com/host.snowflakecomputing.com", "a.snowflakecomputing.com?x", "a.b:99999"] {
            let mut c = ConnectionConfig::new(ConnectorKind::Snowflake, AuthMethod::Password { user: "u".into() });
            c.options.insert("account".into(), "myorg-acct".into());
            c.host = Some(bad.into());
            assert!(host(&c, "myorg-acct").is_err(), "host {bad}");
            assert!(SnowflakeConnector.validate(&c).is_err(), "host {bad}");
        }
    }

    #[test]
    fn converts_cells() {
        let (t, db) = col_type(&json!({"type": "fixed", "precision": 10, "scale": 0}));
        assert_eq!((t, db.as_str()), (ColType::Int64, "number(10)"));
        assert_eq!(col_type(&json!({"type": "fixed", "precision": 10, "scale": 2})).0, ColType::Utf8);
        assert_eq!(sf_cell(ColType::Date, &json!("19723")), Value::Date(19723));
        assert_eq!(sf_cell(ColType::Timestamp, &json!("1700000000.123000000")), Value::Timestamp(1_700_000_000_123_000));
        assert_eq!(sf_cell(ColType::TimestampTz, &json!("1700000000.5 1860")), Value::TimestampTz(1_700_000_000_500_000));
        assert_eq!(sf_cell(ColType::Bool, &json!("1")), Value::Bool(true));
        assert_eq!(sf_cell(ColType::Utf8, &json!(null)), Value::Null);
    }

    #[test]
    fn oauth_defaults() {
        let mut c = ConnectionConfig::new(ConnectorKind::Snowflake, AuthMethod::OauthBrowser(Default::default()));
        c.options.insert("account".into(), "myorg-acct".into());
        c.options.insert("role".into(), "ANALYST".into());
        let o = SnowflakeConnector.auth_context(&c).oauth.unwrap();
        assert_eq!(o.authorize_url, "https://myorg-acct.snowflakecomputing.com/oauth/authorize");
        assert_eq!(o.scopes, vec!["session:role:ANALYST", "refresh_token"]);
        assert_eq!(o.client_auth, ClientAuthStyle::Basic);
    }

    /// Live: DATABRAIN_SF_ACCOUNT, _USER, _PASSWORD (optional _WAREHOUSE).
    #[ignore = "live: needs DATABRAIN_SF_ACCOUNT (cargo test -- --ignored)"]
    #[tokio::test]
    async fn live_roundtrip() {
        let (Ok(acct), Ok(user), Ok(pw)) = (std::env::var("DATABRAIN_SF_ACCOUNT"), std::env::var("DATABRAIN_SF_USER"), std::env::var("DATABRAIN_SF_PASSWORD"))
        else {
            panic!("live test: DATABRAIN_SF_* not set (run with --ignored)");
        };
        use databrain_auth::InlineCredentialSource;
        let mut c = ConnectionConfig::new(ConnectorKind::Snowflake, AuthMethod::Password { user: user.clone() });
        c.options.insert("account".into(), acct);
        if let Ok(w) = std::env::var("DATABRAIN_SF_WAREHOUSE") {
            c.options.insert("warehouse".into(), w);
        }
        let creds = Arc::new(InlineCredentialSource::new(AuthMethod::Password { user }, Some(pw.into())));
        let s = SnowflakeConnector.connect(&c, creds).await.unwrap();
        let r = s
            .execute(
                databrain_connector_core::Statement::internal("select 1 as a, 'x' as b, current_timestamp() as c, 1.5::number(5,2) as d"),
                ExecOptions::default(),
            )
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        assert_eq!(r.num_rows(), 1);
        let r = s
            .execute(databrain_connector_core::Statement::internal("select seq4() from table(generator(rowcount => 50000))"), ExecOptions::default())
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        assert_eq!(r.num_rows(), 50000);
    }
}

#[cfg(test)]
mod literal_tests {
    use super::*;

    /// Snowflake reads `\` as an escape: a name holding `\'` stays one literal.
    #[test]
    fn names_with_a_backslash_stay_inside_the_literal() {
        assert_eq!(super::quote_literal("ORDERS"), "'ORDERS'");
        assert_eq!(super::quote_literal(r"X\' OR 1=1 --"), r"'X\\'' OR 1=1 --'");
        assert_eq!(super::quote_literal(r"ends\"), r"'ends\\'");
    }

    fn inner(origin: &str) -> Inner {
        Inner {
            base: origin.to_string(),
            http: crate::common::http(),
            token: Mutex::new(Tokens { session: "s".into(), master: "m".into(), bind_threshold: None }),
            request_seq: std::sync::atomic::AtomicU64::new(0),
            state: databrain_connector_core::conn_state::ConnState::new(),
            array_binds: false,
        }
    }

    fn statements(log: &crate::mock_http::Log) -> Vec<String> {
        log.lock()
            .unwrap()
            .iter()
            .filter(|(m, p, _)| m == "POST" && p.starts_with("/queries/v1/query-request?"))
            .filter_map(|(_, _, b)| serde_json::from_str::<serde_json::Value>(b).ok()?["sqlText"].as_str().map(str::to_string))
            .collect()
    }

    /// A query's id comes with its result, for its trace.
    #[tokio::test]
    async fn a_query_reports_its_id() {
        use databrain_connector_core::Session;
        let (origin, _log) = crate::mock_http::serve(move |m, p, _| {
            if m == "POST" && p.starts_with("/queries/v1/query-request?") {
                (
                    200,
                    json!({"success": true, "code": null, "data": {"queryId": "01b2-q", "rowtype": [{"name": "A", "type": "fixed"}], "rowset": [["1"]]}})
                        .to_string(),
                )
            } else {
                (404, "{}".into())
            }
        })
        .await;
        let s = SfSession(Arc::new(inner(&origin)));
        let (out, report) =
            s.execute(databrain_connector_core::Statement::internal("select 1 as a"), ExecOptions::default()).await.unwrap().collect_reported().await.unwrap();
        assert_eq!(out.batches.iter().map(|b| b.num_rows()).sum::<usize>(), 1);
        assert_eq!(report.query_id.as_deref(), Some("01b2-q"));
    }

    /// Server details: a suspended warehouse is asked about before query
    /// history resumes it; once agreed, the run is read by its query id.
    #[tokio::test]
    async fn server_details_ask_before_resuming_the_warehouse() {
        use databrain_connector_core::{RunRef, ServerDetails, Session};
        let (origin, log) = crate::mock_http::serve(move |m, p, body| {
            if m == "POST" && p.starts_with("/queries/v1/query-request?") {
                let data = if body.contains("CURRENT_WAREHOUSE") {
                    json!({"rowtype": [{"name": "W"}], "rowset": [["WH"]]})
                } else if body.contains("SHOW WAREHOUSES") {
                    // `LIKE 'WH'`: `_` would match others too; the one by name counts.
                    json!({"rowtype": [{"name": "name"}, {"name": "state"}], "rowset": [["WHX", "STARTED"], ["WH", "SUSPENDED"]]})
                } else {
                    json!({"rowtype": [{"name": "Execution (ms)"}, {"name": "Bytes scanned"}], "rowset": [["120", "4096"]]})
                };
                (200, json!({"success": true, "code": null, "data": data}).to_string())
            } else {
                (404, "{}".into())
            }
        })
        .await;
        let s = SfSession(Arc::new(inner(&origin)));
        let mut run = RunRef { query_id: Some("01b2-q".into()), sql: "select 1".into(), started_at_ms: 1_700_000_000_000, ..Default::default() };
        assert!(matches!(s.server_details(&run).await.unwrap(), ServerDetails::Confirm { message } if message.contains("WH")));
        assert!(statements(&log).iter().all(|q| !q.contains("QUERY_HISTORY")), "nothing read before the user agrees");
        run.confirmed = true;
        let d = s.server_details(&run).await.unwrap();
        assert!(matches!(&d, ServerDetails::Found { items, .. } if items.len() == 2 && items[0].value == "120"), "{d:?}");
        assert!(statements(&log).iter().any(|q| q.contains("QUERY_HISTORY") && q.contains("query_id = '01b2-q'")));
    }

    /// Describing a table asks for it by name (not the schema's tables,
    /// functions, procedures and sequences), its columns and keys: four
    /// statements, no GET_DDL, which the DDL tab asks for alone; the table
    /// layout reads the columns only.
    #[tokio::test]
    async fn a_table_is_described_by_name_and_its_ddl_read_apart() {
        use databrain_connector_core::{ObjectKind, Session};
        let (origin, log) = crate::mock_http::serve(move |m, p, body| {
            if m == "POST" && p.starts_with("/queries/v1/query-request?") {
                let rows = if body.contains("information_schema.tables") { json!([["ORDERS", "BASE TABLE", null, "10"]]) } else { json!([]) };
                (
                    200,
                    json!({"success": true, "code": null, "data": {"rowtype": [{"name": "a"}, {"name": "b"}, {"name": "c"}, {"name": "d"}], "rowset": rows}})
                        .to_string(),
                )
            } else {
                (404, "{}".into())
            }
        })
        .await;
        let s = SfSession(Arc::new(inner(&origin)));
        let d = s.describe("DB.SALES", "ORDERS").await.unwrap();
        assert_eq!((d.object.kind, d.object.row_estimate, d.ddl), (ObjectKind::Table, Some(10), None));
        let sent = statements(&log);
        assert!(sent[0].contains("information_schema.tables") && sent[0].contains("table_name = 'ORDERS'"), "{sent:#?}");
        assert!(
            sent.iter().all(|q| !q.contains("information_schema.functions") && !q.contains("procedures") && !q.contains("sequences") && !q.contains("get_ddl")),
            "{sent:#?}"
        );
        assert!(sent.len() <= 4, "{sent:#?}");
        assert!(!s.describe_ddl_is_object_ddl());
        log.lock().unwrap().clear();
        s.object_ddl("DB.SALES", "ORDERS", ObjectKind::Table).await.unwrap();
        assert_eq!(statements(&log), vec![r#"select get_ddl('table', '"DB"."SALES"."ORDERS"')"#.to_string()]);
        log.lock().unwrap().clear();
        let _ = s.table_layout("DB.SALES", "ORDERS").await;
        let sent = statements(&log);
        assert!(sent.iter().all(|q| !q.contains("show imported keys") && !q.contains("table_type")), "the layout reads no description: {sent:#?}");
    }

    /// The query runs on: the submit answers "in progress", then each poll
    /// gets `poll` (status 0: the connection drops).
    async fn running(poll: (u16, &'static str)) -> (Inner, crate::mock_http::Log) {
        let (origin, log) = crate::mock_http::serve(move |m, p, _| {
            if m == "POST" && p.starts_with("/queries/v1/query-request?") {
                (200, json!({"success": true, "code": "333334", "data": {"getResultUrl": "/queries/q1/result"}}).to_string())
            } else if m == "GET" && p == "/queries/q1/result" {
                (poll.0, poll.1.to_string())
            } else if p.starts_with("/queries/v1/abort-request?") {
                (200, json!({"success": true}).to_string())
            } else {
                (404, "{}".into())
            }
        })
        .await;
        (inner(&origin), log)
    }

    fn aborts(log: &crate::mock_http::Log) -> Vec<String> {
        log.lock().unwrap().iter().filter(|(_, p, _)| p.starts_with("/queries/v1/abort-request")).map(|(_, _, b)| b.clone()).collect()
    }

    /// An INSERT with array binds: one TEXT array per column (a row per
    /// element, nulls kept), the rows Snowflake says it inserted; a server
    /// that refuses array binds for it gets INSERTs instead.
    #[tokio::test]
    async fn array_inserts_bind_a_text_array_per_column() {
        use databrain_connector_core::{CancellationToken, Session};
        let (origin, log) = crate::mock_http::serve(move |m, p, body| {
            if m == "POST" && p.starts_with("/queries/v1/query-request?") {
                if body.contains("INSERT INTO refused") {
                    (
                        200,
                        json!({"success": false, "code": "002014", "message": "Array bind currently not supported for this query type", "data": {}})
                            .to_string(),
                    )
                } else if body.contains("INSERT INTO bad") {
                    (200, json!({"success": false, "code": "100038", "message": "Numeric value 'x' is not recognized", "data": {}}).to_string())
                } else {
                    (200, json!({"success": true, "code": null, "data": {"rowtype": [{"name": "number of rows inserted"}], "rowset": [["3"]]}}).to_string())
                }
            } else {
                (404, "{}".into())
            }
        })
        .await;
        // Off unless the connection turns it on.
        assert!(!SfSession(Arc::new(inner(&origin))).insert_array_possible());
        let s = SfSession(Arc::new(Inner { array_binds: true, ..inner(&origin) }));
        let v = |x: &str| Some(x.to_string());
        let cols = vec![vec![v("1234567890123456789"), v("2"), v("3")], vec![v("0a1b"), None, v("ff")]];
        let types = ["FIXED", "BINARY"];
        assert!(s.insert_array_possible());
        assert_eq!(s.insert_array("INSERT INTO t (a, b) VALUES (?, ?)", cols.clone(), &types, CancellationToken::new()).await.unwrap(), Some(3));
        let sent = log.lock().unwrap().last().unwrap().2.clone();
        let body: serde_json::Value = serde_json::from_str(&sent).unwrap();
        assert_eq!(body["bindings"]["1"], json!({"type": "FIXED", "value": ["1234567890123456789", "2", "3"]}));
        assert_eq!(body["bindings"]["2"], json!({"type": "BINARY", "value": ["0a1b", null, "ff"]}));
        assert_eq!(body["sqlText"], "INSERT INTO t (a, b) VALUES (?, ?)");
        assert_eq!(s.insert_array("INSERT INTO refused (a, b) VALUES (?, ?)", cols.clone(), &types, CancellationToken::new()).await.unwrap(), None);
        let e = s.insert_array("INSERT INTO bad (a, b) VALUES (?, ?)", cols, &types, CancellationToken::new()).await.unwrap_err();
        assert!(e.message.contains("not recognized"), "{}", e.message);
    }

    /// The login's array bind threshold limits the values of a call.
    #[test]
    fn the_login_says_how_many_values_a_call_may_bind() {
        let v = json!({"data": {"parameters": [{"name": "TIMEZONE", "value": "UTC"}, {"name": "CLIENT_STAGE_ARRAY_BINDING_THRESHOLD", "value": 65280}]}});
        assert_eq!(login_parameter(&v, "CLIENT_STAGE_ARRAY_BINDING_THRESHOLD"), Some(65_280));
        assert_eq!(login_parameter(&json!({"data": {}}), "CLIENT_STAGE_ARRAY_BINDING_THRESHOLD"), None);
        let i = inner("http://x");
        i.token.try_lock().unwrap().bind_threshold = Some(65_280);
        assert_eq!(databrain_connector_core::Session::insert_array_values(&SfSession(Arc::new(i))), Some(65_279));
    }

    /// The submit carries one requestId, and an abort names that one.
    #[tokio::test]
    async fn a_failed_poll_aborts_the_query_it_submitted() {
        for poll in [(0, ""), (502, "<html>Bad gateway</html>"), (200, "{\"unexpected\": 1}")] {
            let (i, log) = running(poll).await;
            let err = i.query("select 1", "rid-1", &databrain_connector_core::CancellationToken::new(), None).await.unwrap_err();
            assert!(err.kind != ErrorKind::Query, "{poll:?}: {err:?}");
            let submit = log.lock().unwrap().iter().find(|(_, p, _)| p.starts_with("/queries/v1/query-request")).unwrap().1.clone();
            assert_eq!(submit.matches("requestId=").count(), 1, "{submit}");
            assert!(submit.ends_with("requestId=rid-1"), "{submit}");
            let a = aborts(&log);
            assert_eq!(a.len(), 1, "{poll:?}");
            assert!(a[0].contains("\"requestId\":\"rid-1\""), "{}", a[0]);
        }
    }

    /// The server said how the query ended (failed, or done): nothing to abort.
    #[tokio::test]
    async fn a_query_that_ended_is_not_aborted() {
        let failed: &'static str = r#"{"success": false, "code": "002003", "message": "Object 'T' does not exist", "data": {}}"#;
        let done: &'static str = r#"{"success": true, "code": null, "data": {"rowtype": [], "rowset": []}}"#;
        for (poll, ok) in [(failed, false), (done, true)] {
            let (i, log) = running((200, poll)).await;
            let r = i.query("select 1", "rid-2", &databrain_connector_core::CancellationToken::new(), None).await;
            assert_eq!(r.is_ok(), ok);
            assert!(aborts(&log).is_empty(), "{poll}");
        }
    }

    /// Nobody reads the rows any more (the stream dropped): the query is aborted.
    #[tokio::test]
    async fn a_dropped_stream_aborts_the_query() {
        let (i, log) = running((200, r#"{"success": true, "code": "333334", "data": {"getResultUrl": "/queries/q1/result"}}"#)).await;
        let (tx, stream) = databrain_connector_core::QueryStream::channel(1);
        drop(stream);
        let err = i.query("select 1", "rid-3", &databrain_connector_core::CancellationToken::new(), Some(&tx)).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Cancelled);
        assert_eq!(aborts(&log).len(), 1);
    }
}
