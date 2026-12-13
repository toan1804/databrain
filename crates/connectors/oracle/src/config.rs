//! Connecting: driver choice, connect string and opening a session.

use crate::agent;
use crate::client;
use crate::error::client_missing;
use crate::error::map_err;
use crate::exec::blocking;
use crate::native;
use crate::session::Backend;
use crate::session::OracleSession;
use databrain_auth::Credential;
use databrain_auth::CredentialSource;
use databrain_connector_core::ConnectionConfig;
use databrain_connector_core::ConnectorError;
use databrain_connector_core::Result;
use oracle::Connection;
use secrecy::ExposeSecret;
use std::sync::Arc;
use std::sync::Mutex;

pub(crate) fn init_client(lib_dir: Option<&str>) -> Result<()> {
    // Tried again on every connect until the library loads (e.g. right
    // after installing Instant Client). Until then nothing connects: the
    // driver would load Instant Client from the library search path (and,
    // on macOS, the current folder), which DataBrain never chooses.
    match client::init_client(lib_dir, &[]) {
        Ok(()) => Ok(()),
        Err(client::InitError::Changed(m)) => Err(ConnectorError::config(m)),
        Err(client::InitError::Load(m)) if m.contains("DPI-1047") => Err(client_missing(&m)),
        Err(client::InitError::Load(m)) => Err(ConnectorError::connection(format!("Oracle Instant Client could not be loaded: {m}"))),
        // Found but not loadable: installing it again wouldn't help.
        Err(client::InitError::Broken(m)) => Err(ConnectorError::connection(m)),
    }
}

pub(crate) fn connect_string(cfg: &ConnectionConfig) -> String {
    if let Some(cs) = cfg.opt("connect_string") {
        return cs.to_string();
    }
    let service = cfg.opt("service_name").or(cfg.database.as_deref().filter(|d| !d.is_empty())).unwrap_or("FREEPDB1");
    format!("{}:{}/{}", cfg.host_or_default(), cfg.port.unwrap_or(1521), service)
}

/// A connect string written as SQL*Plus takes it, `user/password@host…`,
/// is refused before it is used: the drivers don't read a sign-in there
/// (Instant Client looks for a host named `user`), and their errors quote
/// the connect string, password and all.
fn refuse_sign_in_in_connect_string(cfg: &ConnectionConfig) -> Result<()> {
    let Some(cs) = cfg.opt("connect_string").map(str::trim) else { return Ok(()) };
    let signs_in = !cs.starts_with('(') && cs.find('@').is_some_and(|at| cs[..at].contains('/'));
    if signs_in {
        return Err(ConnectorError::config(
            "The connect string has a user and password in it (user/password@…): enter them in the User and Password fields, and only host:port/service (or a TNS alias or descriptor) as the connect string",
        ));
    }
    Ok(())
}

pub(crate) async fn open(cfg: &ConnectionConfig, creds: Arc<dyn CredentialSource>) -> Result<OracleSession> {
    refuse_sign_in_in_connect_string(cfg)?;
    {
        let (user, password) = match creds.get().await? {
            Credential::Password { user, password } => (user, password.expose_secret().to_string()),
            _ => return Err(ConnectorError::config("Oracle requires user/password authentication")),
        };
        if uses_native(cfg) {
            match native::open(cfg, &user, password.clone(), creds.clone()).await? {
                native::Opened::Native(n) => return Ok(OracleSession { backend: Backend::Native(Arc::new(n)) }),
                // The go-ora helper speaks native network encryption: it
                // connects this server from now on.
                native::Opened::NeedsEncryption => needs_encryption(cfg),
            }
        }
        if !uses_instant_client(cfg) {
            let path = agent::ensure().await?;
            let a = agent::Agent::spawn(&path).await?;
            a.call(thin_sign_in(cfg, "connect", &user, &password)).await?;
            return Ok(OracleSession { backend: Backend::Thin(a) });
        }
        let cs = connect_string(cfg);
        let lib = cfg.opt("client_lib_dir").map(str::to_string);
        let read_only = cfg.read_only;
        let conn = blocking(move || {
            init_client(lib.as_deref())?;
            let mut c = Connection::connect(&user, &password, &cs).map_err(map_err)?;
            // Read-only: one READ ONLY transaction, never committed (with
            // autocommit on, it would end right after it starts).
            c.set_autocommit(!read_only);
            let _ = c.execute("alter session set nls_date_format = 'YYYY-MM-DD HH24:MI:SS'", &[]);
            // put_line output is kept for the app to read after each block
            // (no limit: the app reads it after every block or CALL).
            let _ = c.execute("begin dbms_output.enable(null); end;", &[]);
            if read_only {
                c.execute("set transaction read only", &[]).map_err(map_err)?;
            }
            Ok(c)
        })
        .await?;
        Ok(OracleSession { backend: Backend::Thick { conn: Arc::new(conn), lock: Arc::new(Mutex::new(())), read_only } })
    }
}

