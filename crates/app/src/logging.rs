//! Diagnostic log: `<app data>/logs/<process>.log.<date>` (one file a day,
//! the last [`KEPT_FILES`] kept), and stderr for the command-line tools.
//!
//! The level comes from `DATABRAIN_LOG` (`tracing` filter syntax, e.g.
//! `debug` or `databrain_query_engine=debug`); default `info`. Logs carry
//! what happened (connections, runs, jobs, AI tool decisions, errors), not
//! data: never query text, result values or secrets.

use std::path::Path;
use std::sync::OnceLock;

use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer, fmt};

/// Daily files kept per process.
pub const KEPT_FILES: usize = 7;

/// Keeps the file writer flushing until the process ends.
static GUARD: OnceLock<WorkerGuard> = OnceLock::new();

/// Folder of the log files under the app data folder.
pub fn dir(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("logs")
}

/// Drivers' log targets held at a level, whatever `DATABRAIN_LOG` says:
/// tokio-postgres logs each statement at debug (a password change sends a
/// password hash: `ALTER USER … PASSWORD 'SCRAM-SHA-256$…'`); tiberius logs
/// every row it reads at trace (result values, a `sys.sql_logins` hash).
/// A directive naming one of their modules (`tokio_postgres::query=debug`)
/// still turns it on, for someone debugging the driver on purpose.
/// mysql_async is built without its `tracing` feature (its statements'
/// spans), and russh logs no password or key at any level.
const HELD: [&str; 2] = ["tokio_postgres=info", "tiberius=debug"];

/// The filter for `DATABRAIN_LOG`'s value (`info` without one or with one
/// that doesn't parse), with [`HELD`]'s levels over it.
fn filter(spec: Option<&str>) -> EnvFilter {
    let base = spec.and_then(|s| EnvFilter::try_new(s).ok()).unwrap_or_else(|| EnvFilter::new("info"));
    HELD.iter().fold(base, |f, d| f.add_directive(d.parse().expect("a valid directive")))
}

/// Start logging for this process (`name`: `databrain`, `databrain-mcp`,
/// `databrain-jobs`). `data_dir`: write files there; `stderr`: also to
/// stderr (never stdout: the MCP server speaks its protocol there). Panics
/// are logged too. Calling it again does nothing.
pub fn init(name: &str, data_dir: Option<&Path>, stderr: bool) {
    let filter = || filter(std::env::var("DATABRAIN_LOG").ok().as_deref());
    let file = data_dir.and_then(|d| {
        std::fs::create_dir_all(dir(d)).ok()?;
        let appender = tracing_appender::rolling::Builder::new()
            .rotation(tracing_appender::rolling::Rotation::DAILY)
            .filename_prefix(name)
            .filename_suffix("log")
            .max_log_files(KEPT_FILES)
            .build(dir(d))
            .ok()?;
        let (writer, guard) = tracing_appender::non_blocking(appender);
        let _ = GUARD.set(guard);
        Some(fmt::layer().with_ansi(false).with_target(true).with_writer(writer).with_filter(filter()))
    });
    use std::io::IsTerminal;
    let color = std::io::stderr().is_terminal();
    let err = stderr.then(|| fmt::layer().with_target(false).with_ansi(color).with_writer(std::io::stderr).with_filter(filter()));
    if tracing_subscriber::registry().with(file).with(err).try_init().is_err() {
        return;
    }
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let msg = info.payload().downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| info.payload().downcast_ref::<String>().cloned()).unwrap_or_default();
        tracing::error!(target: "panic", at, "{msg}");
        default(info);
    }));
    tracing::info!(version = env!("CARGO_PKG_VERSION"), os = std::env::consts::OS, arch = std::env::consts::ARCH, "{name} started");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// What the log holds after the drivers' events, with `DATABRAIN_LOG` = `spec`.
    fn logged(spec: Option<&str>) -> String {
        let buf = Buf::default();
        let w = buf.clone();
        let sub = tracing_subscriber::registry().with(fmt::layer().with_ansi(false).with_writer(move || w.clone()).with_filter(filter(spec)));
        tracing::subscriber::with_default(sub, || {
            // As tokio-postgres logs a statement (through `log`, under its module's name).
            tracing::debug!(target: "tokio_postgres::query", "executing statement s0 with parameters: []");
            tracing::debug!(target: "tokio_postgres::simple_query", "executing simple query: ALTER USER u PASSWORD 'SCRAM-SHA-256$4096:salt$hash1'");
            tracing::debug!(target: "tokio_postgres::prepare", "preparing query s1: ALTER USER u PASSWORD 'SCRAM-SHA-256$4096:salt$hash2'");
            tracing::trace!(target: "tokio_postgres::connection", "poll_read: SCRAM-SHA-256$4096:salt$hash3");
            // As tiberius logs a row it reads.
            tracing::trace!(target: "tiberius::tds::stream::token", message = "Row([hash4])");
            tracing::debug!(target: "tiberius::tds::stream::token", "Changed database context to 'master'.");
            tracing::debug!(target: "databrain_query_engine::run", "run started");
            tracing::info!(target: "tokio_postgres::connection", "server notice");
        });
        String::from_utf8(buf.0.lock().unwrap().clone()).unwrap()
    }

    /// No `DATABRAIN_LOG`, `debug`, `trace`, or the drivers named at a
    /// lower level: statements (with a password hash) and rows stay out;
    /// the app's own debug lines come with `debug`.
    #[test]
    fn driver_statements_and_rows_stay_out_of_the_log() {
        for spec in
            [None, Some("debug"), Some("trace"), Some("tokio_postgres=debug,tiberius=trace"), Some("trace,tokio_postgres=trace"), Some("not a = filter")]
        {
            let log = logged(spec);
            for secret in ["hash1", "hash2", "hash3", "hash4", "executing statement"] {
                assert!(!log.contains(secret), "{spec:?}: {secret} in {log}");
            }
            assert!(log.contains("server notice"), "{spec:?}: info still logged: {log}");
        }
        let debug = logged(Some("debug"));
        assert!(debug.contains("run started") && debug.contains("Changed database context"), "{debug}");
        assert!(!logged(None).contains("run started"), "info by default");
    }

    /// Someone debugging tokio-postgres on purpose names its module.
    #[test]
    fn a_drivers_module_named_on_purpose_is_logged() {
        let log = logged(Some("tokio_postgres::simple_query=debug"));
        assert!(log.contains("hash1") && !log.contains("hash2"), "{log}");
    }
}
