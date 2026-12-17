//! A complete, immutable picture of Lifeboat's state, rebuilt in the background. Front
//! ends only ever look at the latest [`Snapshot`]; they never read files themselves.

use lifeboat_engine::errors::tell;
use crate::system;
use chrono::{DateTime, Local};
use lifeboat_engine::conditions;
use lifeboat_engine::dest;
use lifeboat_engine::health::{self, HealthLevel, JobHealth};
use lifeboat_engine::history::{self, Forecast};
use lifeboat_engine::model::*;
use lifeboat_engine::store::{self, JobState, Paths, Session, State};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// One job with everything the window shows about it.
#[derive(Clone, Debug)]
pub struct JobView {
    pub job: Job,
    pub state: JobState,
    pub health: JobHealth,
    pub place: Option<Destination>,
    pub running: Option<Session>,
    /// Why a scheduled run would not start right now.
    pub waiting: Option<String>,
    /// The second place, if the job has one.
    pub copy: Option<Destination>,
}

/// One point of the 3-2-1 rule and its friends, for a job.
#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub ok: bool,
    pub title: &'static str,
    /// What is in place, or what would fix it.
    pub text: String,
}

impl JobView {
    /// The name to show in lists: your own and the administrator's job may share one.
    pub fn label(&self) -> String {
        match self.job.scope {
            Scope::User => self.job.name.clone(),
            Scope::System => format!("{} (admin)", self.job.name),
        }
    }

    /// How well the job would survive a bad day, in plain terms.
    pub fn checks(&self) -> Vec<Check> {
        let on_system_disk = |d: &Destination| {
            d.kind == DestKind::Local && lifeboat_engine::util::mount_of(Path::new(&d.path)).is_some_and(|m| m.target == "/" || m.target == "/home")
        };
        let places: Vec<&Destination> = self.place.iter().chain(&self.copy).collect();
        let has = !self.state.points.is_empty();
        let copied = self.copy.is_some() && self.state.last_copy.is_some();
        let names = |f: &dyn Fn(&Destination) -> bool| places.iter().filter(|d| f(d)).map(|d| d.name.clone()).collect::<Vec<_>>().join(" and ");
        let (other_disk, elsewhere) = (names(&|d| !on_system_disk(d)), names(&|d| d.kind != DestKind::Local));
        let rehearsed = self.state.last_rehearsal_result == "ok";
        vec![
            Check {
                ok: has && copied,
                title: "Three copies",
                text: match &self.copy {
                    Some(d) if copied => format!("The original, {} and {}", self.place.as_ref().map(|p| p.name.as_str()).unwrap_or("a backup"), d.name),
                    Some(d) => format!("The first copy to {} has not happened yet", d.name),
                    None => "Add a second place in the job to get a third copy".into(),
                },
            },
            Check {
                ok: has && !other_disk.is_empty(),
                title: "Two disks",
                text: if !has {
                    "Counts once the first backup is made".into()
                } else if other_disk.is_empty() { "The backup is on the same disk as the original".into() } else { format!("Survives a dead disk, thanks to {other_disk}") },
            },
            Check {
                ok: has && !elsewhere.is_empty(),
                title: "One outside this PC",
                text: if !has && !elsewhere.is_empty() { "Counts once the first backup is made".into() } else if elsewhere.is_empty() { "Use a drive or network share for one of the copies".into() } else { format!("Kept on {elsewhere}") },
            },
            Check {
                ok: rehearsed,
                title: "Restore proven",
                text: match (self.state.last_rehearsal, rehearsed) {
                    (Some(t), true) => format!("Files came back correctly {}", human_age(t, Local::now())),
                    (Some(_), false) => "The last rehearsal failed".into(),
                    _ => "Run a rehearsal to see real files come back".into(),
                },
            },
        ]
    }
}

/// One place with the jobs that use it and its free space.
#[derive(Clone, Debug)]
pub struct PlaceView {
    pub place: Destination,
    /// Names of the jobs that use it.
    pub jobs: Vec<String>,
    pub used: i64,
    pub free: i64,
    pub total: i64,
    /// Drives only: is one plugged in?
    pub connected: Option<bool>,
    pub forecast: Option<Forecast>,
}

/// What this PC offers; slow to find out, so refreshed less often.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub scheduler: bool,
    pub system_scheduler: bool,
    pub admin_helper: bool,
    pub legacy_present: bool,
}

/// Everything the window shows, at one moment.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// The user's jobs, then administrator jobs.
    pub jobs: Vec<JobView>,
    pub places: Vec<PlaceView>,
    /// Newest first, without log lines.
    pub sessions: Vec<Session>,
    pub settings: Settings,
    pub facts: Facts,
    /// The configuration could not be read.
    pub error: String,
}

