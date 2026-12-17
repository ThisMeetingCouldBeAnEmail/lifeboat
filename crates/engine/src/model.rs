//! Configuration model: jobs, destinations and settings, as stored in `config.json`.

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

/// What a job backs up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    /// Every local filesystem of this PC (file-level image).
    EntireComputer,
    /// Chosen volumes (mount points), each walked without crossing into other filesystems.
    Volumes,
    /// Chosen files and folders.
    #[default]
    Files,
}

impl JobKind {
    pub fn label(self) -> &'static str {
        match self {
            JobKind::EntireComputer => "Entire computer",
            JobKind::Volumes => "Volume level",
            JobKind::Files => "File level",
        }
    }
    /// Volume and entire-computer jobs read the whole disk and run with administrator rights.
    pub fn needs_admin(self) -> bool {
        !matches!(self, JobKind::Files)
    }
}

/// Who runs the job: the desktop user, or root (through pkexec / the system timer).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    #[default]
    User,
    System,
}

/// How often a job runs by itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleMode {
    #[default]
    Manual,
    Daily,
    Weekly,
    Interval,
}

/// When a job runs by itself. Times are local; a missed run happens at the next chance.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Schedule {
    pub mode: ScheduleMode,
    /// HH:MM, local time (daily / weekly)
    pub time: String,
    /// Weekdays for weekly runs, 0 = Sunday.
    pub days: Vec<u8>,
    /// Hours between runs (interval).
    pub every_hours: u32,
    /// Run a missed backup as soon as the PC is on again.
    pub run_missed: bool,
}

impl Default for Schedule {
    fn default() -> Self {
        Schedule { mode: ScheduleMode::Daily, time: "20:00".into(), days: vec![1, 2, 3, 4, 5], every_hours: 4, run_missed: true }
    }
}

impl Schedule {
    /// The schedule in a few words, as the Jobs page shows it: "Daily at 20:00".
    pub fn describe(&self) -> String {
        const D: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        match self.mode {
            ScheduleMode::Manual => "Manual only".into(),
            ScheduleMode::Daily => format!("Daily at {}", self.time),
            ScheduleMode::Weekly => {
                let mut days: Vec<u8> = self.days.clone();
                days.sort();
                let names: Vec<&str> = days.iter().filter_map(|d| D.get(*d as usize).copied()).collect();
                format!("{} at {}", if names.is_empty() { "No days".to_string() } else { names.join(", ") }, self.time)
            }
            ScheduleMode::Interval => format!("Every {} h", self.every_hours.max(1)),
        }
    }
}

/// How hard to compress. Balanced is the default: on today's disks it is about as
/// fast as no compression and saves a lot on documents.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Compression {
    None,
    Fast,
    #[default]
    Balanced,
    High,
}

impl Compression {
    /// zstd level; 0 means "store".
    pub fn level(self) -> i32 {
        match self {
            Compression::None => 0,
            Compression::Fast => 1,
            Compression::Balanced => 3,
            Compression::High => 9,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Compression::None => "None",
            Compression::Fast => "Fast",
            Compression::Balanced => "Balanced",
            Compression::High => "High",
        }
    }
    pub const ALL: [Compression; 4] = [Compression::None, Compression::Fast, Compression::Balanced, Compression::High];
}

/// How much to check after each backup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyMode {
    None,
    /// Every object of the new restore point exists with the right size.
    #[default]
    Quick,
    /// Every object is read back, decrypted, decompressed and checksummed.
    Full,
}

impl VerifyMode {
    pub fn label(self) -> &'static str {
        match self {
            VerifyMode::None => "Off",
            VerifyMode::Quick => "Quick",
            VerifyMode::Full => "Full",
        }
    }
}

/// Which restore points survive besides the newest `Job::retention` ones: the newest point
/// of each of the last N days / ISO weeks / months / years that have one. All zero (the
/// Lifeboat 4 behaviour) keeps only the newest points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Thin {
    pub daily: u32,
    pub weekly: u32,
    pub monthly: u32,
    pub yearly: u32,
}

impl Thin {
    /// True when no thinning rule is set.
    pub fn is_off(&self) -> bool {
        *self == Thin::default()
    }
}

