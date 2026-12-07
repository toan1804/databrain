//! Scheduled jobs while DataBrain is closed (off by default).
//!
//! By default schedules run while the app is open, as before. With the
//! `background_jobs` setting on, the OS starts `databrain-jobs tick` every
//! minute (a launchd agent on macOS, a systemd user timer on Linux, a Task
//! Scheduler task on Windows): it runs the jobs that are due and exits.
//! A job runs in one process at a time (a lease in the workspace), so the
//! app and the runner never run the same job twice. Failures of background
//! runs show a desktop notification.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use databrain_auth::SwitchableStore;
use databrain_query_engine::{EngineError, EventSink, JobEvent, Result};
use databrain_workspace::Workspace;
use serde::{Deserialize, Serialize};

use crate::api::{self, AppState};

/// Setting: run scheduled jobs when the app is closed (default false).
pub const BACKGROUND_SETTING: &str = "background_jobs";
/// Setting written by the runner after each pass (ms), shown in Settings.
pub const LAST_TICK_SETTING: &str = "background_jobs_last_tick";

const LABEL: &str = "dev.databrain.jobs";
const WINDOWS_TASK: &str = "DataBrain scheduled jobs";

/// The app's data folder (same as the desktop app's; `DATABRAIN_DATA_DIR` overrides).
pub fn data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("DATABRAIN_DATA_DIR") {
        return d.into();
    }
    if let Some(ws) = std::env::var_os("DATABRAIN_WORKSPACE")
        && let Some(p) = Path::new(&ws).parent()
    {
        return p.to_path_buf();
    }
    dirs::data_dir().unwrap_or_else(|| ".".into()).join("dev.databrain.app")
}

struct Quiet;
impl EventSink for Quiet {
    fn emit(&self, _: JobEvent) {}
}

/// No window: events go nowhere; links can't be opened.
struct NoUi;
impl crate::ai_api::UiBridge for NoUi {
    fn emit(&self, _: &str, _: serde_json::Value) {}
    fn open_url(&self, _: &str) -> std::result::Result<(), String> {
        Err("no window to open links (background runner)".into())
    }
}

/// The app's state without a window, as `kind` (`cli`): same workspace,
/// passwords, DuckDB extensions and Oracle driver as the desktop app.
pub fn headless_state(dir: &Path) -> Result<AppState> {
    let workspace = Arc::new(
        Workspace::open(dir.join("workspace.db")).map_err(|e| EngineError::new("internal", format!("cannot open the workspace in {}: {e}", dir.display())))?,
    );
    let store = Arc::new(SwitchableStore::new(api::saved_store_kind(&workspace), dir));
    let mut state = AppState::new(workspace, store.clone(), Arc::new(Quiet), Arc::new(NoUi));
    state.jobs = Arc::new(crate::jobs::JobsState::new("cli"));
    state.set_credential_store(store, dir.to_path_buf());
    state.set_snapshot_dir(dir.join("outputs"));
    api::setup_drivers(&state.engine, &state.workspace, dir, api::OracleClientSetting::AtStart);
    api::setup_oracle_agent(&state);
    Ok(state)
}

pub fn enabled(ws: &Workspace) -> bool {
    ws.get_setting(BACKGROUND_SETTING).ok().flatten().and_then(|v| v.as_bool()).unwrap_or(false)
}

/// The runner next to this executable (`databrain-jobs`, `.exe` on Windows).
pub fn runner_path() -> Result<PathBuf> {
    let exe = std::env::current_exe().map_err(|e| EngineError::new("internal", e.to_string()))?;
    let p = exe.parent().map(|d| d.join(if cfg!(windows) { "databrain-jobs.exe" } else { "databrain-jobs" })).unwrap_or_default();
    if !p.is_file() {
        return Err(EngineError::new("not_found", format!("The background runner is missing next to the app ({}). Reinstall DataBrain.", p.display())));
    }
    Ok(p)
}

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[ts(export)]
pub struct BackgroundStatus {
    pub enabled: bool,
    /// The OS entry that starts the runner is in place.
    pub installed: bool,
    /// launchd agent / systemd user timer / Task Scheduler task.
    pub mechanism: String,
    /// Where the OS entry is (file or task name).
    pub location: String,
    /// Last pass of the runner (ms), if any.
    #[ts(as = "Option<f64>")]
    pub last_tick: Option<i64>,
    pub log_file: String,
}