/// The state of things in two sentences.
#[derive(Clone, Debug, PartialEq)]
pub struct Headline {
    pub level: HealthLevel,
    pub title: String,
    pub detail: String,
}

impl Snapshot {
    /// Finds a job by id.
    pub fn job(&self, id: &str) -> Option<&JobView> {
        self.jobs.iter().find(|v| v.job.id == id)
    }
    /// The runs going on now.
    pub fn running(&self) -> impl Iterator<Item = &Session> {
        self.jobs.iter().filter_map(|v| v.running.as_ref())
    }

    /// The one line at the top of the window: the worst news first.
    pub fn headline(&self, now: DateTime<Local>) -> Headline {
        let level = self.jobs.iter().map(|v| v.health.level).max().unwrap_or(HealthLevel::Unknown);
        let bad: Vec<&JobView> = self.jobs.iter().filter(|v| v.health.level >= HealthLevel::Warning).collect();
        let without = self.jobs.iter().filter(|v| v.state.points.is_empty()).count();
        let name = |v: &JobView| v.label();
        let title = match level {
            _ if self.jobs.is_empty() => "Nothing is backed up yet".to_string(),
            HealthLevel::Ok => "Everything is backed up".into(),
            HealthLevel::Unknown if without > 0 => format!("{} waiting for a first backup", plural(without as i64, "job")),
            HealthLevel::Unknown => "Some jobs are switched off".into(),
            HealthLevel::Warning if bad.len() == 1 => format!("{} needs a look", name(bad[0])),
            HealthLevel::Critical if bad.len() == 1 => format!("{} is not safe", name(bad[0])),
            _ => format!("{} jobs need a look", bad.len()),
        };
        let mut parts = Vec::new();
        if let Some(t) = self.jobs.iter().filter_map(|v| v.state.last_success).max() {
            parts.push(format!("Last backup {}", human_age(t, now)));
        }
        if let Some(t) = self.settings.paused(now) {
            parts.push(format!("paused until {}", when(t, now)));
        } else if let Some((t, v)) = self.jobs.iter().filter_map(|v| Some((v.health.next_run?, v))).min_by_key(|x| x.0) {
            parts.push(format!("next is {}, {}", v.label(), when(t, now)));
        }
        if self.jobs.is_empty() {
            parts.push("Choose what matters to you and where a copy should live.".into());
        }
        let mut detail = parts.join(", ");
        if let Some(c) = detail.get(..1) {
            detail = c.to_uppercase() + &detail[1..];
        }
        Headline { level, title, detail }
    }
}

/// "today at 22:30", "tomorrow at 06:00", "Fri 18 Dec at 22:30"
pub fn when(t: DateTime<Local>, now: DateTime<Local>) -> String {
    let d = (t.date_naive() - now.date_naive()).num_days();
    match d {
        0 => t.format("today at %H:%M").to_string(),
        1 => t.format("tomorrow at %H:%M").to_string(),
        -1 => t.format("yesterday at %H:%M").to_string(),
        _ => t.format("%a %-d %b at %H:%M").to_string(),
    }
}

/// Builds snapshots, re-reading only the session files that changed.
#[derive(Default)]
pub struct Loader {
    cache: HashMap<PathBuf, (SystemTime, Session)>,
    facts: Facts,
    facts_at: Option<Instant>,
}

// The newest 300 runs are enough for Activity; facts about disks and batteries are
// slow to collect and change rarely, so they are collected once a minute.
const SESSIONS: usize = 300;
const FACTS_EVERY: Duration = Duration::from_secs(60);

/// Changes whenever something a snapshot is made of may have changed.
fn fingerprint() -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    let mut see = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.modified().ok(), m.len())).hash(&mut h);
    for p in [Paths::user(), Paths::system()] {
        see(&p.config_file());
        see(&p.state_file());
        // sessions are replaced by renaming, which touches the folder
        see(&p.sessions_dir());
    }
    see(Path::new("/dev/disk/by-uuid"));
    // ages, waiting conditions and missed runs move with the clock
    (Local::now().timestamp() / 30).hash(&mut h);
    h.finish()
}

