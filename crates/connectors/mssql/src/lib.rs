//! Microsoft SQL Server / Azure SQL connector built on `tiberius`.
//!
//! Auth: SQL login, Windows (NTLM, `DOMAIN\user`), and Microsoft Entra ID
//! tokens (browser, device code, service principal or `az login`).
//! Cancellation drops the connection (TDS attention is not supported by the
//! driver); the next statement reconnects transparently. At the row limit a
//! plain read stops on the server (`SET ROWCOUNT`); other statements stop
//! reading and replace the connection, unless it carries session state
//! (`databrain_connector_core::ConnState`), when the rest is read instead.

mod bulk;
mod config;
mod error;
mod exec;
mod schema;
mod session;
mod types;

use crate::config::Opener;
use async_trait::async_trait;
use databrain_auth::AuthContext;
use databrain_auth::AuthMethodKind;
use databrain_auth::CliKind;
use databrain_auth::ClientAuthStyle;
use databrain_auth::CredentialSource;
use databrain_auth::OAuthConfig;
use databrain_connector_core::Capabilities;
use databrain_connector_core::ConnectionConfig;
use databrain_connector_core::Connector;
use databrain_connector_core::ConnectorError;
use databrain_connector_core::ConnectorInfo;
use databrain_connector_core::ConnectorKind;
use databrain_connector_core::FieldSpec;
use databrain_connector_core::Result;
use databrain_connector_core::Session;
use databrain_connector_core::SslMode;
use std::sync::Arc;
use tiberius::Config;
use tiberius::EncryptionLevel;
use tokio::sync::Mutex;

pub use bulk::bench_rows;
pub use session::MssqlSession;

const ENTRA_SCOPE: &str = "https://database.windows.net//.default";

#[derive(Debug, Default)]
pub struct MssqlConnector;

impl MssqlConnector {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Connector for MssqlConnector {
    fn info(&self) -> ConnectorInfo {
        ConnectorInfo {
            kind: ConnectorKind::Mssql,
            traits: ConnectorKind::Mssql.traits(),
            display_name: "SQL Server",
            default_port: Some(1433),
            uses_file: false,
            auth_methods: vec![
                AuthMethodKind::Password,
                AuthMethodKind::OauthBrowser,
                AuthMethodKind::DeviceCode,
                AuthMethodKind::ClientCredentials,
                AuthMethodKind::CloudCli,
            ],
            capabilities: Capabilities { ssh: true },
            fields: vec![
                FieldSpec::new("host", "Host").required().placeholder("localhost or myserver.database.windows.net"),
                FieldSpec::new("port", "Port").placeholder("1433"),
                FieldSpec::new("database", "Database")
                    .placeholder("(all databases)")
                    .help("Empty: the explorer lists every database you can access, like catalogs; name tables as database.schema.table"),
                FieldSpec::new("instance", "Instance name").placeholder("(optional, e.g. SQLEXPRESS)"),
                FieldSpec::new("tenant", "Entra tenant").placeholder("organizations").help("For Microsoft Entra ID sign-in"),
                FieldSpec::new("trust_cert", "Trust server certificate").placeholder("false"),
            ],
            note: Some("Use DOMAIN\\user for Windows (NTLM) logins. Entra ID sign-in needs an app registration client ID."),
        }
    }

