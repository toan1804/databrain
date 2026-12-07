//! Mapping of driver errors to connector errors.

use databrain_connector_core::ConnectorError;
use databrain_connector_core::ErrorKind;

pub(crate) fn map_err(e: oracle::Error) -> ConnectorError {
    if let Some(db) = e.db_error() {
        let code = db.code();
        // ODPI-C's own errors (DPI-…) come as database errors too, with code 0.
        if code == 0 && db.message().starts_with("DPI-1047") {
            return client_missing(&e.to_string());
        }
        if code == 1013 {
            // ORA-01013: user requested cancel of current operation
            return ConnectorError::cancelled();
        }
        let kind = if matches!(code, 1017 | 12154 | 12514 | 12541 | 12545 | 12170 | 3113 | 3114 | 3135) { ErrorKind::Connection } else { ErrorKind::Query };
        let offset = db.offset();
        let mut ce = ConnectorError::new(kind, db.message().to_string());
        if code != 0 {
            ce = ce.with_code(format!("ORA-{code:05}"));
        }
        if offset > 0 {
            ce = ce.with_position(Some(offset + 1));
        }
        return ce;
    }
    ConnectorError::query(e.to_string())
}

/// ORA codes of errors that mean the server or the sign-in can't be reached
/// (the connection is told as failed, not the statement).
fn connection_code(code: usize) -> bool {
    matches!(code, 1017 | 12154 | 12505 | 12514 | 12541 | 12545 | 12170 | 3113 | 3114 | 3135 | 28000 | 28001 | 1012 | 28 | 1092 | 2396)
}

/// The thin driver's (`oracledb`) errors, as the other drivers tell them:
/// the ORA code and position of a database error, ORA-01013 as cancelled,
/// a lost connection or a refused listener as a connection error.
pub(crate) fn map_native(e: oracledb::Error) -> ConnectorError {
    use oracledb::ErrorKind as K;
    if let K::DbError(db) = e.kind() {
        let code = db.code();
        if code == 1013 {
            return ConnectorError::cancelled();
        }
        let kind = if connection_code(code) { ErrorKind::Connection } else { ErrorKind::Query };
        let mut ce = ConnectorError::new(kind, db.message().trim_end().to_string());
        if code != 0 {
            ce = ce.with_code(format!("ORA-{code:05}"));
        }
        if db.offset() > 0 {
            ce = ce.with_position(Some(db.offset() as u32 + 1));
        }
        return ce;
    }
    // The cause, when it says more (the OS error of a refused connection).
    let mut message = e.to_string();
    if let Some(cause) = std::error::Error::source(&e).map(|c| c.to_string())
        && !message.contains(&cause)
    {
        message = format!("{message}: {cause}");
    }
    let (kind, code) = match e.kind() {
        K::InvalidServiceName(..) => (ErrorKind::Connection, Some("ORA-12514".to_string())),
        K::InvalidSid(..) => (ErrorKind::Connection, Some("ORA-12505".to_string())),
        K::ListenerRefusedConnection(_, _, _, n) => (ErrorKind::Connection, Some(format!("ORA-{n:05}"))),
        K::DeadConnection
        | K::NotConnected
        | K::UnableToRecover
        | K::LockPoisoned
        | K::StreamOperation
        | K::TlsOperation
        | K::CallTimeoutExceeded
        | K::InvalidRedirect(_)
        | K::UnexpectedRefuse(_)
        | K::ServerVersionNotSupported
        | K::WalletUnreadable(_)
        | K::WalletPasswordMissingOrInvalid(..)
        | K::WalletPrivateKeyInvalid(_)
        | K::PemFileOperation => (ErrorKind::Connection, None),
        K::InvalidConnectString(..) | K::TnsAliasNotFound(..) | K::NoConfigDir | K::IfileCycleDetected(..) | K::InvalidDescriptorNode(..) => {
            (ErrorKind::Config, None)
        }
        _ => (ErrorKind::Query, None),
    };
    let message = match e.kind() {
        K::CallTimeoutExceeded => "The Oracle server didn't answer in time (no reply to the connect or sign-in)".to_string(),
        K::ServerVersionNotSupported => format!("{message} (the thin driver needs Oracle 12.1 or later; older servers need Instant Client)"),
        _ => message,
    };
    let ce = ConnectorError::new(kind, message);
    match code {
        Some(c) => ce.with_code(c),
        None => ce,
    }
}

/// Instant Client could not be loaded (`detail`: why). The code
/// `oracle_client_missing` lets the UI offer the one-click install.
pub(crate) fn client_missing(detail: &str) -> ConnectorError {
    ConnectorError::connection(format!(
        "Oracle Instant Client was not found (DPI-1047). Install it from the connection dialog (“Install Instant Client”), or set the connection's “Instant Client directory”.\n\n{detail}"
    ))
    .with_code("oracle_client_missing")
}

#[cfg(test)]
// The error's variants are how a test builds one (deprecated for matching on).
#[allow(deprecated)]
mod tests {
    use super::*;
    use oracle::DbError;

    fn dpi(message: &str) -> oracle::Error {
        oracle::Error::DpiError(DbError::new(0, 0, message, "dpiContext_createWithParams", "load library"))
    }

    /// ODPI-C's own errors come as database errors with code 0: a missing
    /// Instant Client is still told as one (the UI offers the install), and
    /// no other one gets a made-up ORA code.
    #[test]
    fn a_missing_client_is_told_as_one() {
        let e = map_err(dpi(
            "DPI-1047: Cannot locate a 64-bit Oracle Client library: \"dlopen(libclntsh.dylib, 0x0001): tried: 'libclntsh.dylib' (no such file)\"",
        ));
        assert_eq!(e.code.as_deref(), Some("oracle_client_missing"));
        assert_eq!(e.kind, ErrorKind::Connection);
        assert!(e.message.starts_with("Oracle Instant Client was not found") && e.message.contains("dlopen(libclntsh.dylib"), "{}", e.message);

        // An Oracle error that merely quotes the text is the database's.
        let e = map_err(oracle::Error::OciError(DbError::new(904, 7, "ORA-00904: \"DPI-1047\": invalid identifier", "dpiStmt_execute", "execute")));
        assert_eq!(e.code.as_deref(), Some("ORA-00904"));

        let e = map_err(dpi("DPI-1010: not connected"));
        assert_eq!(e.code, None, "not ORA-00000");
        assert_eq!(e.message, "DPI-1010: not connected");

        let e = map_err(oracle::Error::OciError(DbError::new(942, 14, "ORA-00942: table or view does not exist", "dpiStmt_execute", "execute")));
        assert_eq!((e.code.as_deref(), e.kind, e.position), (Some("ORA-00942"), ErrorKind::Query, Some(15)));
        let e = map_err(oracle::Error::OciError(DbError::new(1017, 0, "ORA-01017: invalid username/password", "dpiConn_create", "create")));
        assert_eq!((e.code.as_deref(), e.kind), (Some("ORA-01017"), ErrorKind::Connection));
        let e = map_err(oracle::Error::OciError(DbError::new(1013, 0, "ORA-01013: user requested cancel", "dpiStmt_execute", "execute")));
        assert_eq!(e.kind, ErrorKind::Cancelled);
    }
}