impl Loader {
    /// Reads the newest runs, parsing only files that changed since the last time.
    fn sessions(&mut self, p: &Paths, out: &mut Vec<Session>) {
        let Ok(rd) = std::fs::read_dir(p.sessions_dir()) else { return };
        let mut files: Vec<PathBuf> =
            rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json") && !p.file_name().unwrap_or_default().to_string_lossy().starts_with('.')).collect();
        files.sort();
        for path in files.into_iter().rev().take(SESSIONS) {
            let Ok(mt) = std::fs::metadata(&path).and_then(|m| m.modified()) else { continue };
            if self.cache.get(&path).map(|(t, _)| *t) != Some(mt) {
                let Some(mut s) = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Session>(&b).ok()) else { continue };
                s.scope = p.scope;
                // the first problems say what went wrong; the rest is read when someone opens the log
                s.log.retain(|l| l.level >= store::Level::Warn);
                s.log.truncate(3);
                self.cache.insert(path.clone(), (mt, s));
            }
            out.push(self.cache[&path].1.clone());
        }
    }

    /// Builds a new snapshot from the files on disk.
    pub fn load(&mut self, refresh_facts: bool) -> Snapshot {
        if refresh_facts || self.facts_at.is_none_or(|t| t.elapsed() > FACTS_EVERY) {
            self.facts = Facts {
                scheduler: system::scheduler_installed(),
                system_scheduler: system::system_scheduler_installed(),
                admin_helper: Path::new(system::SYSTEM_EXE).is_file(),
                legacy_present: Path::new("/var/lib/backupmgr").exists(),
            };
            self.facts_at = Some(Instant::now());
        }
        let (u, s) = (Paths::user(), Paths::system());
        let (ucfg, mut error) = match store::load_config(&u) {
            Ok(c) => (c, String::new()),
            Err(e) => (Config::default(), tell(&e)),
        };
        let ustate = store::load_state(&u).unwrap_or_else(|e| {
            error = tell(&e);
            Default::default()
        });
        let mut sessions = Vec::new();
        self.sessions(&u, &mut sessions);
        self.sessions(&s, &mut sessions);
        self.cache.retain(|k, _| k.exists());
        let scopes = [(ucfg, ustate), (store::load_config(&s).unwrap_or_default(), store::load_state(&s).unwrap_or_default())];
        assemble(scopes, sessions, self.facts.clone(), error, Local::now())
    }
}

/// Pure: configuration, state and sessions in, picture out.
pub fn assemble(scopes: [(Config, State); 2], mut sessions: Vec<Session>, facts: Facts, error: String, now: DateTime<Local>) -> Snapshot {
    sessions.sort_by(|a, b| b.start.cmp(&a.start));
    let mut snap = Snapshot { settings: scopes[0].0.settings.clone(), facts, error, ..Default::default() };
    for (cfg, st) in &scopes {
        for job in &cfg.jobs {
            let mut state = st.jobs.get(&job.id).cloned().unwrap_or_default();
            let running = sessions.iter().find(|s| s.job_id == job.id && s.status == store::ST_RUNNING && !s.is_stale()).cloned();
            if state.last_status == store::ST_RUNNING && running.is_none() {
                state.last_status = store::ST_STOPPED.into(); // crash or power loss
            }
            let place = cfg.destination(&job.destination).cloned();
            let mut health = health::evaluate_with(job, &state, &cfg.settings, now);
            if cfg.settings.paused(now).is_some() {
                health.next_run = health.next_run.map(|t| t.max(cfg.settings.paused_until.unwrap_or(t)));
            }
            let waiting = job.enabled.then(|| conditions::waiting_for(job, place.as_ref(), &cfg.settings, now)).flatten();
            let copy = cfg.destination(&job.copy_to).cloned();
            snap.jobs.push(JobView { copy, health, waiting, running, place, state, job: job.clone() });
        }
    }
    for (cfg, _) in &scopes {
        for d in &cfg.destinations {
            if snap.places.iter().any(|p| p.place.id == d.id) {
                continue;
            }
            let on: Vec<&JobView> = snap.jobs.iter().filter(|v| v.job.destination == d.id || v.job.copy_to == d.id).collect();
            let first: Vec<&&JobView> = on.iter().filter(|v| v.job.destination == d.id).collect();
            let newest = first.iter().filter(|v| v.state.dest_total > 0).max_by_key(|v| v.state.last_end);
            let (free, total) = newest.map(|v| (v.state.dest_free, v.state.dest_total)).unwrap_or_default();
            // each job grows at its own pace; the disk fills at the sum of them
            let rates: Vec<Forecast> = on
                .iter()
                .filter_map(|v| history::forecast(&v.state.points.iter().filter_map(|p| Some((p.created?, p.written))).collect::<Vec<_>>(), free))
                .collect();
            let per_day: i64 = rates.iter().map(|f| f.bytes_per_day).sum();
            snap.places.push(PlaceView {
                jobs: on.iter().map(|v| v.job.name.clone()).collect(),
                used: on.iter().map(|v| v.state.repo_bytes).sum(),
                free,
                total,
                connected: (d.kind == DestKind::Removable).then(|| !dest::connected_drives(d).is_empty()),
                forecast: (per_day > 0).then(|| Forecast { bytes_per_day: per_day, days_left: free / per_day }),
                place: d.clone(),
            });
        }
    }
    snap.sessions = sessions;
    snap
}

