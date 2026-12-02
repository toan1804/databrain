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
