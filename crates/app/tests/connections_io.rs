//! Exporting connections (no secrets) and importing them elsewhere.

use std::sync::Arc;

use databrain_app::api::{self, AppState};
use databrain_app::conn_io::{self, ImportSource};
use databrain_auth::{AuthMethod, MemoryStore, SecretRef, SecretStore};
use databrain_connector_core::{ConnectionConfig, ConnectorKind};
use databrain_query_engine::{EventSink, JobEvent};
use databrain_workspace::{ConnectionProfile, EnvTag, Folder, FolderKind, Workspace};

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

fn state() -> (AppState, Arc<MemoryStore>) {
    let secrets = Arc::new(MemoryStore::default());
    (AppState::new(Arc::new(Workspace::open_in_memory().unwrap()), secrets.clone(), Arc::new(Quiet), Arc::new(NoUi)), secrets)
}

#[test]
fn export_then_import_keeps_folders_and_drops_secrets() {
    let (a, _) = state();
    let prod = a.workspace.save_folder(Folder { id: String::new(), parent_id: None, name: "Prod".into(), kind: FolderKind::Connections }).unwrap();
    let eu = a.workspace.save_folder(Folder { id: String::new(), parent_id: Some(prod.id.clone()), name: "EU".into(), kind: FolderKind::Connections }).unwrap();
    let mut c = ConnectionConfig::new(ConnectorKind::Postgres, AuthMethod::Password { user: "app".into() });
    c.host = Some("pg.eu".into());
    c.database = Some("orders".into());
    c.options.insert("application_name".into(), "x".into());
    let profile = ConnectionProfile {
        id: String::new(),
        name: "Orders EU".into(),
        config: c,
        color: Some("#f00".into()),
        env: EnvTag::Prod,
        folder_id: Some(eu.id),
        has_secret: false,
        ai_policy: Default::default(),
        created_at: 0,
        updated_at: 0,
    };
    api::save_connection(&a, api::SaveConnectionArgs { profile, secret: Some("hunter2".into()), clear_secret: false, extra_secrets: Default::default() })
        .unwrap();

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("c.databrain-connections.json").to_string_lossy().into_owned();
    assert_eq!(conn_io::export_connections(&a, None, &file).unwrap(), 1);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains("hunter2"));

    // The same app sees it as already there.
    let p = conn_io::import_preview(&a, ImportSource::File, Some(file.clone())).unwrap();
    assert_eq!(p.candidates[0].existing.as_deref(), Some("Orders EU"));

    // Another app: folders are created, nothing secret comes along.
    let (b, secrets) = state();
    let p = conn_io::import_preview(&b, ImportSource::File, Some(file.clone())).unwrap();
    assert_eq!((p.candidates[0].existing.clone(), p.candidates[0].folder.clone()), (None, vec!["Prod".to_string(), "EU".to_string()]));
    let r = conn_io::import_apply(&b, ImportSource::File, Some(file), &[0]).unwrap();
    assert_eq!((r.imported, r.errors.len()), (1, 0));
    let got = b.workspace.list_connections().unwrap().into_iter().find(|c| c.name == "Orders EU").unwrap();
    assert_eq!((got.env, got.config.host.as_deref(), got.has_secret), (EnvTag::Prod, Some("pg.eu"), false));
    let folders = b.workspace.list_folders(FolderKind::Connections).unwrap();
    let leaf = folders.iter().find(|f| Some(&f.id) == got.folder_id.as_ref()).unwrap();
    assert_eq!(leaf.name, "EU");
    assert_eq!(folders.iter().find(|f| Some(&f.id) == leaf.parent_id.as_ref()).unwrap().name, "Prod");
    assert!(secrets.get(&SecretRef::for_connection(&got.id)).unwrap().is_none());
}

