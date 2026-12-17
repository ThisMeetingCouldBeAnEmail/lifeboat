//! The desktop around Lifeboat: notifications and the scheduler that starts due backups.
//! Linux uses notify-send and a systemd user timer; Windows uses a toast message and a
//! Task Scheduler task. Both start `lifeboat run-due` every five minutes.

use crate::sandboxed;
use anyhow::{bail, Result};
use chrono::Local;
use lifeboat_engine::health::{self, HealthLevel};
use lifeboat_engine::model::*;
#[cfg(unix)]
use lifeboat_engine::store::is_root;
use lifeboat_engine::store::{self, JobState, Paths, Session};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

// Where `sudo dist/install.sh` puts Lifeboat, and where Lifeboat 3 kept its state.
pub const SYSTEM_EXE: &str = "/usr/local/bin/lifeboat";
pub const LEGACY_STATE: &str = "/var/lib/backupmgr/state.json";

// ------------------------------------------------------------------ notifications

/// Notifications close themselves after this many seconds.
#[cfg(unix)]
const NOTIFY_CLOSE_SECS: u32 = 30;

/// Windows: a toast message, sent through PowerShell under PowerShell's own app id
/// (an app needs a registered id to show toasts). The text goes in through environment
/// variables, so nothing in it can break the script.
#[cfg(windows)]
pub fn notify(summary: &str, body: &str, _critical: bool) {
    use std::os::windows::process::CommandExt;
    if sandboxed() {
        return;
    }
    let script = r#"
[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null
$x = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02)
$t = $x.GetElementsByTagName('text')
$t.Item(0).AppendChild($x.CreateTextNode($env:LB_TITLE)) | Out-Null
$t.Item(1).AppendChild($x.CreateTextNode($env:LB_BODY)) | Out-Null
$id = '{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe'
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($id).Show([Windows.UI.Notifications.ToastNotification]::new($x))
"#;
    let _ = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("LB_TITLE", format!("Lifeboat: {summary}"))
        .env("LB_BODY", body)
        .creation_flags(0x0800_0000)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Shows a desktop notification. Runs as root have no desktop, so they stay quiet.
#[cfg(not(windows))]
pub fn notify(summary: &str, body: &str, critical: bool) {
    if is_root() || sandboxed() {
        return; // root has no desktop session; the user's scheduler reports administrator jobs
    }
    let expire = format!("--expire-time={}", NOTIFY_CLOSE_SECS * 1000);
    let out = Command::new("notify-send")
        .args(["--app-name=Lifeboat", "--icon=rounded-backupmgr-app", "--print-id", &expire])
        .arg(if critical { "--urgency=critical" } else { "--urgency=normal" })
        .args([summary, body])
        .stderr(Stdio::null())
        .output();
    // Plasma (and others) keep critical notifications until closed and ignore --expire-time,
    // so close it by id. A transient systemd timer does it: this process (often the scheduler's
    // oneshot unit) is gone by then, and its leftover children would be killed with it.
    let id = out.ok().and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u32>().ok());
    if let Some(id) = id {
        let _ = Command::new("systemd-run")
            .args(["--user", "--quiet", "--collect", &format!("--on-active={NOTIFY_CLOSE_SECS}s"), "--timer-property=AccuracySec=1s"])
            .args(["gdbus", "call", "--session", "--dest", "org.freedesktop.Notifications"])
            .args(["--object-path", "/org/freedesktop/Notifications", "--method", "org.freedesktop.Notifications.CloseNotification"])
            .arg(id.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Tells the user how a run ended, if their settings want to hear about it.
pub fn notify_session(cfg: &Config, s: &Session) {
    let failed = s.status == store::ST_FAILED;
    if (failed || s.status == store::ST_WARNING) && cfg.settings.notify_failures {
        notify(&format!("{}: {} {}", s.job_name, s.kind, s.status.to_lowercase()), &s.message, failed);
    } else if s.status == store::ST_SUCCESS && cfg.settings.notify_success && s.trigger == "schedule" {
        notify(&format!("{}: backup finished", s.job_name), &s.message, false);
    }
}

/// All jobs this user can see: their own plus the administrator jobs.
pub fn all_jobs() -> Vec<(Job, JobState, Settings)> {
    let mut out = Vec::new();
    for p in [Paths::user(), Paths::system()] {
        let cfg = store::load_config(&p).unwrap_or_default();
        let st = store::load_state(&p).unwrap_or_default();
        for j in cfg.jobs {
            let s = st.jobs.get(&j.id).cloned().unwrap_or_default();
            out.push((j, s, cfg.settings.clone()));
        }
    }
    out
}

/// Everything `lifeboat metrics` reports, read fresh from the files each time.
pub fn metric_facts() -> (Vec<lifeboat_engine::metrics::JobFacts>, Vec<Destination>) {
    let (mut jobs, mut places) = (Vec::new(), Vec::new());
    for p in [Paths::user(), Paths::system()] {
        let cfg = store::load_config(&p).unwrap_or_default();
        let st = store::load_state(&p).unwrap_or_default();
        for j in cfg.jobs {
            let state = st.jobs.get(&j.id).cloned().unwrap_or_default();
            let last = (!state.last_session.is_empty()).then(|| store::load_session(&p, &state.last_session).ok()).flatten();
            let running = lifeboat_engine::runner::job_running(&p, &j.id);
            jobs.push(lifeboat_engine::metrics::JobFacts { job: j, state, settings: cfg.settings.clone(), last, running });
        }
        places.extend(cfg.destinations);
    }
    (jobs, places)
}

/// Notifies about new health problems (missed runs, failed administrator jobs), once each.
pub fn notify_health() {
    let p = Paths::user();
    let cfg = store::load_config(&p).unwrap_or_default();
    let now = Local::now();
    if !cfg.settings.notify_failures || cfg.settings.paused(now).is_some() {
        return;
    }
    let file = p.data_dir.join("notified.json");
    let mut seen: BTreeMap<String, String> = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let mut changed = false;
    for (j, s, set) in all_jobs() {
        let h = health::evaluate_with(&j, &s, &set, now);
        let bad: Vec<&str> = h.issues.iter().filter(|i| i.level >= HealthLevel::Warning).map(|i| i.text.as_str()).collect();
        let key = bad.join("|");
        if seen.get(&j.id).map(|k| k != &key).unwrap_or(!key.is_empty()) {
            if !key.is_empty() {
                notify(&format!("Backup \"{}\" needs attention", j.name), &bad.join("\n"), h.level == HealthLevel::Critical);
            }
            seen.insert(j.id.clone(), key);
            changed = true;
        }
    }
    if changed {
        let _ = store::write_atomic(&file, &serde_json::to_vec(&seen).unwrap_or_default(), 0o600);
    }
}

// ------------------------------------------------------------------ scheduler units

/// Where systemd looks for the user's own timers.
fn user_unit_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config")).join("systemd/user")
}

/// The Task Scheduler task that does on Windows what the systemd timer does on Linux.
const WIN_TASK: &str = "Lifeboat\\Scheduler";

/// True when something starts `lifeboat run-due` regularly: without it, nothing runs by itself.
pub fn scheduler_installed() -> bool {
    // a demo has no scheduler of its own; don't report the real one as a problem either
    if cfg!(windows) {
        return sandboxed() || quiet("schtasks", &["/Query", "/TN", WIN_TASK]);
    }
    sandboxed() || Command::new("systemctl").args(["--user", "is-enabled", "--quiet", "lifeboat-scheduler.timer"]).status().map(|s| s.success()).unwrap_or(false)
}

/// True when the administrator jobs have their own timer.
pub fn system_scheduler_installed() -> bool {
    Path::new("/etc/systemd/system/lifeboat-system.timer").exists()
}

/// Runs a command without showing anything and says whether it worked.
fn quiet(cmd: &str, args: &[&str]) -> bool {
    let mut c = Command::new(cmd);
    c.args(args).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
    c.status().is_ok_and(|s| s.success())
}

/// True while Lifeboat 3's service still runs; two schedulers would race each other.
pub fn legacy_service_active() -> bool {
    cfg!(unix) && Command::new("systemctl").args(["is-active", "--quiet", "backupmgr.service"]).status().map(|s| s.success()).unwrap_or(false)
}

/// Adds (or removes) what runs due jobs every few minutes: a systemd user timer on
/// Linux, a Task Scheduler task on Windows.
pub fn install_scheduler(remove: bool) -> Result<String> {
    if sandboxed() {
        bail!("This is a demo setup (LIFEBOAT_CONFIG_DIR is set), so the scheduler stays as it is");
    }
    if cfg!(windows) {
        return windows_scheduler(remove);
    }
    let dir = user_unit_dir();
    let sc = |args: &[&str]| Command::new("systemctl").arg("--user").args(args).status();
    if remove {
        let _ = sc(&["disable", "--now", "lifeboat-scheduler.timer"]);
        let _ = std::fs::remove_file(dir.join("lifeboat-scheduler.timer"));
        let _ = std::fs::remove_file(dir.join("lifeboat-scheduler.service"));
        let _ = sc(&["daemon-reload"]);
        return Ok("Scheduler off".into());
    }
    std::fs::create_dir_all(&dir)?;
    let exe = std::env::current_exe()?;
    std::fs::write(
        dir.join("lifeboat-scheduler.service"),
        format!(
            "[Unit]\nDescription=Lifeboat: run scheduled backups\n\n[Service]\nType=oneshot\nExecStart={} run-due\nNice=10\nIOSchedulingClass=idle\n",
            exe.display()
        ),
    )?;
    std::fs::write(
        dir.join("lifeboat-scheduler.timer"),
        "[Unit]\nDescription=Lifeboat backup scheduler\n\n[Timer]\nOnStartupSec=2min\nOnCalendar=*:0/5\nAccuracySec=30s\n\n[Install]\nWantedBy=timers.target\n",
    )?;
    sc(&["daemon-reload"])?;
    if !sc(&["enable", "--now", "lifeboat-scheduler.timer"])?.success() {
        bail!("systemctl could not switch on lifeboat-scheduler.timer. \"systemctl --user status lifeboat-scheduler.timer\" shows why");
    }
    Ok("Scheduler on: due backups are checked every 5 minutes".into())
}

/// Every five minutes, as the logged-in user, only while they are logged in: the same
/// rhythm as the systemd timer. Missed runs are caught up by `run-due` itself.
fn windows_scheduler(remove: bool) -> Result<String> {
    if remove {
        let _ = quiet("schtasks", &["/Delete", "/F", "/TN", WIN_TASK]);
        return Ok("Scheduler off".into());
    }
    let exe = std::env::current_exe()?;
    let run = format!("\"{}\" run-due", exe.display());
    if !quiet("schtasks", &["/Create", "/F", "/SC", "MINUTE", "/MO", "5", "/TN", WIN_TASK, "/TR", &run]) {
        bail!("Task Scheduler did not accept the task {WIN_TASK}. \"schtasks /Query /TN {WIN_TASK}\" shows whether it exists");
    }
    Ok("Scheduler on: due backups are checked every 5 minutes".into())
}