/// Keeps a current snapshot on a background thread.
pub struct Watcher {
    latest: Arc<Mutex<Arc<Snapshot>>>,
    poke: mpsc::Sender<()>,
}

impl Watcher {
    /// `changed` is called after each new snapshot (to repaint).
    pub fn start(changed: impl Fn() + Send + 'static) -> Watcher {
        let mut loader = Loader::default();
        let latest = Arc::new(Mutex::new(Arc::new(loader.load(true))));
        let (poke, poked) = mpsc::channel();
        let out = latest.clone();
        std::thread::Builder::new()
            .name("snapshot".into())
            .spawn(move || {
                let mut last = 0;
                loop {
                let busy = out.lock().unwrap().running().next().is_some();
                let now = match poked.recv_timeout(Duration::from_millis(if busy { 600 } else { 2500 })) {
                    Ok(()) => true,
                    Err(mpsc::RecvTimeoutError::Timeout) => false,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                };
                while poked.try_recv().is_ok() {}
                // nothing new: do not read, and above all do not redraw
                let print = fingerprint();
                if !now && !busy && print == last {
                    continue;
                }
                last = print;
                let snap = Arc::new(loader.load(now));
                *out.lock().unwrap() = snap;
                changed();
                }
            })
            .expect("spawn watcher");
        Watcher { latest, poke }
    }

    /// The newest snapshot. Cheap: the window calls this every frame.
    pub fn latest(&self) -> Arc<Snapshot> {
        self.latest.lock().unwrap().clone()
    }

    /// Look again now, because something was just changed.
    pub fn refresh(&self) {
        let _ = self.poke.send(());
    }

    /// For threads that want to announce a change themselves.
    pub fn poker(&self) -> mpsc::Sender<()> {
        self.poke.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeline::{marks, What};
    use chrono::TimeZone;
    use lifeboat_engine::store::PointSummary;

    fn at(d: u32, h: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 12, d, h, 0, 0).unwrap()
    }

    fn scope() -> (Config, State) {
        let job = Job {
            id: "j".into(),
            name: "Photos".into(),
            destination: "d".into(),
            health_check_days: 0,
            created: Some(at(1, 0)),
            schedule: Schedule { time: "22:00".into(), ..Default::default() },
            ..Default::default()
        };
        let place = Destination { id: "d".into(), name: "Disk".into(), ..Default::default() };
        let mut st = State::default();
        let points = (1..=9).map(|d| PointSummary { id: format!("p{d}"), created: Some(at(d, 22)), written: 100, ..Default::default() }).collect();
        st.jobs.insert(
            "j".into(),
            JobState { last_status: "Success".into(), last_success: Some(at(9, 22)), last_attempt: Some(at(9, 22)), points, dest_free: 1000, dest_total: 2000, repo_bytes: 900, ..Default::default() },
        );
        (Config { jobs: vec![job], destinations: vec![place], ..Default::default() }, st)
    }

    #[test]
    fn healthy_headline_forecast_and_marks() {
        let now = at(10, 12);
        let s = assemble([scope(), Default::default()], vec![], Facts::default(), String::new(), now);
        let h = s.headline(now);
        assert_eq!((h.level, h.title.as_str()), (HealthLevel::Ok, "Everything is backed up"));
        assert_eq!(h.detail, "Last backup 14 h ago, next is Photos, today at 22:00");
        assert_eq!(s.places[0].forecast.unwrap(), Forecast { bytes_per_day: 100, days_left: 10 });
        let m = marks(&s.jobs[0], &[], at(8, 0), at(12, 0), now);
        assert_eq!(m.iter().map(|m| &m.what).collect::<Vec<_>>(), [&What::Point(7), &What::Point(8), &What::Upcoming, &What::Upcoming]);
    }

    #[test]
    fn problems_and_pauses_are_named() {
        let now = at(12, 12); // two evenings missed
        let mut a = scope();
        let s = assemble([a.clone(), Default::default()], vec![], Facts::default(), String::new(), now);
        assert_eq!(s.headline(now).title, "Photos needs a look");
        assert!(marks(&s.jobs[0], &[], at(8, 0), now, now).iter().any(|m| m.what == What::Missed));
        a.0.settings.paused_until = Some(at(13, 8));
        let s = assemble([a, Default::default()], vec![], Facts::default(), String::new(), now);
        assert!(s.headline(now).detail.ends_with("paused until tomorrow at 08:00"));
        assert_eq!(s.jobs[0].waiting.as_deref(), Some("paused until Sun 13 Dec 08:00"));
    }

    #[test]
    fn empty_setup() {
        let s = assemble(Default::default(), vec![], Facts::default(), String::new(), at(1, 1));
        assert_eq!(s.headline(at(1, 1)).title, "Nothing is backed up yet");
    }
}