    fn auth_context(&self, cfg: &ConnectionConfig) -> AuthContext {
        let p = cfg.auth.oauth_params().cloned().unwrap_or_default();
        let tenant = p.tenant.clone().or(cfg.opt("tenant").map(str::to_string)).unwrap_or_else(|| "organizations".into());
        let base = format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0");
        let mut scopes: Vec<String> =
            p.scopes.as_deref().map(|s| s.split_whitespace().map(str::to_string).collect()).unwrap_or_else(|| vec![ENTRA_SCOPE.into()]);
        if !matches!(cfg.auth, databrain_auth::AuthMethod::ClientCredentials(_)) && !scopes.iter().any(|s| s == "offline_access") {
            scopes.push("offline_access".into());
        }
        AuthContext {
            oauth: Some(OAuthConfig {
                provider: "Microsoft Entra ID".into(),
                authorize_url: format!("{base}/authorize"),
                token_url: format!("{base}/token"),
                device_url: Some(format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/devicecode")),
                revoke_url: None,
                client_id: p.client_id.unwrap_or_default(),
                client_secret: None,
                scopes,
                redirect_host: "localhost".into(),
                redirect_port: p.redirect_port,
                redirect_path: "/".into(),
                extra_authorize_params: p.user.map(|u| vec![("login_hint".to_string(), u)]).unwrap_or_default(),
                client_auth: ClientAuthStyle::Body,
            }),
            cli: Some(CliKind::Azure { resource: "https://database.windows.net/".into() }),
            google_scopes: vec![],
        }
    }

    async fn connect(&self, cfg: &ConnectionConfig, creds: Arc<dyn CredentialSource>) -> Result<Box<dyn Session>> {
        let (c, use_browser) = tds_config(cfg);
        let all_dbs = cfg.database.as_deref().is_none_or(|d| d.trim().is_empty());
        // The login is asked for at each connection (reconnects too): a kept
        // Entra token would expire after about an hour.
        let mut opener = Opener { config: c, use_browser, creds };
        let conn = open_or_plain(&mut opener, cfg.ssl_mode).await?;
        Ok(Box::new(MssqlSession {
            opener: Arc::new(opener),
            conn: Arc::new(Mutex::new(Some(conn))),
            state: Default::default(),
            user_rowcount: Default::default(),
            all_dbs,
            db_cache: Default::default(),
        }))
    }

    /// SQL Server takes a new password for an expired one (18487) or one
    /// that must be changed (18488) only as part of the sign-in: LOGIN7's
    /// ChangePassword (vendor/tiberius/DATABRAIN.md). SQL Server logins only:
    /// a Windows or Entra ID password is changed with their own tools. It
    /// signs in to the login's default database: a connection's database
    /// it can't open would fail the sign-in after the server had changed
    /// the password, which then wouldn't be saved. It is never sent without
    /// encryption unless the connection's SSL mode is Disable: under Prefer
    /// a server that can't encrypt is refused (the new password is the one
    /// kept, and the login's obfuscation is trivially reversed).
    async fn connect_changing_password(&self, cfg: &ConnectionConfig, creds: Arc<dyn CredentialSource>, new: &str) -> Result<()> {
        match creds.get().await? {
            databrain_auth::Credential::Password { user, .. } if !user.contains('\\') => {}
            databrain_auth::Credential::Password { .. } => {
                return Err(ConnectorError::unsupported("A Windows login's password is changed in Windows (or by an administrator), not from DataBrain"));
            }
            _ => return Err(ConnectorError::unsupported("Only a SQL Server login's password can be changed from DataBrain")),
        }
        change_password_by(cfg, creds, new, |c, use_browser| async move { config::open(&c, use_browser).await.map(drop) }).await
    }
}

/// A sign-in that sets the new password (LOGIN7's), made by `connect` from
/// the config (the login, the new password and the server's settings).
/// It signs in to the login's default database: one the connection names
/// but the login can't open would fail the sign-in after the server had
/// changed the password, and the app wouldn't save it. Under SSL Prefer a
/// server that can't encrypt isn't tried again in plain, as connections
/// are: LOGIN7 only obfuscates the password it carries.
async fn change_password_by<F, Fut>(cfg: &ConnectionConfig, creds: Arc<dyn CredentialSource>, new: &str, connect: F) -> Result<()>
where
    F: Fn(Config, bool) -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    let mut cfg = cfg.clone();
    cfg.database = None;
    let (mut c, use_browser) = tds_config(&cfg);
    c.new_password(new);
    let opener = Opener { config: c, use_browser, creds };
    match opener.open_by(|c| connect(c, use_browser)).await {
        Ok(()) => Ok(()),
        Err(e) if error::prefer_falls_back(cfg.ssl_mode, &e) => Err(ConnectorError::connection(
            "The server can't encrypt the connection, so the new password isn't sent: set the connection's SSL mode to Disable to send it anyway",
        )),
        Err(e) => Err(e),
    }
}

/// The server settings for a connection (everything but the login), and
/// whether SQL Browser finds the port (a named instance without one).
fn tds_config(cfg: &ConnectionConfig) -> (Config, bool) {
    let mut c = Config::new();
    c.host(cfg.host_or_default());
    if let Some(p) = cfg.port {
        c.port(p);
    }
    if let Some(db) = cfg.database.as_deref().filter(|d| !d.is_empty()) {
        c.database(db);
    }
    if let Some(i) = cfg.opt("instance") {
        c.instance_name(i);
    }
    c.application_name("DataBrain");
    let trust = cfg.opt("trust_cert").is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1");
    match cfg.ssl_mode {
        SslMode::Disable => c.encryption(EncryptionLevel::NotSupported),
        SslMode::Prefer => {
            c.encryption(EncryptionLevel::On);
            c.trust_cert();
        }
        SslMode::Require => {
            c.encryption(EncryptionLevel::Required);
            c.trust_cert();
        }
        SslMode::VerifyFull => {
            c.encryption(EncryptionLevel::Required);
            if trust {
                c.trust_cert();
            }
        }
    }
    if trust {
        c.trust_cert();
    }
    let use_browser = cfg.opt("instance").is_some() && cfg.port.is_none();
    (c, use_browser)
}

/// A connection; a server that can't encrypt gets a plain one under
/// Prefer (as encrypt=false in other drivers), which reconnects keep.
async fn open_or_plain(opener: &mut Opener, ssl: SslMode) -> Result<config::Conn> {
    match opener.open().await {
        Ok(conn) => Ok(conn),
        Err(e) if error::prefer_falls_back(ssl, &e) => {
            opener.config.encryption(EncryptionLevel::NotSupported);
            opener.open().await
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use databrain_auth::{AuthMethod, InlineCredentialSource};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn login(pw: &str) -> Arc<dyn CredentialSource> {
        Arc::new(InlineCredentialSource::new(AuthMethod::Password { user: "sa".into() }, Some(secrecy::SecretString::from(pw.to_string()))))
    }

    fn cfg(ssl: SslMode, port: Option<u16>) -> ConnectionConfig {
        let mut c = ConnectionConfig::new(ConnectorKind::Mssql, AuthMethod::Password { user: "sa".into() });
        c.host = Some("127.0.0.1".into());
        c.port = port;
        c.database = Some("sales".into());
        c.ssl_mode = ssl;
        c
    }

    fn no_tls() -> ConnectorError {
        ConnectorError::connection("Server does not allow the requested encryption level.").with_code(error::TLS_UNAVAILABLE)
    }

    /// The change signs in once, to the login's default database (not the
    /// connection's), asking for encryption and carrying the new password.
    /// Under Prefer a server that can't encrypt gets no second, plain try:
    /// the "isn't sent" error; under Disable the change is sent in plain.
    #[tokio::test]
    async fn a_password_change_is_never_sent_in_plain_under_prefer() {
        let tries = AtomicUsize::new(0);
        let seen = std::sync::Mutex::new(Vec::<String>::new());
        let e = change_password_by(&cfg(SslMode::Prefer, Some(1433)), login("Old_pw_1"), "New_pw_2", |c, _| {
            tries.fetch_add(1, Ordering::SeqCst);
            seen.lock().unwrap().push(format!("{c:?}"));
            async { Err(no_tls()) }
        })
        .await
        .unwrap_err();
        assert_eq!(tries.load(Ordering::SeqCst), 1, "no plain retry");
        assert!(e.message.contains("isn't sent") && e.message.contains("Disable"), "{}", e.message);
        let c = seen.lock().unwrap()[0].clone();
        assert!(c.contains("database: None"), "the login's default database: {c}");
        assert!(c.contains("encryption: On"), "{c}");
        assert!(c.contains("new_password: Some"), "{c}");

        // Require: the server's own refusal, as for any connection.
        let e = change_password_by(&cfg(SslMode::Require, None), login("p"), "n", |_, _| async { Err(no_tls()) }).await.unwrap_err();
        assert_eq!(e.code.as_deref(), Some(error::TLS_UNAVAILABLE));
        assert!(!e.message.contains("isn't sent"));

        // Disable: sent without encryption, once.
        let tries = AtomicUsize::new(0);
        change_password_by(&cfg(SslMode::Disable, None), login("p"), "n", |c, _| {
            tries.fetch_add(1, Ordering::SeqCst);
            let c = format!("{c:?}");
            async move {
                assert!(c.contains("encryption: NotSupported") && c.contains("database: None"), "{c}");
                Ok(())
            }
        })
        .await
        .unwrap();
        assert_eq!(tries.load(Ordering::SeqCst), 1);

        // Other failures (a wrong current password) come back as they are.
        let e = change_password_by(&cfg(SslMode::Prefer, None), login("p"), "n", |_, _| async {
            Err(ConnectorError::query("Login failed for user 'sa'.").with_code("18456 (line 1)"))
        })
        .await
        .unwrap_err();
        assert_eq!(e.code.as_deref(), Some("18456 (line 1)"));
    }

    /// A server whose PRELOGIN answer says it can't encrypt (ENCRYPT_NOT_SUP),
    /// counting connections and the packet types it gets after that answer.
    async fn plain_only_server() -> (u16, Arc<AtomicUsize>, Arc<std::sync::Mutex<Vec<u8>>>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let (conns, after) = (Arc::new(AtomicUsize::new(0)), Arc::new(std::sync::Mutex::new(Vec::new())));
        let (c2, a2) = (conns.clone(), after.clone());
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                c2.fetch_add(1, Ordering::SeqCst);
                let after = a2.clone();
                tokio::spawn(async move {
                    let mut first = true;
                    loop {
                        let mut h = [0u8; 8];
                        if s.read_exact(&mut h).await.is_err() {
                            return;
                        }
                        let len = u16::from_be_bytes([h[2], h[3]]) as usize;
                        let mut body = vec![0; len.saturating_sub(8)];
                        if s.read_exact(&mut body).await.is_err() {
                            return;
                        }
                        if !first {
                            after.lock().unwrap().push(h[0]);
                            return;
                        }
                        first = false;
                        // VERSION (6 bytes at 11), ENCRYPTION (1 byte at 17): 2 = not supported.
                        let payload = [0x00, 0, 11, 0, 6, 0x01, 0, 17, 0, 1, 0xff, 16, 0, 0, 0, 0, 0, 0x02];
                        let mut p = vec![0x04, 0x01, 0, (8 + payload.len()) as u8, 0, 0, 1, 0];
                        p.extend_from_slice(&payload);
                        if s.write_all(&p).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (port, conns, after)
    }

    /// On the wire: against a server that can't encrypt, a password change
    /// under Prefer makes one connection and sends no LOGIN7 (packet type
    /// 0x10, which would carry both passwords); a plain sign-in under Prefer
    /// does fall back and sends its LOGIN7 on a second connection.
    #[tokio::test]
    async fn no_login_packet_reaches_a_server_that_cant_encrypt() {
        let (port, conns, after) = plain_only_server().await;
        let e = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            MssqlConnector.connect_changing_password(&cfg(SslMode::Prefer, Some(port)), login("Old_pw_1"), "New_pw_2"),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(e.message.contains("isn't sent"), "{}", e.message);
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(conns.load(Ordering::SeqCst), 1);
        assert!(after.lock().unwrap().is_empty(), "packets after PRELOGIN: {:?}", after.lock().unwrap());

        let (port, conns, after) = plain_only_server().await;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(10), MssqlConnector.connect(&cfg(SslMode::Prefer, Some(port)), login("p"))).await;
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(conns.load(Ordering::SeqCst), 2, "a connection falls back to plain");
        assert_eq!(after.lock().unwrap().as_slice(), &[0x10], "and signs in on it");
    }
}