fn log_file(dir: &Path) -> PathBuf {
    dir.join("logs").join("databrain-jobs.log")
}

fn home() -> Result<PathBuf> {
    dirs::home_dir().ok_or_else(|| EngineError::new("internal", "no home folder"))
}

fn run(cmd: &str, args: &[&str]) -> Result<String> {
    let out = std::process::Command::new(cmd).args(args).output().map_err(|e| EngineError::new("internal", format!("{cmd}: {e}")))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(EngineError::new("internal", format!("{cmd} {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim())))
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// launchd agent: runs `databrain-jobs tick` every minute while the user is logged in.
pub fn launchd_plist(runner: &Path, log: &Path) -> String {
    let (r, l) = (xml_escape(&runner.to_string_lossy()), xml_escape(&log.to_string_lossy()));
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array><string>{r}</string><string>tick</string></array>
  <key>StartInterval</key><integer>60</integer>
  <key>RunAtLoad</key><true/>
  <key>ProcessType</key><string>Background</string>
  <key>StandardOutPath</key><string>{l}</string>
  <key>StandardErrorPath</key><string>{l}</string>
</dict>
</plist>
"#
    )
}

/// systemd user units: a oneshot service and a timer every minute.
pub fn systemd_units(runner: &Path) -> (String, String) {
    let r = runner.to_string_lossy().replace('"', "\\\"");
    (
        format!("[Unit]\nDescription=DataBrain scheduled jobs\n\n[Service]\nType=oneshot\nExecStart=\"{r}\" tick\n"),
        "[Unit]\nDescription=Run DataBrain scheduled jobs every minute\n\n[Timer]\nOnBootSec=1min\nOnUnitActiveSec=1min\nAccuracySec=10s\nUnit=databrain-jobs.service\n\n[Install]\nWantedBy=timers.target\n".to_string(),
    )
}

fn entry_location() -> Result<(String, PathBuf)> {
    if cfg!(target_os = "macos") {
        Ok(("launchd agent".into(), home()?.join("Library/LaunchAgents").join(format!("{LABEL}.plist"))))
    } else if cfg!(windows) {
        Ok(("Task Scheduler task".into(), PathBuf::from(WINDOWS_TASK)))
    } else {
        Ok(("systemd user timer".into(), dirs::config_dir().unwrap_or(home()?.join(".config")).join("systemd/user/databrain-jobs.timer")))
    }
}

fn installed() -> bool {
    match entry_location() {
        Ok((_, p)) if cfg!(windows) => run("schtasks", &["/Query", "/TN", &p.to_string_lossy()]).is_ok(),
        Ok((_, p)) => p.is_file(),
        Err(_) => false,
    }
}

pub fn status(state: &AppState, dir: &Path) -> Result<BackgroundStatus> {
    let (mechanism, loc) = entry_location()?;
    Ok(BackgroundStatus {
        enabled: enabled(&state.workspace),
        installed: installed(),
        mechanism,
        location: loc.to_string_lossy().into_owned(),
        last_tick: state.workspace.get_setting(LAST_TICK_SETTING).ok().flatten().and_then(|v| v.as_i64()),
        log_file: log_file(dir).to_string_lossy().into_owned(),
    })
}

/// Turn the background runner on (install the OS entry) or off (remove it).
pub fn set_enabled(state: &AppState, dir: &Path, on: bool) -> Result<BackgroundStatus> {
    let (_, loc) = entry_location()?;
    if on {
        let runner = runner_path()?;
        let log = log_file(dir);
        if let Some(p) = log.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        if cfg!(target_os = "macos") {
            if let Some(p) = loc.parent() {
                std::fs::create_dir_all(p).map_err(|e| EngineError::new("io", e.to_string()))?;
            }
            std::fs::write(&loc, launchd_plist(&runner, &log)).map_err(|e| EngineError::new("io", e.to_string()))?;
            let uid = run("id", &["-u"])?.trim().to_string();
            // Reload when it was loaded already (a new app path).
            let _ = run("launchctl", &["bootout", &format!("gui/{uid}/{LABEL}")]);
            run("launchctl", &["bootstrap", &format!("gui/{uid}"), &loc.to_string_lossy()])?;
            // The runner's notifications are DataBrain's: ask for them now,
            // while the user is here to answer.
            #[cfg(target_os = "macos")]
            crate::notify_mac::ask_ahead();
        } else if cfg!(windows) {
            let tr = format!("\"{}\" tick", runner.display());
            run("schtasks", &["/Create", "/F", "/SC", "MINUTE", "/MO", "1", "/TN", WINDOWS_TASK, "/TR", &tr])?;
        } else {
            let dirp = loc.parent().map(Path::to_path_buf).unwrap_or_default();
            std::fs::create_dir_all(&dirp).map_err(|e| EngineError::new("io", e.to_string()))?;
            let (service, timer) = systemd_units(&runner);
            std::fs::write(dirp.join("databrain-jobs.service"), service).map_err(|e| EngineError::new("io", e.to_string()))?;
            std::fs::write(&loc, timer).map_err(|e| EngineError::new("io", e.to_string()))?;
            run("systemctl", &["--user", "daemon-reload"])?;
            run("systemctl", &["--user", "enable", "--now", "databrain-jobs.timer"])?;
        }
    } else if cfg!(target_os = "macos") {
        if let Ok(uid) = run("id", &["-u"]) {
            let _ = run("launchctl", &["bootout", &format!("gui/{}/{LABEL}", uid.trim())]);
        }
        let _ = std::fs::remove_file(&loc);
    } else if cfg!(windows) {
        let _ = run("schtasks", &["/Delete", "/F", "/TN", WINDOWS_TASK]);
    } else {
        let _ = run("systemctl", &["--user", "disable", "--now", "databrain-jobs.timer"]);
        let _ = std::fs::remove_file(&loc);
        if let Some(p) = loc.parent() {
            let _ = std::fs::remove_file(p.join("databrain-jobs.service"));
        }
        let _ = run("systemctl", &["--user", "daemon-reload"]);
    }
    state.workspace.set_setting(BACKGROUND_SETTING, &serde_json::json!(on))?;
    status(state, dir)
}

/// A job run a notification is about: a click on it opens the run (macOS).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
pub struct JobRunRef {
    pub job_id: String,
    #[ts(type = "number")]
    pub run_id: i64,
}

/// How long the background runner waits for the user's answer when macOS
/// first asks whether DataBrain may send notifications.
pub const RUNNER_ASK_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

/// A desktop notification of a failure (best effort; nothing when the OS has no way).
pub fn notify(title: &str, body: &str, run: Option<&JobRunRef>) {
    notify_as(title, body, true, run, RUNNER_ASK_WAIT)
}

/// A desktop notification; `failed` picks the icon where the OS shows one
/// (Windows). On macOS it is DataBrain's, and a click on it opens `run` in
/// the app; the first one asks whether DataBrain may send them and waits up
/// to `ask_wait` for the answer. Blocks for a while on Windows (the
/// balloon's lifetime).
pub fn notify_as(title: &str, body: &str, failed: bool, run: Option<&JobRunRef>, ask_wait: std::time::Duration) {
    #[cfg(target_os = "macos")]
    match crate::notify_mac::post(title, body, run, ask_wait) {
        crate::notify_mac::Posted::Shown | crate::notify_mac::Posted::Refused => return,
        // Not posted as DataBrain (a development build, a binary macOS
        // doesn't take for the app, no answer to the prompt yet, an error):
        // Script Editor's, as before.
        crate::notify_mac::Posted::Unavailable => {}
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (run, ask_wait);
    let mut cmd = if cfg!(target_os = "macos") {
        mac_notify(title, body)
    } else if cfg!(windows) {
        windows_notify(title, body, failed)
    } else {
        linux_notify(title, body)
    };
    let _ = cmd.output();
}

// The title and body are never written into script text: they come from
// a database's error message, and a quote the script's own quoting misses
// (PowerShell also ends a '…' string at ‘ ’ ‚ ‛) would run what follows.
// They go as arguments (osascript's `argv`, notify-send's after `--`) or
// environment variables (PowerShell), which no shell parses.

const TITLE_VAR: &str = "DATABRAIN_NOTIFY_TITLE";
const BODY_VAR: &str = "DATABRAIN_NOTIFY_BODY";

fn mac_notify(title: &str, body: &str) -> std::process::Command {
    let mut c = std::process::Command::new("osascript");
    c.args(["-e", "on run argv", "-e", "display notification (item 2 of argv) with title (item 1 of argv)", "-e", "end run", title, body]);
    c
}

fn windows_notify(title: &str, body: &str, failed: bool) -> std::process::Command {
    let icon = if failed { "Error" } else { "Info" };
    let ps = format!(
        "Add-Type -AssemblyName System.Windows.Forms; $n = New-Object System.Windows.Forms.NotifyIcon; $n.Icon = [System.Drawing.SystemIcons]::Information; $n.Visible = $true; $n.ShowBalloonTip(10000, $env:{TITLE_VAR}, $env:{BODY_VAR}, '{icon}'); Start-Sleep -Seconds 10; $n.Dispose()"
    );
    let mut c = std::process::Command::new("powershell");
    c.args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps]).env(TITLE_VAR, title).env(BODY_VAR, body);
    c
}

fn linux_notify(title: &str, body: &str) -> std::process::Command {
    let mut c = std::process::Command::new("notify-send");
    // `--`: a title or body starting with `-` isn't an option.
    c.args(["--app-name=DataBrain", "--", title, body]);
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A title or body with quotes of any kind (an error message from a
    /// database) is never part of the script text: it can't end a string
    /// and run a command. Allowed: the text reaches the notification whole.
    #[test]
    fn notification_text_never_becomes_script() {
        let evil = "disk full\u{2019}; Remove-Item -Recurse C:\\; \u{2019}' \"; do shell script \"rm -rf ~\" --\"";
        let args = |c: &std::process::Command| c.get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>();
        let env = |c: &std::process::Command, k: &str| c.get_envs().find(|(n, _)| *n == k).and_then(|(_, v)| v).map(|v| v.to_string_lossy().into_owned());

        let w = windows_notify("Job \u{2018}x\u{2019} failed", evil, true);
        let script = args(&w).join(" ");
        assert!(!script.contains("disk full") && !script.contains("Remove-Item") && !script.contains("Job"), "{script}");
        assert!(script.contains("$env:DATABRAIN_NOTIFY_TITLE") && script.contains("'Error'"), "{script}");
        assert_eq!(env(&w, TITLE_VAR).as_deref(), Some("Job \u{2018}x\u{2019} failed"));
        assert_eq!(env(&w, BODY_VAR).as_deref(), Some(evil));
        assert!(args(&windows_notify("t", "b", false)).join(" ").contains("'Info'"));

        let m = args(&mac_notify("Job x failed", evil));
        // The script is the three -e lines; the text comes after them, as argv.
        assert!(m[..6].iter().all(|a| !a.contains("disk full")), "{m:?}");
        assert_eq!(&m[6..], ["Job x failed", evil]);

        let l = args(&linux_notify("-t", evil));
        assert_eq!(l, ["--app-name=DataBrain", "--", "-t", evil]);
    }

    #[test]
    fn os_entries_run_the_runner_every_minute() {
        let p = launchd_plist(Path::new("/Applications/DataBrain.app/Contents/MacOS/databrain-jobs"), Path::new("/tmp/a&b.log"));
        assert!(p.contains("<string>/Applications/DataBrain.app/Contents/MacOS/databrain-jobs</string><string>tick</string>"));
        assert!(p.contains("<integer>60</integer>") && p.contains("/tmp/a&amp;b.log"));
        let (s, t) = systemd_units(Path::new("/opt/Data Brain/databrain-jobs"));
        assert!(s.contains("ExecStart=\"/opt/Data Brain/databrain-jobs\" tick"));
        assert!(t.contains("OnUnitActiveSec=1min"));
    }
}