/// One backup job, as it is stored in config.json. New fields always get a default,
/// so a config file written by an older version still loads.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    pub id: String,
    pub name: String,
    pub description: String,
    pub kind: JobKind,
    /// Folders/files (file level) or mount points (volume level). Unused for entire computer.
    pub sources: Vec<String>,
    /// Glob patterns. "name" matches any path component, "/abs/path" a subtree, "dir/" only directories.
    pub excludes: Vec<String>,
    pub destination: String,
    pub schedule: Schedule,
    /// Restore points to keep.
    pub retention: u32,
    pub compression: Compression,
    pub encrypted: bool,
    pub password_hint: String,
    pub verify_after: VerifyMode,
    /// Read every file again (active full) when the last full is older than this. 0 = never.
    pub full_every_days: u32,
    /// Full integrity check of all restore points every N days. 0 = never.
    pub health_check_days: u32,
    pub scope: Scope,
    pub enabled: bool,
    pub created: Option<DateTime<Local>>,
    /// Repository written in the Lifeboat 3 / BackupMgr 2.x format (no compression or encryption),
    /// so the old version can still read it.
    pub legacy: bool,

    // ---- Lifeboat 5. Every default below means "as Lifeboat 4 did".
    /// Thinned-out older restore points to keep besides the newest `retention`.
    pub thin: Thin,
    /// Shell command run before the backup (a failure stops the backup).
    pub run_before: String,
    /// Shell command run after the backup, also when it failed or was stopped.
    pub run_after: String,
    /// Read speed limit in MB/s. 0 = none.
    pub limit_mbps: u32,
    /// Scheduled runs wait while the PC is on battery.
    pub wait_for_power: bool,
    /// Scheduled runs wait while the network connection is metered.
    pub wait_for_unmetered: bool,
    /// Pin the last point before a backup in which most files changed or vanished.
    pub guard: bool,
    /// Restore a random sample to a scratch folder every N days to prove it works. 0 = never.
    pub rehearse_days: u32,
    /// A second destination that gets a copy of the repository after each backup. "" = none.
    pub copy_to: String,
}

impl Default for Job {
    fn default() -> Self {
        Job {
            id: String::new(),
            name: String::new(),
            description: String::new(),
            kind: JobKind::Files,
            sources: Vec::new(),
            excludes: vec!["*.tmp".into(), ".cache/".into(), "node_modules/".into(), ".Trash-*/".into()],
            destination: String::new(),
            schedule: Schedule::default(),
            retention: 14,
            compression: Compression::Balanced,
            encrypted: false,
            password_hint: String::new(),
            verify_after: VerifyMode::Quick,
            full_every_days: 30,
            health_check_days: 30,
            scope: Scope::User,
            enabled: true,
            created: None,
            legacy: false,
            thin: Thin::default(),
            run_before: String::new(),
            run_after: String::new(),
            limit_mbps: 0,
            wait_for_power: false,
            wait_for_unmetered: false,
            guard: true,
            rehearse_days: 0,
            copy_to: String::new(),
        }
    }
}

/// The kinds of place backups can go to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DestKind {
    /// A folder on an internal or already-mounted disk.
    #[default]
    Local,
    /// One or more external / USB drives (a rotation set), found by filesystem UUID.
    Removable,
    /// An SMB/CIFS network share.
    Smb,
}

impl DestKind {
    pub fn label(self) -> &'static str {
        match self {
            DestKind::Local => "Local folder",
            DestKind::Removable => "External drive",
            DestKind::Smb => "Network share",
        }
    }
}

/// A removable disk a place is allowed to use, known by its filesystem id, so it is
/// found again whatever name or mount point it gets.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Drive {
    pub uuid: String,
    pub label: String,
}

/// A place backups go to. Several jobs can share one place; each gets its own folder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Destination {
    pub id: String,
    pub name: String,
    pub kind: DestKind,
    /// Local: absolute folder.
    pub path: String,
    /// Removable: the drives of the rotation set.
    pub drives: Vec<Drive>,
    /// SMB: //server/share
    pub server: String,
    /// Sub folder on the share or drive.
    pub subpath: String,
    pub username: String,
    pub domain: String,
    pub smb_version: String,
    /// Folder created inside the destination that holds the repositories.
    /// "Lifeboat" for new destinations, "BackupMgr" for imported ones.
    pub folder: String,
    pub scope: Scope,
}

