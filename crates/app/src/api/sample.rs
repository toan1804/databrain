//! The sample "shop" database, to try DataBrain without a server: a SQLite
//! file of customers, products, orders and order items (foreign keys, an
//! index, a view), written to the app data folder on first use and saved
//! as a connection.

use super::*;

/// `examples/data/shop.db`, made by `examples/data/generate.sh` (577 KB, about
/// 180 KB compressed in the download).
const SHOP_DB: &[u8] = include_bytes!("../../../../examples/data/shop.db");

/// The sample connection's name.
pub const SAMPLE_NAME: &str = "Sample shop";

/// Where the sample's file goes under the app data folder.
pub fn sample_path(data_dir: &Path) -> PathBuf {
    data_dir.join("samples").join("shop.db")
}

/// The sample connection: the one saved already for this file, else a new
/// one. The file is written when it is missing (the first time, or after
/// it was deleted); one that is there is kept with the user's changes.
pub fn add_sample_connection(state: &AppState, data_dir: &Path) -> Result<ConnectionProfile> {
    let file = sample_path(data_dir);
    write_sample(&file).map_err(|e| EngineError::new("io", format!("cannot write the sample database {}: {e}", file.display())))?;
    let path = file.to_string_lossy().into_owned();
    if let Some(p) =
        state.workspace.list_connections()?.into_iter().find(|c| c.config.kind == ConnectorKind::Sqlite && c.config.file_path.as_deref() == Some(path.as_str()))
    {
        return Ok(p);
    }
    let config = ConnectionConfig {
        kind: ConnectorKind::Sqlite,
        host: None,
        port: None,
        database: None,
        file_path: Some(path),
        auth: databrain_auth::AuthMethod::None,
        ssl_mode: Default::default(),
        read_only: false,
        options: Default::default(),
        ssh: None,
    };
    let profile = ConnectionProfile {
        id: String::new(),
        name: SAMPLE_NAME.into(),
        config,
        color: None,
        env: Default::default(),
        folder_id: None,
        has_secret: false,
        ai_policy: Default::default(),
        created_at: 0,
        updated_at: 0,
    };
    save_connection(state, SaveConnectionArgs { profile, secret: None, clear_secret: false, extra_secrets: Default::default() })
}

/// Write the sample to `file` unless it is there: to a temporary file
/// first, so a failed write never leaves half a database.
fn write_sample(file: &Path) -> std::io::Result<()> {
    if file.exists() {
        return Ok(());
    }
    let dir = file.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".shop.db.{}.tmp", std::process::id()));
    std::fs::write(&tmp, SHOP_DB)?;
    std::fs::rename(&tmp, file).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}
