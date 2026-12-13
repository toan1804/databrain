//! "Copy diagnostics" (Settings → Updates and logs): what a bug report
//! needs, as text the user reads before copying it. The version, system and
//! build, the kinds of saved connections (not their names or hosts), a few
//! settings, and the recent warnings and errors from the diagnostic logs.
//!
//! The logs hold no query text, results or passwords ([`crate::logging`]);
//! each line still goes through [`redact_text`] (a server's error can quote
//! SQL), the home folder becomes `~`, and a long line is cut.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, SystemTime};

use databrain_connector_core::sql::redact_text;

/// Warnings and errors kept, the newest.
pub const RECENT_PROBLEMS: usize = 100;
/// Log files read: changed within this long.
const LOG_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
/// A log line longer than this is cut (characters).
const LINE_MAX: usize = 600;

/// What the report says about this app.
pub struct Facts {
    pub version: String,
    /// `macos aarch64`, with the OS version when it can be had.
    pub system: String,
    /// The DuckDB engine: bundled, the computer's (version), or not loaded.
    pub duckdb: String,
    /// The saved connections' database types, by name (`PostgreSQL`).
    pub connection_kinds: Vec<String>,
    pub background_jobs: bool,
    /// Where passwords are kept (`keychain`, `vault`).
    pub credential_store: String,
}

/// The report: facts, then the recent warnings and errors.
pub fn report(facts: &Facts, log_dir: &Path, home: Option<&Path>) -> String {
    let mut out = String::new();
    out.push_str(&format!("DataBrain {} on {}\n", facts.version, facts.system));
    out.push_str(&format!("DuckDB: {}\n", facts.duckdb));
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    for k in &facts.connection_kinds {
        *kinds.entry(k.as_str()).or_default() += 1;
    }
    let kinds = kinds.iter().map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join(", ");
    out.push_str(&format!("Connections: {}{}\n", facts.connection_kinds.len(), if kinds.is_empty() { String::new() } else { format!(" ({kinds})") }));
    out.push_str(&format!("Background jobs runner: {}\n", if facts.background_jobs { "on" } else { "off" }));
    out.push_str(&format!("Passwords: {}\n", facts.credential_store));
    let problems = recent_problems(log_dir, RECENT_PROBLEMS, SystemTime::now());
    out.push_str(&format!("\nRecent warnings and errors ({}, last 7 days, oldest first):\n", problems.len()));
    if problems.is_empty() {
        out.push_str("none\n");
    }
    for line in problems {
        out.push_str(&clean(&line, home));
        out.push('\n');
    }
    out
}

/// The last `limit` WARN and ERROR lines of the log files in `dir` changed
/// since `now - LOG_AGE`, in time order across the files (the app's, the
/// background runner's, the MCP server's).
fn recent_problems(dir: &Path, limit: usize, now: SystemTime) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    let mut lines: Vec<String> = Vec::new();
    for e in entries.flatten() {
        let path = e.path();
        let recent = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| now.duration_since(t).unwrap_or_default() <= LOG_AGE);
        if !recent || path.extension().is_none_or(|x| x != "log") {
            continue;
        }
        // A file being written may end inside a character: read it lossily.
        let Ok(bytes) = std::fs::read(&path) else { continue };
        let text = String::from_utf8_lossy(&bytes);
        let process = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.split('.').next()).unwrap_or("").to_string();
        lines.extend(text.lines().filter(|l| is_problem(l)).map(|l| with_process(l, &process)));
    }
    // Lines start with their RFC 3339 time: text order is time order.
    lines.sort();
    let skip = lines.len().saturating_sub(limit);
    lines.split_off(skip)
}

/// A `WARN` or `ERROR` line (`<time>  WARN target: message`).
fn is_problem(line: &str) -> bool {
    matches!(line.split_whitespace().nth(1), Some("WARN" | "ERROR"))
}

/// The line with the process that wrote it after its time.
fn with_process(line: &str, process: &str) -> String {
    match line.split_once(' ') {
        Some((time, rest)) if !process.is_empty() => format!("{time} [{process}] {}", rest.trim_start()),
        _ => line.to_string(),
    }
}

/// A log line as the report shows it: secrets redacted, the home folder
/// as `~`, cut at [`LINE_MAX`] characters.
fn clean(line: &str, home: Option<&Path>) -> String {
    let mut s = redact_text(line);
    if let Some(h) = home.and_then(|h| h.to_str()).filter(|h| h.len() > 1) {
        s = s.replace(h, "~");
    }
    if s.chars().count() > LINE_MAX {
        s = s.chars().take(LINE_MAX - 1).collect::<String>() + "…";
    }
    s
}

/// The OS and its version (`macOS 15.3`, `Ubuntu 24.04.1 LTS`), else its name.
pub fn system() -> String {
    let arch = std::env::consts::ARCH;
    let os = os_version().unwrap_or_else(|| std::env::consts::OS.to_string());
    format!("{os} {arch}")
}