impl Default for Destination {
    fn default() -> Self {
        Destination {
            id: String::new(),
            name: String::new(),
            kind: DestKind::Local,
            path: String::new(),
            drives: Vec::new(),
            server: String::new(),
            subpath: String::new(),
            username: String::new(),
            domain: String::new(),
            smb_version: String::new(),
            folder: "Lifeboat".into(),
            scope: Scope::User,
        }
    }
}

impl Destination {
    /// Where the place is, in a few words.
    pub fn describe(&self) -> String {
        match self.kind {
            DestKind::Local => self.path.clone(),
            DestKind::Removable => {
                let names: Vec<String> =
                    self.drives.iter().map(|d| if d.label.is_empty() { d.uuid.clone() } else { d.label.clone() }).collect();
                format!("USB: {}", names.join(" / "))
            }
            DestKind::Smb => {
                let sub = self.subpath.trim_matches('/');
                if sub.is_empty() {
                    self.server.clone()
                } else {
                    format!("{}/{}", self.server, sub)
                }
            }
        }
    }
}

/// Light, dark or following the desktop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

/// App-wide settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Desktop notifications for failed, missed and warning runs.
    pub notify_failures: bool,
    pub notify_success: bool,
    /// Session logs kept per job.
    pub keep_sessions: usize,
    /// No scheduled runs before this time.
    pub paused_until: Option<DateTime<Local>>,
    pub appearance: Appearance,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { notify_failures: true, notify_success: false, keep_sessions: 60, paused_until: None, appearance: Appearance::System }
    }
}

/// Everything in config.json.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub version: u32,
    pub jobs: Vec<Job>,
    pub destinations: Vec<Destination>,
    pub settings: Settings,
}

impl Settings {
    /// Until when scheduled runs are paused, if they are.
    pub fn paused(&self, now: DateTime<Local>) -> Option<DateTime<Local>> {
        self.paused_until.filter(|t| *t > now)
    }
}

impl Config {
    /// Finds a job by id.
    pub fn job(&self, id: &str) -> Option<&Job> {
        self.jobs.iter().find(|j| j.id == id)
    }
    /// Finds a job by id, to change it.
    pub fn job_mut(&mut self, id: &str) -> Option<&mut Job> {
        self.jobs.iter_mut().find(|j| j.id == id)
    }
    /// Finds a place by id.
    pub fn destination(&self, id: &str) -> Option<&Destination> {
        self.destinations.iter().find(|d| d.id == id)
    }
}

/// A random id for a new job or place.
pub fn new_id() -> String {
    use rand::RngCore;
    let mut b = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut b);
    hex::encode(b)
}

/// "1.4 GB"-style sizes, in binary units as file managers show them.
pub fn human_bytes(n: i64) -> String {
    const U: f64 = 1024.0;
    let n = n.max(0) as f64;
    if n < U {
        return format!("{} B", n as i64);
    }
    let units = ["KB", "MB", "GB", "TB", "PB"];
    let mut v = n / U;
    let mut i = 0;
    while v >= U && i < units.len() - 1 {
        v /= U;
        i += 1;
    }
    if v >= 100.0 {
        format!("{v:.0} {}", units[i])
    } else {
        format!("{v:.1} {}", units[i])
    }
}

/// "1 file", "2 files".
pub fn plural(n: i64, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

/// "2 min 5 s"-style durations.
pub fn human_duration(secs: i64) -> String {
    let s = secs.max(0);
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m {:02}s", s / 60, s % 60)
    } else if s < 86400 {
        format!("{}h {:02}m", s / 3600, (s % 3600) / 60)
    } else {
        format!("{}d {}h", s / 86400, (s % 86400) / 3600)
    }
}

/// "3 hours ago"-style ages.
pub fn human_age(t: DateTime<Local>, now: DateTime<Local>) -> String {
    let s = (now - t).num_seconds();
    if s < 0 {
        return format!("in {}", human_duration(-s));
    }
    if s < 90 {
        "just now".into()
    } else if s < 3600 {
        format!("{} min ago", s / 60)
    } else if s < 86400 * 2 {
        format!("{} h ago", s / 3600)
    } else {
        format!("{} days ago", s / 86400)
    }
}