/// The thin helper's sign-in request (`op`: connect, change_password).
fn thin_sign_in(cfg: &ConnectionConfig, op: &str, user: &str, password: &str) -> serde_json::Value {
    let options: serde_json::Map<String, serde_json::Value> =
        parse_driver_options(cfg.opt("driver_options").unwrap_or("")).into_iter().map(|(k, v)| (k, serde_json::Value::String(v))).collect();
    serde_json::json!({
        "op": op,
        "user": user,
        "password": password,
        "host": cfg.host_or_default(),
        "port": cfg.port.unwrap_or(1521),
        "service": cfg.opt("service_name").or(cfg.database.as_deref().filter(|d| !d.is_empty())).unwrap_or("FREEPDB1"),
        "connect_string": cfg.opt("connect_string").unwrap_or(""),
        "options": options,
        "read_only": cfg.read_only,
    })
}

/// Sign in with the expired password in `creds`, setting `new` as it
/// signs in (an expired password allows that, and nothing else), then sign
/// out: OCI's password change at logon with Instant Client; the thin
/// driver's new password at sign-in; the go-ora helper's `change_password`
/// (AUTH_NEWPASSWORD, helper 0.1.10).
pub(crate) async fn change_expired_password(cfg: &ConnectionConfig, creds: Arc<dyn CredentialSource>, new: &str) -> Result<()> {
    refuse_sign_in_in_connect_string(cfg)?;
    let (user, password) = match creds.get().await? {
        Credential::Password { user, password } => (user, password.expose_secret().to_string()),
        _ => return Err(ConnectorError::config("Oracle requires user/password authentication")),
    };
    if uses_native(cfg) {
        if native::change_expired_password(cfg, &user, &password, new).await? {
            return Ok(());
        }
        needs_encryption(cfg);
    }
    if !uses_instant_client(cfg) {
        let a = agent::Agent::spawn(&agent::ensure().await?).await?;
        let mut req = thin_sign_in(cfg, "change_password", &user, &password);
        req["new_password"] = serde_json::Value::String(new.to_string());
        a.call(req).await?;
        return Ok(());
    }
    let cs = connect_string(cfg);
    let lib = cfg.opt("client_lib_dir").map(str::to_string);
    let new = new.to_string();
    blocking(move || {
        init_client(lib.as_deref())?;
        let conn = oracle::Connector::new(&user, &password, &cs).new_password(&new).connect().map_err(map_err)?;
        let _ = conn.close();
        Ok(())
    })
    .await
}

/// Instant Client (thick) driver chosen for this connection?
pub fn uses_instant_client(cfg: &ConnectionConfig) -> bool {
    matches!(cfg.opt("driver").map(str::trim), Some("instant_client" | "thick"))
}

/// The thin driver's go-ora helper for this connection: chosen
/// (`thin_helper`), given go-ora's options (`driver_options`), or the server
/// was found to require native network encryption, which only the helper
/// speaks. Else the in-process thin driver ([`native`]).
pub fn uses_helper(cfg: &ConnectionConfig) -> bool {
    if uses_instant_client(cfg) {
        return false;
    }
    matches!(cfg.opt("driver").map(str::trim), Some("thin_helper"))
        || cfg.opt("driver_options").is_some_and(|o| !o.trim().is_empty())
        || ENCRYPTED.lock().unwrap_or_else(|e| e.into_inner()).contains(&encryption_key(cfg))
}