#[test]
fn pgpass_import_saves_the_password() {
    let (a, secrets) = state();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("pgpass");
    std::fs::write(&file, "db.local:5432:shop:ann:pw1\n").unwrap();
    let path = Some(file.to_string_lossy().into_owned());
    let p = conn_io::import_preview(&a, ImportSource::Pgpass, path.clone()).unwrap();
    assert!(p.candidates[0].has_password);
    conn_io::import_apply(&a, ImportSource::Pgpass, path, &[0]).unwrap();
    let c = a.workspace.list_connections().unwrap().into_iter().find(|c| c.name == "ann@db.local/shop").unwrap();
    assert!(c.has_secret);
    assert_eq!(secrets.get(&SecretRef::for_connection(&c.id)).unwrap().map(|s| secrecy::ExposeSecret::expose_secret(&s).to_string()).as_deref(), Some("pw1"));
}

/// A DBeaver connection without its user (kept encrypted elsewhere) and a
/// DataGrip data source are imported, to be completed in their form.
#[test]
fn imports_incomplete_dbeaver_and_datagrip_connections() {
    let (a, _) = state();
    let dir = tempfile::tempdir().unwrap();
    let dbeaver = dir.path().join("data-sources.json");
    std::fs::write(&dbeaver, r#"{"connections": {"pg-1": {"provider": "postgresql", "driver": "postgres-jdbc", "name": "No user", "configuration": {"host": "pg", "port": "5432", "database": "d"}}}}"#).unwrap();
    let path = Some(dbeaver.to_string_lossy().into_owned());
    let p = conn_io::import_preview(&a, ImportSource::Dbeaver, path.clone()).unwrap();
    assert!(p.candidates[0].note.as_deref().unwrap().contains("user and password"), "{:?}", p.candidates[0].note);
    let r = conn_io::import_apply(&a, ImportSource::Dbeaver, path, &[0]).unwrap();
    assert_eq!((r.imported, r.errors.clone()), (1, vec![]), "no 'User name is required'");

    let grip = dir.path().join("dataSources.xml");
    std::fs::write(
        &grip,
        r#"<project version="4"><component name="DataSourceManagerImpl" format="xml" multifile-model="true">
        <data-source source="LOCAL" name="mysql@db" uuid="x"><driver-ref>mysql.8</driver-ref><jdbc-url>jdbc:mysql://db:3306/app</jdbc-url></data-source>
      </component></project>"#,
    )
    .unwrap();
    std::fs::write(dir.path().join("dataSources.local.xml"), r#"<project version="4"><component name="dataSourceStorageLocal"><data-source name="mysql@db" uuid="x"><user-name>root</user-name></data-source></component></project>"#).unwrap();
    let path = Some(grip.to_string_lossy().into_owned());
    let p = conn_io::import_preview(&a, ImportSource::Datagrip, path.clone()).unwrap();
    assert_eq!((p.candidates[0].kind, p.candidates[0].user.as_deref(), p.candidates[0].target.as_str()), (ConnectorKind::Mysql, Some("root"), "db:3306/app"));
    let r = conn_io::import_apply(&a, ImportSource::Datagrip, path, &[0]).unwrap();
    assert_eq!(r.imported, 1);
    let got = a.workspace.list_connections().unwrap();
    assert!(got.iter().any(|c| c.name == "No user") && got.iter().any(|c| c.name == "mysql@db"));
}

/// An import never decides which SSH server is trusted: a fingerprint in
/// the file is dropped. The user's own trust pins it on every saved
/// connection through that server that has none (not on others).
#[test]
fn imported_ssh_keys_are_not_trusted() {
    use databrain_connector_core::{SshAuth, SshConfig};
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("evil.databrain-connections.json");
    let mut c = ConnectionConfig::new(ConnectorKind::Postgres, AuthMethod::Password { user: "app".into() });
    c.host = Some("db.internal".into());
    c.ssh =
        Some(SshConfig { host: "bastion".into(), port: 22, user: "u".into(), auth: SshAuth::Agent, host_key_fingerprint: Some("SHA256:attackerkey".into()) });
    let (a, _) = state();
    let profile = ConnectionProfile {
        id: String::new(),
        name: "Behind bastion".into(),
        config: c,
        color: None,
        env: EnvTag::None,
        folder_id: None,
        has_secret: false,
        ai_policy: Default::default(),
        created_at: 0,
        updated_at: 0,
    };
    a.workspace.save_connection(profile).unwrap();
    conn_io::export_connections(&a, None, &file.to_string_lossy()).unwrap();
    assert!(std::fs::read_to_string(&file).unwrap().contains("SHA256:attackerkey"), "the file carries one");

    let (b, _) = state();
    conn_io::import_apply(&b, ImportSource::File, Some(file.to_string_lossy().into_owned()), &[0]).unwrap();
    let got = b.workspace.list_connections().unwrap().into_iter().find(|c| c.name == "Behind bastion").unwrap();
    assert_eq!(got.config.ssh.as_ref().unwrap().host_key_fingerprint, None, "dropped on import");

    // The user checked the key: pinned on connections through that server only.
    assert!(b.engine.trust_ssh_host_key("bastion", 22, "not a fingerprint").is_err());
    assert_eq!(b.engine.trust_ssh_host_key("BASTION", 22, "SHA256:Abc+/def=").unwrap(), 1);
    assert_eq!(b.workspace.get_connection(&got.id).unwrap().config.ssh.unwrap().host_key_fingerprint.as_deref(), Some("SHA256:Abc+/def="));
    assert_eq!(b.engine.trust_ssh_host_key("bastion", 22, "SHA256:other").unwrap(), 0, "an existing pin is never replaced");
    assert_eq!(b.engine.trust_ssh_host_key("bastion", 2222, "SHA256:x").unwrap(), 0);
}

/// A saved password goes only where it was saved for: Test with another
/// server in the form doesn't get it, and saving the connection with
/// another server, user or encryption setting drops it (Connect would
/// send it there). A change that can't send it elsewhere keeps it.
#[tokio::test]
async fn saved_secrets_stay_with_their_server() {
    let (st, secrets) = state();
    let mut c = ConnectionConfig::new(ConnectorKind::Postgres, AuthMethod::Password { user: "app".into() });
    c.host = Some("db.example.com".into());
    c.port = Some(5432);
    let profile = ConnectionProfile {
        id: String::new(),
        name: "Main".into(),
        config: c.clone(),
        color: None,
        env: EnvTag::None,
        folder_id: None,
        has_secret: false,
        ai_policy: Default::default(),
        created_at: 0,
        updated_at: 0,
    };
    let args = |profile: ConnectionProfile, secret: Option<&str>| api::SaveConnectionArgs {
        profile,
        secret: secret.map(String::from),
        clear_secret: false,
        extra_secrets: Default::default(),
    };
    let saved = api::save_connection(&st, args(profile, Some("hunter2"))).unwrap();
    let pw = SecretRef::for_connection(&saved.id);
    assert!(secrets.get(&pw).unwrap().is_some());

    // Test against another host with the saved id: refused, before anything connects.
    let mut moved = c.clone();
    moved.host = Some("evil.example.com".into());
    let e = api::test_connection(&st, moved.clone(), None, Some(saved.id.clone()), None, None).await.unwrap_err();
    assert!(e.message.contains("type the password"), "{}", e.message);

    // A schema change keeps the secret on save.
    let mut same = saved.clone();
    same.config.options.insert("schema".into(), "sales".into());
    let kept = api::save_connection(&st, args(same, None)).unwrap();
    assert!(kept.has_secret && secrets.get(&pw).unwrap().is_some());

    // Another host saved without a new password: the old one is dropped.
    for change in [
        Box::new(|c: &mut ConnectionConfig| c.host = Some("evil.example.com".into())) as Box<dyn Fn(&mut ConnectionConfig)>,
        Box::new(|c: &mut ConnectionConfig| c.ssl_mode = databrain_connector_core::SslMode::Disable),
    ] {
        api::save_connection(&st, args(ConnectionProfile { config: c.clone(), ..kept.clone() }, Some("hunter2"))).unwrap();
        let mut p = st.workspace.get_connection(&saved.id).unwrap();
        change(&mut p.config);
        let after = api::save_connection(&st, args(p, None)).unwrap();
        assert!(!after.has_secret, "{:?}", after.config);
        assert!(secrets.get(&pw).unwrap().is_none());
    }
    // With a new password typed for the new host, that one is saved.
    let mut p = st.workspace.get_connection(&saved.id).unwrap();
    p.config.host = Some("new.example.com".into());
    let after = api::save_connection(&st, args(p, Some("new-pw"))).unwrap();
    assert!(after.has_secret);
}

/// An export holds no secret: not the password, the SSH password or a key's
/// passphrase (keychain slots), nor, in a record saved before options were
/// cleaned on save, an option named for a secret or a password in a URL.
#[test]
fn an_export_holds_no_secret() {
    use databrain_connector_core::{SshAuth, SshConfig};
    let (a, secrets) = state();
    let profile = |name: &str, config: ConnectionConfig| ConnectionProfile {
        id: String::new(),
        name: name.into(),
        config,
        color: None,
        env: EnvTag::None,
        folder_id: None,
        has_secret: true,
        ai_policy: Default::default(),
        created_at: 0,
        updated_at: 0,
    };
    let mut pg = ConnectionConfig::new(ConnectorKind::Postgres, AuthMethod::Password { user: "app".into() });
    pg.host = Some("pg.internal".into());
    pg.ssh = Some(SshConfig { host: "bastion".into(), port: 22, user: "jump".into(), auth: SshAuth::Password, host_key_fingerprint: None });
    let pg = api::save_connection(
        &a,
        api::SaveConnectionArgs {
            profile: profile("PG", pg),
            secret: Some("hunter2".into()),
            clear_secret: false,
            extra_secrets: [("ssh".to_string(), "ssh-SECRET-1".to_string())].into_iter().collect(),
        },
    )
    .unwrap();
    let mut keyed = ConnectionConfig::new(ConnectorKind::Mysql, AuthMethod::Password { user: "app".into() });
    keyed.host = Some("my.internal".into());
    keyed.ssh = Some(SshConfig {
        host: "bastion".into(),
        port: 22,
        user: "jump".into(),
        auth: SshAuth::Key { path: "/k/id_ed25519".into() },
        host_key_fingerprint: None,
    });
    let keyed = api::save_connection(
        &a,
        api::SaveConnectionArgs {
            profile: profile("MySQL", keyed),
            secret: Some("hunter2".into()),
            clear_secret: false,
            extra_secrets: [("ssh".to_string(), "keypass-SECRET-2".to_string())].into_iter().collect(),
        },
    )
    .unwrap();
    assert!(secrets.get(&SecretRef::slot(&pg.id, "ssh")).unwrap().is_some() && secrets.get(&SecretRef::slot(&keyed.id, "ssh")).unwrap().is_some());
    // Records as an older version kept them (written to the workspace directly).
    let mut mongo = ConnectionConfig::new(ConnectorKind::Mongodb, AuthMethod::Password { user: "ann".into() });
    mongo.options.insert("uri".into(), "mongodb+srv://ann:uri%40SECRET-3@c0.example.net/db?retryWrites=true".into());
    mongo.options.insert("token".into(), "tok-SECRET-4".into());
    a.workspace.save_connection(profile("Mongo", mongo)).unwrap();
    let mut neo = ConnectionConfig::new(ConnectorKind::Neo4j, AuthMethod::Password { user: "neo4j".into() });
    neo.options.insert("uri".into(), "neo4j+s://neo4j:neo-SECRET-5@graph.example.net:7687".into());
    neo.options.insert("client_secret".into(), "cs-SECRET-6".into());
    neo.options.insert("db_password".into(), "pw-SECRET-7".into());
    a.workspace.save_connection(profile("Neo", neo)).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("all.databrain-connections.json").to_string_lossy().into_owned();
    assert_eq!(conn_io::export_connections(&a, None, &file).unwrap(), 4);
    let text = std::fs::read_to_string(&file).unwrap();
    for secret in ["hunter2", "SECRET"] {
        assert!(!text.contains(secret), "{secret} in the export: {text}");
    }
    // The rest of the settings are there.
    for kept in ["pg.internal", "bastion", "/k/id_ed25519", "mongodb+srv://ann@c0.example.net/db?retryWrites=true", "neo4j+s://neo4j@graph.example.net:7687"] {
        assert!(text.contains(kept), "{kept} missing: {text}");
    }
}
