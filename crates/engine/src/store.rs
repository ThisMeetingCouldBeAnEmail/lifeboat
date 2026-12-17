//! Where Lifeboat keeps its files, and the small JSON stores in them:
//! `config.json` (jobs, destinations, settings), `secrets.json` (0600: share and
//! encryption passwords), `state.json` (last runs, restore point cache) and
//! `sessions/<id>.json` (one per backup / verify / restore run, with progress and log).

use crate::model::*;
use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Where Lifeboat keeps its own files. Settings live apart from data, so the config
/// folder can be backed up (or put in dotfiles) without dragging run logs along.
#[derive(Clone, Debug)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub scope: Scope,
}

impl Paths {
    /// The desktop user's files: ~/.config/lifeboat and ~/.local/share/lifeboat.
    /// LIFEBOAT_CONFIG_DIR / LIFEBOAT_DATA_DIR override them (tests, demos).
    pub fn user() -> Paths {
        let (cfg, data) = crate::sys::user_dirs();
        Paths {
            config_dir: std::env::var_os("LIFEBOAT_CONFIG_DIR").map(PathBuf::from).unwrap_or(cfg),
            data_dir: std::env::var_os("LIFEBOAT_DATA_DIR").map(PathBuf::from).unwrap_or(data),
            scope: Scope::User,
        }
    }

    /// Jobs that run as root: /etc/lifeboat and /var/lib/lifeboat.
    /// (Windows has no administrator jobs yet; the folders are named for completeness.)
    pub fn system() -> Paths {
        let (etc, var) = if cfg!(windows) { ("C:/ProgramData/Lifeboat/config", "C:/ProgramData/Lifeboat/data") } else { ("/etc/lifeboat", "/var/lib/lifeboat") };
        Paths {
            config_dir: std::env::var_os("LIFEBOAT_SYSTEM_CONFIG_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(etc)),
            data_dir: std::env::var_os("LIFEBOAT_SYSTEM_DATA_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(var)),
            scope: Scope::System,
        }
    }

    /// The folders for user jobs or for administrator jobs.
    pub fn for_scope(scope: Scope) -> Paths {
        match scope {
            Scope::User => Paths::user(),
            Scope::System => Paths::system(),
        }
    }

    /// Everything under one folder; used by tests.
    pub fn at(root: &Path, scope: Scope) -> Paths {
        Paths { config_dir: root.join("config"), data_dir: root.join("data"), scope }
    }

    /// Jobs, places and settings: everything the user chose.
    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.json")
    }
    /// Passwords, readable only by the owner and kept out of config.json on purpose.
    pub fn secrets_file(&self) -> PathBuf {
        self.config_dir.join("secrets.json")
    }
    /// What Lifeboat learned by running: last results, restore points, next run times.
    pub fn state_file(&self) -> PathBuf {
        self.data_dir.join("state.json")
    }
    /// One file per run, with its log. The Activity page reads these.
    pub fn sessions_dir(&self) -> PathBuf {
        self.data_dir.join("sessions")
    }
    /// A file here named after a session asks that run to stop. It works the same on
    /// every system and without knowing the run's process.
    pub fn cancel_dir(&self) -> PathBuf {
        self.data_dir.join("cancel")
    }
    /// Guards state.json: the window, the scheduler and runs all write it.
    pub fn lock_file(&self) -> PathBuf {
        self.data_dir.join("state.lock")
    }

    /// Creates the directories with the right permissions. System data is readable by
    /// everyone (status and logs, no secrets) and its cancel folder is drop-only.
    pub fn ensure(&self) -> Result<()> {
        fs::create_dir_all(&self.config_dir).with_context(|| format!("create {}", self.config_dir.display()))?;
        fs::create_dir_all(self.sessions_dir())?;
        fs::create_dir_all(self.cancel_dir())?;
        if self.scope == Scope::System && is_root() {
            let _ = crate::sys::set_mode(&self.config_dir, 0o755);
            let _ = crate::sys::set_mode(&self.data_dir, 0o755);
            let _ = crate::sys::set_mode(&self.sessions_dir(), 0o755);
            // anyone may ask a system job to stop, but nobody can see or remove others' requests
            let _ = crate::sys::set_mode(&self.cancel_dir(), 0o1733);
        } else if cfg!(unix) {
            let _ = crate::sys::set_mode(&self.config_dir, 0o700);
            let _ = crate::sys::set_mode(&self.data_dir, 0o700);
        }
        Ok(())
    }
}

/// True when running with administrator rights.
pub fn is_root() -> bool {
    crate::sys::is_root()
}

/// Writes a file atomically (temp file + rename) with the given mode.
pub fn write_atomic(path: &Path, data: &[u8], mode: u32) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{}.tmp{}", path.file_name().unwrap().to_string_lossy(), std::process::id()));
    {
        let mut f = crate::sys::private(fs::OpenOptions::new().write(true).create(true).truncate(true), mode).open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    if cfg!(unix) {
        allow_unsupported(crate::sys::set_mode(&tmp, mode))?;
    }
    fs::rename(&tmp, path)
}

/// SMB shares opened through gvfs (and some other network filesystems) reject chmod with
/// EOPNOTSUPP; their permissions are set by the server, so that is not an error.
pub(crate) fn allow_unsupported(r: std::io::Result<()>) -> std::io::Result<()> {
    match r {
        Err(e) if crate::sys::is_unsupported(&e) => Ok(()),
        r => r,
    }
}

#[cfg(all(test, unix))]
mod atomic_tests {
    use std::os::unix::fs::PermissionsExt;
    use super::*;