/// The in-process thin driver for this connection?
fn uses_native(cfg: &ConnectionConfig) -> bool {
    !uses_instant_client(cfg) && !uses_helper(cfg)
}

/// Servers found to require native network encryption (this run of the app).
static ENCRYPTED: std::sync::Mutex<std::collections::BTreeSet<String>> = std::sync::Mutex::new(std::collections::BTreeSet::new());

fn encryption_key(cfg: &ConnectionConfig) -> String {
    native::SignIn::new(cfg, "").key()
}

/// `cfg`'s server requires native network encryption: the helper connects it.
fn needs_encryption(cfg: &ConnectionConfig) {
    tracing::info!("the Oracle server requires native network encryption; the thin driver's go-ora helper connects it");
    ENCRYPTED.lock().unwrap_or_else(|e| e.into_inner()).insert(encryption_key(cfg));
}

/// `KEY=value; KEY=value` (also newlines) → pairs.
pub(crate) fn parse_driver_options(s: &str) -> Vec<(String, String)> {
    s.split([';', '\n'])
        .filter_map(|p| {
            let (k, v) = p.split_once('=')?;
            let k = k.trim();
            (!k.is_empty()).then(|| (k.to_string(), v.trim().to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use databrain_auth::AuthMethod;
    use databrain_connector_core::ConnectorKind;

    /// Which thin driver a connection gets: the built-in one, unless the
    /// go-ora helper is chosen, given go-ora's options, or its server was
    /// found to require native network encryption (that server only).
    #[test]
    fn which_thin_driver() {
        let cfg = |host: &str, options: &[(&str, &str)]| {
            let mut c = ConnectionConfig::new(ConnectorKind::Oracle, AuthMethod::Password { user: "u".into() });
            c.host = Some(host.into());
            for (k, v) in options {
                c.options.insert(k.to_string(), v.to_string());
            }
            c
        };
        let plain = cfg("thin-choice.invalid", &[]);
        assert!(uses_native(&plain) && !uses_helper(&plain));
        assert!(uses_native(&cfg("thin-choice.invalid", &[("driver", "thin")])));
        assert!(uses_native(&cfg("thin-choice.invalid", &[("driver_options", "  ")])), "empty options");
        for o in [&[("driver", "thin_helper")][..], &[("driver", " thin_helper ")], &[("driver_options", "SSL=true")]] {
            let c = cfg("thin-choice.invalid", o);
            assert!(uses_helper(&c) && !uses_native(&c), "{o:?}");
        }
        // Instant Client reads neither.
        let ic = cfg("thin-choice.invalid", &[("driver", "instant_client"), ("driver_options", "SSL=true")]);
        assert!(!uses_helper(&ic) && !uses_native(&ic));

        let encrypted = cfg("nne-server.invalid", &[("service_name", "S")]);
        assert!(uses_native(&encrypted));
        needs_encryption(&encrypted);
        assert!(uses_helper(&encrypted) && !uses_native(&encrypted));
        // The same server as another user: the helper too; another service or server: not.
        let mut other_user = encrypted.clone();
        other_user.auth = AuthMethod::Password { user: "v".into() };
        assert!(uses_helper(&other_user));
        assert!(uses_native(&cfg("nne-server.invalid", &[("service_name", "T")])));
        assert!(uses_native(&cfg("other-server.invalid", &[("service_name", "S")])));
    }

    #[test]
    fn builds_connect_string() {
        let mut c = ConnectionConfig::new(ConnectorKind::Oracle, AuthMethod::Password { user: "u".into() });
        c.host = Some("db".into());
        c.options.insert("service_name".into(), "ORCLPDB1".into());
        assert_eq!(connect_string(&c), "db:1521/ORCLPDB1");
        c.options.insert("connect_string".into(), "prod_tns".into());
        assert_eq!(connect_string(&c), "prod_tns");
    }

    /// `user/password@host…` as the connect string is refused before either
    /// driver gets it (Instant Client's ORA-12262 quotes it, password and
    /// all), naming neither; a sign-in, a password change and other connect
    /// strings go on.
    #[tokio::test]
    async fn a_password_in_the_connect_string_is_refused_unsaid() {
        use databrain_auth::InlineCredentialSource;
        let cfg = |cs: &str| {
            let mut c = ConnectionConfig::new(ConnectorKind::Oracle, AuthMethod::Password { user: "u".into() });
            c.options.insert("connect_string".into(), cs.into());
            c
        };
        for cs in ["scott/Tiger-SECRET@db:1521/ORCL", "scott/Tiger-SECRET@//db/ORCL", " u/p@w-SECRET@prod_tns"] {
            let e = refuse_sign_in_in_connect_string(&cfg(cs)).unwrap_err();
            assert!(e.message.contains("user and password in it") && !e.message.contains("SECRET"), "{cs}: {}", e.message);
            let creds = || -> Arc<dyn CredentialSource> {
                Arc::new(InlineCredentialSource::new(AuthMethod::Password { user: "u".into() }, Some(secrecy::SecretString::from("pw".to_string()))))
            };
            let Err(e) = open(&cfg(cs), creds()).await else { panic!("connected") };
            assert!(!e.message.contains("SECRET"), "{}", e.message);
            let e = change_expired_password(&cfg(cs), creds(), "new").await.unwrap_err();
            assert!(!e.message.contains("SECRET"), "{}", e.message);
        }
        for cs in [
            "db:1521/ORCL",
            "//db/ORCL",
            "tcps://db:2484/svc?wallet_location=/w",
            "prod_tns",
            "(DESCRIPTION=(ADDRESS=(HOST=db)(PORT=1521))(CONNECT_DATA=(SERVICE_NAME=S)))",
        ] {
            assert!(refuse_sign_in_in_connect_string(&cfg(cs)).is_ok(), "{cs}");
        }
        assert!(refuse_sign_in_in_connect_string(&ConnectionConfig::new(ConnectorKind::Oracle, AuthMethod::Password { user: "u".into() })).is_ok());
    }

    /// Instant Client that can't be loaded stops the connect before the
    /// driver looks on the library search path (or in the current folder):
    /// told as missing, with the install offered; a checked folder whose
    /// libraries changed is refused as such.
    #[test]
    fn nothing_connects_until_instant_client_loads() {
        let _g = crate::client::tests::globals();
        let _reset = crate::client::tests::Reset;
        if oracle::InitParams::is_initialized() {
            return; // a live test loaded a real Instant Client: nothing is tried again
        }
        client::set_reload(None);
        client::set_default_dir(None);
        client::set_trusted(None);
        let e = init_client(None).unwrap_err();
        assert_eq!(e.code.as_deref(), Some("oracle_client_missing"), "{e:?}");
        assert!(e.message.contains("choose its folder or install it"), "{}", e.message);
        assert!(!oracle::InitParams::is_initialized(), "nothing was loaded");

        let dir = std::env::temp_dir().join(format!("dbtest-ic-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(client::library_name()), b"not a library").unwrap();
        let d = dir.to_string_lossy().into_owned();
        // The library is there but doesn't load: told so, not as missing.
        let e = init_client(Some(&d)).unwrap_err();
        assert_eq!((e.kind, e.code.as_deref()), (databrain_connector_core::ErrorKind::Connection, None), "{e:?}");
        assert!(e.message.starts_with(&format!("Oracle Instant Client in {d} could not be loaded.")), "{}", e.message);
        assert!(!oracle::InitParams::is_initialized());

        // A folder without it: missing, with the folder tried.
        let empty = dir.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let e = init_client(Some(&empty.to_string_lossy())).unwrap_err();
        assert_eq!(e.code.as_deref(), Some("oracle_client_missing"), "{e:?}");
        assert!(e.message.contains(&*empty.to_string_lossy()), "{}", e.message);
        assert!(!oracle::InitParams::is_initialized());

        client::set_trusted(Some((d.clone(), client::manifest(&dir).unwrap())));
        std::fs::write(dir.join(client::library_name()), b"replaced").unwrap();
        let e = init_client(Some(&d)).unwrap_err();
        assert_eq!(e.kind, databrain_connector_core::ErrorKind::Config, "{e:?}");
        assert!(e.message.contains("changed since DataBrain checked it"), "{}", e.message);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
