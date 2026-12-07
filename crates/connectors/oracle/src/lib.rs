//! Oracle connector with three drivers:
//!
//! - **Thin** (default): Oracle's `oracledb` crate, in process (see
//!   [`native`]). No Oracle software needed.
//! - **Thin, go-ora helper** (`driver = thin_helper`, or any `driver_options`,
//!   or a server that requires native network encryption, which `oracledb`
//!   doesn't speak): a helper process using go-ora, downloaded on first use
//!   (see [`agent`]).
//! - **Instant Client** (`driver = instant_client`): the `oracle` crate over
//!   ODPI-C, for features go-ora lacks (e.g. OS authentication). Needs
//!   Oracle Instant Client; its API is synchronous, so calls run on
//!   blocking threads.
//!
//! Catalog queries are the same for both drivers.

pub mod agent;
pub mod client;
mod config;
mod ddl;
mod error;
mod exec;
mod native;
mod native_types;
mod schema;
mod session;
mod types;

use crate::config::open;
use async_trait::async_trait;
use databrain_auth::AuthMethodKind;
use databrain_auth::CredentialSource;
use databrain_connector_core::Capabilities;
use databrain_connector_core::ConnectionConfig;
use databrain_connector_core::Connector;
use databrain_connector_core::ConnectorInfo;
use databrain_connector_core::ConnectorKind;
use databrain_connector_core::FieldSpec;
use databrain_connector_core::Result;
use databrain_connector_core::Session;
use std::sync::Arc;

pub use config::uses_helper;
pub use config::uses_instant_client;
pub use session::OracleSession;

#[derive(Debug, Default)]
pub struct OracleConnector;

impl OracleConnector {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Connector for OracleConnector {
    fn info(&self) -> ConnectorInfo {
        ConnectorInfo {
            kind: ConnectorKind::Oracle,
            traits: ConnectorKind::Oracle.traits(),
            display_name: "Oracle",
            default_port: Some(1521),
            uses_file: false,
            auth_methods: vec![AuthMethodKind::Password],
            capabilities: Capabilities { ssh: true },
            fields: vec![
                FieldSpec::new("host", "Host").required().placeholder("localhost"),
                FieldSpec::new("port", "Port").placeholder("1521"),
                FieldSpec::new("service_name", "Service name").required().placeholder("FREEPDB1 / ORCLPDB1"),
                FieldSpec::new("connect_string", "Connect string").placeholder("(optional) TNS alias or full descriptor").help("Overrides host/port/service"),
                FieldSpec::new("driver", "Driver").help(
                    "Thin needs no Oracle software; servers that require native network encryption use its go-ora helper by themselves. Instant Client is for OS authentication and other thick-only features",
                ),
                FieldSpec::new("driver_options", "Driver options")
                    .placeholder("SSL=true; WALLET=/path/to/wallet; ENCRYPTION=REQUIRED")
                    .help("go-ora options separated by ';' (setting any uses the thin driver's go-ora helper)"),
                FieldSpec::new("client_lib_dir", "Instant Client directory").placeholder("/opt/oracle/instantclient_23_3"),
            ],
            note: Some("The thin driver (default) needs no Oracle software."),
        }
    }

    /// The thin driver's go-ora helper is downloaded on first use (5 MB):
    /// not part of the connect time limit. (A server found to require
    /// native network encryption on connect downloads it then.)
    async fn prepare(&self, cfg: &ConnectionConfig) -> Result<()> {
        if uses_helper(cfg) {
            agent::ensure().await?;
        }
        Ok(())
    }

    async fn connect(&self, cfg: &ConnectionConfig, creds: Arc<dyn CredentialSource>) -> Result<Box<dyn Session>> {
        Ok(Box::new(open(cfg, creds).await?))
    }

    async fn connect_changing_password(&self, cfg: &ConnectionConfig, creds: Arc<dyn CredentialSource>, new: &str) -> Result<()> {
        config::change_expired_password(cfg, creds, new).await
    }
}