    #[test]
    fn chmod_unsupported_is_tolerated() {
        assert!(allow_unsupported(Err(std::io::Error::from_raw_os_error(libc::EOPNOTSUPP))).is_ok());
        assert!(allow_unsupported(Err(std::io::Error::from(std::io::ErrorKind::Unsupported))).is_ok());
        // real problems still fail
        assert!(allow_unsupported(Err(std::io::Error::from_raw_os_error(libc::EACCES))).is_err());
        assert!(allow_unsupported(Err(std::io::Error::from_raw_os_error(libc::ENOSPC))).is_err());
    }

    #[test]
    fn write_atomic_writes_and_replaces() {
        let d = std::env::temp_dir().join(format!("lb-atomic-{}", std::process::id()));
        let p = d.join("f.json");
        write_atomic(&p, b"one", 0o600).unwrap();
        write_atomic(&p, b"two", 0o600).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two");
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        fs::remove_dir_all(&d).unwrap();
    }
}

fn read_json<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match fs::read(path) {
        Ok(b) if b.iter().all(|c| c.is_ascii_whitespace()) => Ok(T::default()),
        Ok(b) => serde_json::from_slice(&b).with_context(|| format!("{} is not valid", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

fn write_json<T: Serialize>(path: &Path, v: &T, mode: u32) -> Result<()> {
    let mut b = serde_json::to_vec_pretty(v)?;
    b.push(b'\n');
    write_atomic(path, &b, mode).with_context(|| format!("write {}", path.display()))
}

/// A lock on a file, released when this value is dropped (also when the process dies).
/// It only keeps other Lifeboat processes out; nothing else looks at it.
pub struct FileLock(#[allow(dead_code)] fs::File);

impl FileLock {
    fn open(path: &Path) -> Result<fs::File> {
        if let Some(d) = path.parent() {
            fs::create_dir_all(d)?;
        }
        Ok(crate::sys::private(fs::OpenOptions::new().create(true).truncate(false).write(true), 0o644).open(path)?)
    }

    /// Waits until nobody else holds it.
    pub fn acquire(path: &Path) -> Result<FileLock> {
        let f = Self::open(path)?;
        f.lock()?;
        Ok(FileLock(f))
    }

    /// Does not wait: Ok(None) if another process holds it.
    pub fn try_acquire(path: &Path) -> Result<Option<FileLock>> {
        let f = Self::open(path)?;
        match f.try_lock() {
            Ok(()) => Ok(Some(FileLock(f))),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }

    /// Several holders at once, but never together with an exclusive one.
    pub fn try_shared(path: &Path) -> Result<Option<FileLock>> {
        let f = Self::open(path)?;
        match f.try_lock_shared() {
            Ok(()) => Ok(Some(FileLock(f))),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }
}

// ------------------------------------------------------------------ config

pub fn load_config(p: &Paths) -> Result<Config> {
    let mut c: Config = read_json(&p.config_file())?;
    for j in &mut c.jobs {
        j.scope = p.scope;
    }
    for d in &mut c.destinations {
        d.scope = p.scope;
    }
    Ok(c)
}

pub fn save_config(p: &Paths, c: &Config) -> Result<()> {
    let mut c = c.clone();
    c.version = 4;
    let mode = if p.scope == Scope::System { 0o644 } else { 0o600 };
    write_json(&p.config_file(), &c, mode)
}

// ------------------------------------------------------------------ secrets

/// Passwords, kept apart from the config in a file only the owner can read.
/// Keys: `dest:<id>` (share password), `job:<id>` (encryption password).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Secrets {
    pub values: BTreeMap<String, String>,
}

impl Secrets {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(|s| s.as_str()).filter(|s| !s.is_empty())
    }
    pub fn set(&mut self, key: &str, v: &str) {
        if v.is_empty() {
            self.values.remove(key);
        } else {
            self.values.insert(key.into(), v.into());
        }
    }
    pub fn dest_key(id: &str) -> String {
        format!("dest:{id}")
    }
    pub fn job_key(id: &str) -> String {
        format!("job:{id}")
    }
}

pub fn load_secrets(p: &Paths) -> Result<Secrets> {
    read_json(&p.secrets_file())
}

pub fn save_secrets(p: &Paths, s: &Secrets) -> Result<()> {
    write_json(&p.secrets_file(), s, 0o600)
}

// ------------------------------------------------------------------ state

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PointSummary {
    pub id: String,
    pub created: Option<DateTime<Local>>,
    /// "full" | "incremental"
    pub kind: String,
    pub files: i64,
    pub size: i64,
    /// Bytes this point added to the repository.
    pub written: i64,
    /// "" (not checked), "ok", "failed"
    pub verified: String,
    pub drive: String,
    /// Kept by retention whatever the policy says.
    pub pinned: bool,
    pub note: String,
    pub new_files: i64,
    pub changed_files: i64,
    pub removed_files: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct JobState {
    pub last_run: Option<DateTime<Local>>,
    pub last_end: Option<DateTime<Local>>,
    /// Status of the last backup session: Success | Warning | Failed | Stopped | Running
    pub last_status: String,
    pub last_message: String,
    pub last_session: String,
    pub last_success: Option<DateTime<Local>>,
    pub last_full: Option<DateTime<Local>>,
    /// Last time the scheduler started (or tried to start) the job.
    pub last_attempt: Option<DateTime<Local>>,
    pub last_verify: Option<DateTime<Local>>,
    /// "ok" | "failed" | ""
    pub last_verify_result: String,
    /// Last full check of every restore point.
    pub last_health_check: Option<DateTime<Local>>,
    pub points: Vec<PointSummary>,
    /// The place `points` were last seen on.
    pub points_at: String,
    /// Bytes used by the job's repository.
    pub repo_bytes: i64,
    pub dest_free: i64,
    pub dest_total: i64,
    /// Last restore rehearsal and its result ("ok" | "failed" | "").
    pub last_rehearsal: Option<DateTime<Local>>,
    pub last_rehearsal_result: String,
    /// Last complete copy to the second place, and the last attempt's error ("" = fine).
    pub last_copy: Option<DateTime<Local>>,
    pub copy_error: String,
    /// Set when the last backup found an unusual share of files changed or gone.
    pub unusual: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub jobs: BTreeMap<String, JobState>,
}

pub fn load_state(p: &Paths) -> Result<State> {
    read_json(&p.state_file())
}

/// Read-modify-write of state.json under the state lock.
pub fn update_state<T>(p: &Paths, f: impl FnOnce(&mut State) -> T) -> Result<T> {
    let _l = FileLock::acquire(&p.lock_file())?;
    let mut s = load_state(p)?;
    let r = f(&mut s);
    let mode = if p.scope == Scope::System { 0o644 } else { 0o600 };
    write_json(&p.state_file(), &s, mode)?;
    Ok(r)
}

// ------------------------------------------------------------------ sessions

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Stats {
    pub files: i64,
    pub dirs: i64,
    pub new_files: i64,
    pub changed_files: i64,
    pub unchanged: i64,
    pub skipped: i64,
    pub errors: i64,
    pub total_bytes: i64,
    pub bytes_read: i64,
    /// Bytes written to the destination (after compression).
    pub bytes_written: i64,
    /// Bytes of new data before compression.
    pub bytes_new: i64,
    /// Files of the previous point that no longer exist.
    pub removed: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Progress {
    pub phase: String,
    pub current: String,
    pub bytes_done: i64,
    pub bytes_total: i64,
    pub files_done: i64,
    pub files_total: i64,
    pub rate: i64,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        if self.bytes_total > 0 {
            (self.bytes_done as f64 / self.bytes_total as f64).clamp(0.0, 1.0) as f32
        } else if self.files_total > 0 {
            (self.files_done as f64 / self.files_total as f64).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Info,
    Warn,
    Error,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LogLine {
    pub t: DateTime<Local>,
    pub level: Level,
    pub msg: String,
}

pub const ST_RUNNING: &str = "Running";
pub const ST_SUCCESS: &str = "Success";
pub const ST_WARNING: &str = "Warning";
pub const ST_FAILED: &str = "Failed";
pub const ST_STOPPED: &str = "Stopped";

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Session {
    pub id: String,
    pub job_id: String,
    pub job_name: String,
    /// backup | verify | restore | rehearse
    pub kind: String,
    /// manual | schedule
    pub trigger: String,
    pub status: String,
    pub message: String,
    pub point: String,
    pub start: Option<DateTime<Local>>,
    pub end: Option<DateTime<Local>>,
    pub stats: Stats,
    pub progress: Progress,
    pub log: Vec<LogLine>,
    pub pid: u32,
    pub scope: Scope,
}

impl Session {
    /// A "Running" session whose process is gone was interrupted (crash, power loss, kill).
    pub fn is_stale(&self) -> bool {
        self.status == ST_RUNNING && self.pid != 0 && !crate::sys::pid_alive(self.pid)
    }
    pub fn display_status(&self) -> &str {
        if self.is_stale() {
            "Interrupted"
        } else {
            &self.status
        }
    }
    pub fn duration_secs(&self) -> i64 {
        match (self.start, self.end) {
            (Some(s), Some(e)) => (e - s).num_seconds(),
            (Some(s), None) => (Local::now() - s).num_seconds(),
            _ => 0,
        }
    }
}

pub fn new_session_id() -> String {
    format!("{}-{}", Local::now().format("%Y%m%d-%H%M%S"), &new_id()[..6])
}

pub fn save_session(p: &Paths, s: &Session) -> Result<()> {
    let mode = if p.scope == Scope::System { 0o644 } else { 0o600 };
    write_json(&p.sessions_dir().join(format!("{}.json", s.id)), s, mode)
}

pub fn load_session(p: &Paths, id: &str) -> Result<Session> {
    let b = fs::read(p.sessions_dir().join(format!("{id}.json")))?;
    let mut s: Session = serde_json::from_slice(&b)?;
    s.scope = p.scope;
    Ok(s)
}

/// Sessions newest first. `with_log = false` drops the log lines to keep it light.
pub fn list_sessions(p: &Paths, limit: usize, with_log: bool) -> Vec<Session> {
    let Ok(rd) = fs::read_dir(p.sessions_dir()) else { return Vec::new() };
    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".json")).map(String::from))
        .filter(|n| !n.starts_with('.'))
        .collect();
    names.sort();
    names.reverse();
    names.truncate(limit);
    names
        .iter()
        .filter_map(|n| load_session(p, n).ok())
        .map(|mut s| {
            if !with_log {
                s.log.clear();
            }
            s
        })
        .collect()
}

/// Keeps the newest `keep` sessions per job.
pub fn prune_sessions(p: &Paths, keep: usize) {
    let all = list_sessions(p, usize::MAX, false);
    let mut per: BTreeMap<String, usize> = BTreeMap::new();
    for s in all {
        let n = per.entry(s.job_id.clone()).or_default();
        *n += 1;
        if *n > keep.max(5) {
            let _ = fs::remove_file(p.sessions_dir().join(format!("{}.json", s.id)));
        }
    }
}

/// Asks a running session to stop (works across users: the cancel folder is drop-only).
pub fn request_cancel(p: &Paths, session_id: &str) -> Result<()> {
    let f = p.cancel_dir().join(session_id);
    crate::sys::private(fs::OpenOptions::new().create(true).truncate(true).write(true), 0o622).open(&f).with_context(|| format!("create {}", f.display()))?;
    Ok(())
}

pub fn cancel_requested(p: &Paths, session_id: &str) -> bool {
    p.cancel_dir().join(session_id).exists()
}

pub fn clear_cancel(p: &Paths, session_id: &str) {
    let _ = fs::remove_file(p.cancel_dir().join(session_id));
}