fn os_version() -> Option<String> {
    if cfg!(target_os = "macos") {
        let out = std::process::Command::new("sw_vers").arg("-productVersion").output().ok()?;
        let v = String::from_utf8(out.stdout).ok()?;
        return Some(format!("macOS {}", v.trim()));
    }
    if cfg!(target_os = "linux") {
        let text = std::fs::read_to_string("/etc/os-release").ok()?;
        let name = text.lines().find_map(|l| l.strip_prefix("PRETTY_NAME="))?;
        return Some(name.trim_matches('"').to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(kinds: &[&str]) -> Facts {
        Facts {
            version: "1.2.3".into(),
            system: "macOS 15.3 aarch64".into(),
            duckdb: "bundled".into(),
            connection_kinds: kinds.iter().map(|k| k.to_string()).collect(),
            background_jobs: true,
            credential_store: "keychain".into(),
        }
    }

    /// The report: facts, connection kinds counted (no names), and the
    /// warnings and errors of every process's recent logs in time order,
    /// without info lines, secrets or the home folder.
    #[test]
    fn report_has_the_facts_and_recent_problems_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("databrain.2026-12-12.log"),
            "2026-12-12T10:00:00.000Z  INFO databrain_app::logging: databrain started\n\
             2026-12-12T10:00:02.000Z  WARN databrain_app::api: connect failed: password authentication failed for user \"ann\"\n\
             2026-12-12T10:00:05.000Z ERROR databrain_query_engine: run failed: syntax error at or near \"ALTER USER bob PASSWORD 'hunter2'\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("databrain-jobs.2026-12-12.log"),
            "2026-12-12T10:00:03.000Z  WARN databrain_app::jobs: step failed: reading /Users/ann/data/x.csv from postgres://ann:s3cret@db/x\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("notes.txt"), "2026-12-12T10:00:04.000Z  WARN not a log\n").unwrap();
        let r = report(&facts(&["PostgreSQL", "SQLite", "PostgreSQL"]), dir.path(), Some(Path::new("/Users/ann")));
        assert!(r.starts_with("DataBrain 1.2.3 on macOS 15.3 aarch64\nDuckDB: bundled\nConnections: 3 (PostgreSQL 2, SQLite 1)\n"), "{r}");
        assert!(r.contains("Background jobs runner: on\nPasswords: keychain\n"), "{r}");
        let problems: Vec<&str> = r.lines().skip_while(|l| !l.starts_with("Recent warnings")).skip(1).collect();
        assert_eq!(problems.len(), 3, "{r}");
        assert!(problems[0].starts_with("2026-12-12T10:00:02.000Z [databrain] WARN"), "{}", problems[0]);
        assert!(problems[1].starts_with("2026-12-12T10:00:03.000Z [databrain-jobs] WARN"), "{}", problems[1]);
        assert!(problems[2].contains("ERROR databrain_query_engine"), "{}", problems[2]);
        assert!(!r.contains("hunter2") && !r.contains("s3cret"), "{r}");
        assert!(!r.contains("/Users/ann") && r.contains("~/data/x.csv"), "{r}");
        assert!(!r.contains("databrain started") && !r.contains("not a log"), "{r}");
    }

    /// Only the newest lines, and only of files changed within a week;
    /// long lines are cut; no logs at all says so.
    #[test]
    fn recent_problems_are_the_newest_of_recent_files() {
        let dir = tempfile::tempdir().unwrap();
        let text: String = (0..150).map(|i| format!("2026-12-12T10:{:02}:{:02}.000Z  WARN t: n{i}\n", i / 60, i % 60)).collect();
        std::fs::write(dir.path().join("databrain.2026-12-12.log"), text).unwrap();
        let got = recent_problems(dir.path(), RECENT_PROBLEMS, SystemTime::now());
        assert_eq!(got.len(), RECENT_PROBLEMS);
        assert!(got[0].ends_with("t: n50") && got[99].ends_with("t: n149"), "{:?}", (&got[0], &got[99]));
        let later = SystemTime::now() + LOG_AGE + Duration::from_secs(60);
        assert!(recent_problems(dir.path(), RECENT_PROBLEMS, later).is_empty(), "a file older than a week is left out");
        let long = clean(&format!("2026-12-12T10:00:00.000Z  WARN t: {}", "é".repeat(2000)), None);
        assert_eq!(long.chars().count(), LINE_MAX);
        assert!(long.ends_with('…'));
        let empty = tempfile::tempdir().unwrap();
        assert!(report(&facts(&[]), empty.path(), None).contains("Connections: 0\n"));
        assert!(report(&facts(&[]), &empty.path().join("missing"), None).ends_with("(0, last 7 days, oldest first):\nnone\n"));
    }
}
