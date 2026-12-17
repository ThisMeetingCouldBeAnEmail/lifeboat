//! Runs a job end to end as a *session*: lock, reach the destination, open the
//! repository, back up / check / restore, apply retention, update state, write the
//! session file the app shows. Used by the `lifeboat run|verify|restore` commands.

use crate::errors::tell;
use crate::dest;
use crate::model::*;
use crate::ops::{self, BackupSpec, Reporter, RestoreSpec};
use crate::repo::Repository;
use crate::store::*;
use crate::util;
use anyhow::{anyhow, bail, Context, Result};
use chrono::{Duration, Local};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

/// Records a run as it happens: the session file in sessions/ that the window and
/// `lifeboat check` read. It is saved at most every 0.7 s, so a fast backup of many
/// small files does not spend its time writing its own progress.
pub struct SessionReporter {
    paths: Paths,
    s: Mutex<Session>,
    last_save: Mutex<Instant>,
    last_cancel_check: Mutex<Instant>,
    cancelled: AtomicBool,
    pub echo: bool,
}

impl SessionReporter {
    /// Opens a new session for `job` and writes it straight away, so the window shows it.
    pub fn start(paths: &Paths, job: &Job, kind: &str, trigger: &str) -> Result<SessionReporter> {
        let s = Session {
            id: new_session_id(),
            job_id: job.id.clone(),
            job_name: job.name.clone(),
            kind: kind.into(),
            trigger: trigger.into(),
            status: ST_RUNNING.into(),
            start: Some(Local::now()),
            pid: std::process::id(),
            scope: paths.scope,
            ..Default::default()
        };
        save_session(paths, &s)?;
        Ok(SessionReporter {
            paths: paths.clone(),
            s: Mutex::new(s),
            last_save: Mutex::new(Instant::now()),
            last_cancel_check: Mutex::new(Instant::now()),
            cancelled: AtomicBool::new(false),
            echo: false,
        })
    }

    /// The session's id, as in sessions/<id>.json.
    pub fn id(&self) -> String {
        self.s.lock().unwrap().id.clone()
    }

    /// Writes the session file now.
    fn save_now(&self) {
        let s = self.s.lock().unwrap().clone();
        let _ = save_session(&self.paths, &s);
        *self.last_save.lock().unwrap() = Instant::now();
    }

    /// Writes the session file if the last write is long enough ago.
    fn maybe_save(&self) {
        if self.last_save.lock().unwrap().elapsed().as_millis() > 700 {
            self.save_now();
        }
    }

    /// Notes which restore point this run made or worked on.
    pub fn set_point(&self, p: &str) {
        self.s.lock().unwrap().point = p.into();
    }

    /// Ends the session with its result and the sentence the window shows for it.
    pub fn finish(&self, status: &str, message: &str) -> Session {
        {
            let mut s = self.s.lock().unwrap();
            s.status = status.into();
            s.message = message.into();
            s.end = Some(Local::now());
            s.progress.current.clear();
            if status == ST_SUCCESS || status == ST_WARNING {
                s.progress.phase = "Finished".into();
            }
        }
        self.save_now();
        clear_cancel(&self.paths, &self.id());
        self.s.lock().unwrap().clone()
    }
}

impl Reporter for SessionReporter {
    fn log(&self, level: Level, msg: &str) {
        if self.echo {
            eprintln!("{} {:5} {msg}", Local::now().format("%H:%M:%S"), format!("{level:?}").to_uppercase());
        }
        {
            let mut s = self.s.lock().unwrap();
            s.log.push(LogLine { t: Local::now(), level, msg: msg.into() });
            if s.log.len() > 20000 {
                s.log.drain(1000..2000);
            }
        }
        self.maybe_save();
    }
    fn progress(&self, f: &mut dyn FnMut(&mut Progress, &mut Stats)) {
        {
            let mut g = self.s.lock().unwrap();
            let s = &mut *g;
            f(&mut s.progress, &mut s.stats);
        }
        self.maybe_save();
    }
    fn cancelled(&self) -> bool {
        if self.cancelled.load(Ordering::Relaxed) {
            return true;
        }
        let mut lc = self.last_cancel_check.lock().unwrap();
        if lc.elapsed().as_millis() > 400 {
            *lc = Instant::now();
            if cancel_requested(&self.paths, &self.s.lock().unwrap().id) || crate::SIGNALLED.load(Ordering::Relaxed) {
                self.cancelled.store(true, Ordering::Relaxed);
                return true;
            }
        }
        false
    }
}

/// One run per job at a time: a backup and a check of the same job would trip over
/// each other's files.
fn job_lock(paths: &Paths, job_id: &str) -> Result<FileLock> {
    FileLock::try_acquire(&paths.data_dir.join("locks").join(format!("{job_id}.lock")))?
        .ok_or_else(|| anyhow!("This job is busy with another run. Wait until it is done or stop it"))
}

/// Held while files are read back, so no clean-up removes them meanwhile.
fn reading_lock(paths: &Paths, job_id: &str) -> std::path::PathBuf {
    paths.data_dir.join("locks").join(format!("{job_id}.reading.lock"))
}

/// True if some process holds the job's run lock.
pub fn job_running(paths: &Paths, job_id: &str) -> bool {
    match FileLock::try_acquire(&paths.data_dir.join("locks").join(format!("{job_id}.lock"))) {
        Ok(Some(_)) => false,
        Ok(None) => true,
        Err(_) => false,
    }
}

/// The settings a run works with, read once at its start. Everything a job does
/// goes through here: the window and the command line only start these.
pub struct Ctx<'a> {
    pub paths: &'a Paths,
    pub cfg: &'a Config,
    pub secrets: &'a Secrets,
    pub echo: bool,
}

impl Ctx<'_> {
    /// Finds a job by id, or by name for people typing commands.
    pub fn job(&self, id: &str) -> Result<&Job> {
        self.cfg.job(id).or_else(|| self.cfg.jobs.iter().find(|j| j.name == id)).ok_or_else(|| anyhow!("no job {id:?}"))
    }

    /// Opens the job's repository to read from it. When its place cannot be reached, the
    /// copy on the second place is used instead.
    fn open_for_reading(&self, job: &Job) -> Result<(dest::DestGuard, Repository, Option<String>)> {
        let first = match self.open_repo(job, false) {
            Ok((g, r)) => return Ok((g, r, None)),
            Err(e) => e,
        };
        let Some(d) = self.cfg.destination(&job.copy_to) else { return Err(first) };
        match self.open_repo(&Job { destination: d.id.clone(), ..job.clone() }, false) {
            Ok((g, r)) => Ok((g, r, Some(format!("{first:#}. The copy on {} is used instead", d.name)))),
            Err(second) => Err(anyhow!("{first:#}. The copy on {} cannot be used either: {second:#}", d.name)),
        }
    }

    /// Brings the second place up to date. A drive that is not plugged in is not an error.
    fn copy_out(&self, job: &Job, repo: &Repository, rep: &dyn Reporter) -> Result<Option<ops::CopyOutcome>> {
        let d = self.cfg.destination(&job.copy_to).ok_or_else(|| anyhow!("The second place was removed. Choose one under Edit"))?;
        if d.kind == DestKind::Removable && dest::connected_drives(d).is_empty() {
            rep.log(Level::Info, &format!("No copy to {}: its drive is not plugged in", d.name));
            return Ok(None);
        }
        let r = dest::acquire(d, self.secrets.get(&Secrets::dest_key(&d.id))).and_then(|g| ops::copy_repository(repo, &g.job_dir(&job.id), rep));
        let err = r.as_ref().err().map(|e| tell(&e)).unwrap_or_default();
        if !r.as_ref().is_err_and(crate::is_cancelled) {
            update_state(self.paths, |s| {
                let st = s.jobs.entry(job.id.clone()).or_default();
                if err.is_empty() {
                    st.last_copy = Some(Local::now());
                }
                st.copy_error = err;
            })?;
        }
        r.map(Some)
    }

    /// Copies the job's repository to its second place now.
    pub fn copy(&self, job_id: &str, trigger: &str) -> Result<Session> {
        let job = self.job(job_id)?.clone();
        self.check_scope(&job)?;
        let _lock = job_lock(self.paths, &job.id)?;
        let mut rep = SessionReporter::start(self.paths, &job, "copy", trigger)?;
        rep.echo = self.echo;
        let res = self.open_repo(&job, false).and_then(|(_g, repo)| self.copy_out(&job, &repo, &rep));
        let (status, msg) = match &res {
            Ok(Some(o)) => (ST_SUCCESS, format!("{} on the second place, {} copied", plural(o.points as i64, "restore point"), human_bytes(o.bytes))),
            Ok(None) => (ST_WARNING, "The second place's drive is not plugged in".into()),
            Err(e) if crate::is_cancelled(e) => (ST_STOPPED, "Stopped by user".into()),
            Err(e) => {
                rep.log(Level::Error, &tell(&e));
                (ST_FAILED, tell(&e))
            }
        };
        Ok(rep.finish(status, &msg))
    }

    /// Reaches the job's place (mounting it if needed) and opens its repository there,
    /// creating it on the first backup. The guard unmounts again when dropped.
    fn open_repo(&self, job: &Job, create: bool) -> Result<(dest::DestGuard, Repository)> {
        let d = self.cfg.destination(&job.destination).ok_or_else(|| anyhow!("The place this job saves to was removed. Choose one under Edit"))?;
        let g = dest::acquire(d, self.secrets.get(&Secrets::dest_key(&d.id)))?;
        let jd = g.job_dir(&job.id);
        let pw = self.secrets.get(&Secrets::job_key(&job.id));
        let mut repo = if Repository::find(&jd)? {
            let r = Repository::open(&jd, pw)?;
            if create && job.encrypted && !r.is_encrypted() {
                bail!("This job is set to encrypt, but its backups in {} are not encrypted. Nothing was written. Make a new job to start an encrypted backup", jd.display());
            }
            r
        } else if create {
            if job.encrypted && pw.is_none() {
                bail!("{}: this job is encrypted but has no saved password. Set it under Edit", crate::repo::ERR_PASSWORD);
            }
            Repository::create(&jd, job.legacy, job.compression.level(), if job.encrypted { pw } else { None })?
        } else {
            bail!("There are no backups of this job in {}", jd.display());
        };
        repo.set_level(job.compression.level());
        Ok((g, repo))
    }

    /// Sources and excludes as the backup sees them.
    pub fn backup_spec(&self, job: &Job, dest_base: Option<&std::path::Path>, force_full: bool) -> BackupSpec {
        let mut excludes = job.excludes.clone();
        let sources = match job.kind {
            JobKind::EntireComputer => util::local_volumes().into_iter().map(|m| m.target).collect(),
            _ => job.sources.clone(),
        };
        if job.kind != JobKind::Files {
            excludes.extend(util::system_excludes());
        }
        if let Some(b) = dest_base {
            excludes.push(b.to_string_lossy().to_string());
        }
        BackupSpec {
            job_id: job.id.clone(),
            job_name: job.name.clone(),
            sources,
            excludes,
            one_file_system: job.kind != JobKind::Files,
            force_full,
            limit_bps: job.limit_mbps as u64 * 1_000_000,
            workers: 0,
        }
    }

    /// Administrator jobs only run with administrator rights, never by accident as a user.
    fn check_scope(&self, job: &Job) -> Result<()> {
        if job.scope == Scope::System && !is_root() {
            bail!("this job runs with administrator rights: start it from the app or with pkexec lifeboat --system");
        }
        Ok(())
    }

    // ------------------------------------------------------------- backup

    /// A whole backup run: hooks, the backup itself, the quick check after it, clean-up of
    /// old restore points, the copy to the second place and the notification. Each step
    /// can fail on its own, and the session says which one did.
    pub fn backup(&self, job_id: &str, trigger: &str, force_full: bool) -> Result<Session> {
        let job = self.job(job_id)?.clone();
        self.check_scope(&job)?;
        let _lock = job_lock(self.paths, &job.id)?;
        let mut rep = SessionReporter::start(self.paths, &job, "backup", trigger)?;
        rep.echo = self.echo;
        let sid = rep.id();
        let now = Local::now();
        let prev = update_state(self.paths, |s| {
            let st = s.jobs.entry(job.id.clone()).or_default();
            let prev = st.clone();
            st.last_run = Some(now);
            st.last_status = ST_RUNNING.into();
            st.last_session = sid.clone();
            st.last_message.clear();
            if trigger == "schedule" {
                st.last_attempt = Some(now);
            }
            prev
        })?;
        rep.log(Level::Info, &format!("{} backup of \"{}\" started ({} trigger)", job.kind.label(), job.name, trigger));
        let env = |status: &str, point: &str| vec![("LIFEBOAT_JOB", job.name.clone()), ("LIFEBOAT_STATUS", status.to_string()), ("LIFEBOAT_POINT", point.to_string())];
        let mut res = hook(&job.run_before, "before", &env("", ""), &rep, true).and_then(|_| self.backup_inner(&job, &rep, &prev, force_full));
        // whatever "before" stopped or locked must be released, so this runs after failures too
        let (hs, hp) = match &res {
            Ok((o, _)) => ("success", o.point_id.as_str()),
            Err(e) if crate::is_cancelled(e) => ("stopped", ""),
            Err(_) => ("failed", ""),
        };
        if let Err(e) = hook(&job.run_after, "after", &env(hs, hp), &rep, false) {
            rep.log(Level::Warn, &tell(&e));
            if let Ok((_, w)) = &mut res {
                *w += 1;
            }
        }
        let (status, msg) = match &res {
            Ok((o, extra_warn)) => {
                let w = o.warnings + extra_warn;
                if w > 0 {
                    (ST_WARNING, format!("Restore point {} created with {}", o.point_id, plural(w, "warning")))
                } else {
                    (ST_SUCCESS, format!("Restore point {} created ({}, {} written)", o.point_id, o.kind, human_bytes(o.stats.bytes_written)))
                }
            }
            Err(e) if crate::is_cancelled(e) => (ST_STOPPED, "Stopped by user".to_string()),
            Err(e) => {
                rep.log(Level::Error, &tell(&e));
                (ST_FAILED, tell(&e))
            }
        };
        let end = Local::now();
        update_state(self.paths, |s| {
            let st = s.jobs.entry(job.id.clone()).or_default();
            st.last_status = status.into();
            st.last_message = msg.clone();
            st.last_end = Some(end);
            if let Ok((o, _)) = &res {
                st.last_success = Some(end);
                if o.kind == "full" {
                    st.last_full = Some(end);
                }
            }
        })?;
        let s = rep.finish(status, &msg);
        prune_sessions(self.paths, self.cfg.settings.keep_sessions);
        Ok(s)
    }

    /// The part of [`Self::backup`] that touches the place: refuse an empty folder where
    /// backups should be, then back up and check.
    fn backup_inner(&self, job: &Job, rep: &SessionReporter, prev: &JobState, force_full: bool) -> Result<(ops::BackupOutcome, i64)> {
        rep.progress(&mut |p, _| p.phase = "Connecting to destination".into());
        // an unmounted disk leaves an empty folder: do not start over in there
        let rotates = self.cfg.destination(&job.destination).is_some_and(|d| d.drives.len() > 1);
        let expected = if force_full || rotates || prev.points_at != job.destination { 0 } else { prev.points.len() };
        let (g, repo) = match self.open_repo(job, expected == 0) {
            Err(e) if expected > 0 && !crate::errors::is_place_failure(&e) && e.to_string().starts_with("There are no backups") => bail!(
                "{e}, but {} should be there. The disk may not be mounted, or the folder was moved or emptied. No backup was written. To start over in that folder, choose More, Read everything again",
                plural(expected as i64, "restore point")
            ),
            r => r?,
        };
        if let Some(d) = &g.drive {
            rep.log(Level::Info, &format!("Using drive {d}"));
        }
        rep.log(
            Level::Info,
            &format!(
                "Repository {} (format {}{}{})",
                repo.dir.display(),
                repo.meta.format,
                if repo.is_encrypted() { ", encrypted" } else { "" },
                if repo.is_legacy() { ", Lifeboat 3 compatible" } else { "" }
            ),
        );
        let full_due = job.full_every_days > 0
            && prev.last_full.map(|t| Local::now() - t > Duration::days(job.full_every_days as i64)).unwrap_or(false);
        if full_due && !force_full {
            rep.log(Level::Info, &format!("Last full backup is older than {} days", job.full_every_days));
        }
        let spec = self.backup_spec(job, Some(&g.base), force_full || full_due);
        if job.kind == JobKind::EntireComputer {
            rep.log(Level::Info, &format!("Volumes: {}", spec.sources.join(", ")));
        }
        let o = ops::backup(&repo, &spec, rep)?;
        rep.set_point(&o.point_id);
        let mut extra_warn = 0;
        if let Some((before, what)) = o.unusual.as_ref().filter(|_| job.guard) {
            extra_warn += 1;
            rep.log(Level::Warn, &format!("Unusual backup: {what}. Restore point {before} is pinned, so retention will not remove it"));
            repo.set_pin(before, Some("Before an unusual change"))?;
        }
        let free = FileLock::try_acquire(&reading_lock(self.paths, &job.id))?;
        if o.missing > 0 {
            rep.log(Level::Info, &format!("No clean-up this time: {} not there, so every older restore point stays", if o.missing == 1 { "a chosen folder was".into() } else { format!("{} chosen folders were", o.missing) }));
        } else if free.is_none() {
            rep.log(Level::Info, "No clean-up this time: files are being restored from this job");
        } else if let Err(e) = ops::apply_retention(&repo, job, rep) {
            if crate::is_cancelled(&e) {
                return Err(e);
            }
            extra_warn += 1;
            rep.log(Level::Warn, &tell(&e));
        }
        drop(free);
        let mut verified = String::new();
        let mut usage = None;
        if job.verify_after != VerifyMode::None {
            match ops::verify(&repo, std::slice::from_ref(&o.point_id), job.verify_after == VerifyMode::Full, rep) {
                Ok(v) => {
                    verified = if v.ok() { "ok".into() } else { "failed".into() };
                    extra_warn += !v.ok() as i64;
                    usage = Some(v.stored);
                }
                Err(e) if crate::is_cancelled(&e) => return Err(e),
                Err(e) => {
                    extra_warn += 1;
                    rep.log(Level::Warn, &format!("The backup is saved, but could not be checked. {e:#}"));
                }
            }
        }
        // scheduled full check of every restore point
        let mut health: Option<(bool, Vec<String>)> = None;
        if job.health_check_days > 0 {
            let due = prev.last_health_check.map(|t| Local::now() - t > Duration::days(job.health_check_days as i64)).unwrap_or(prev.points.len() >= 2);
            if due {
                rep.log(Level::Info, "Scheduled integrity check of all restore points");
                let ids = repo.point_ids()?;
                let v = ops::verify(&repo, &ids, true, rep)?;
                if !v.ok() {
                    extra_warn += 1;
                }
                health = Some((v.ok(), v.bad_points.clone()));
            }
        }
        let rehearsed = if job.rehearse_days > 0
            && prev.last_rehearsal.map(|t| Local::now() - t > Duration::days(job.rehearse_days as i64)).unwrap_or(true)
        {
            let r = ops::rehearse(&repo, &o.point_id, REHEARSE_FILES, REHEARSE_BYTES, rep)?;
            if !r.failed.is_empty() {
                extra_warn += 1;
            }
            Some(r.failed.is_empty())
        } else {
            None
        };
        if !job.copy_to.is_empty() {
            match self.copy_out(job, &repo, rep) {
                Err(e) if crate::is_cancelled(&e) => return Err(e),
                Err(e) => {
                    // the backup itself is fine; the problem shows up in the job's health
                    extra_warn += 1;
                    rep.log(Level::Warn, &format!("Second copy: {e:#}"));
                }
                Ok(_) => {}
            }
        }
        let summaries = refresh_points(&repo, &prev.points, g.drive.as_deref().unwrap_or(""));
        let usage = usage.or_else(|| repo.usage().ok());
        let cap = g.capacity();
        let pid = o.point_id.clone();
        update_state(self.paths, |s| {
            let st = s.jobs.entry(job.id.clone()).or_default();
            st.points = summaries;
            st.points_at = job.destination.clone();
            for p in &mut st.points {
                if p.id == pid && !verified.is_empty() {
                    p.verified = verified.clone();
                }
                if let Some((_, bad)) = &health {
                    p.verified = if bad.contains(&p.id) { "failed".into() } else { "ok".into() };
                }
            }
            if !verified.is_empty() {
                st.last_verify = Some(Local::now());
                st.last_verify_result = verified.clone();
            }
            if let Some((ok, _)) = &health {
                st.last_health_check = Some(Local::now());
                st.last_verify = Some(Local::now());
                st.last_verify_result = if *ok { "ok".into() } else { "failed".into() };
            }
            if let Some(ok) = rehearsed {
                st.last_rehearsal = Some(Local::now());
                st.last_rehearsal_result = if ok { "ok".into() } else { "failed".into() };
            }
            if let Some((_, what)) = o.unusual.as_ref().filter(|_| job.guard) {
                st.unusual = what.clone();
            }
            st.repo_bytes = usage.unwrap_or(st.repo_bytes);
            if let Some(c) = cap {
                st.dest_free = c.free;
                st.dest_total = c.total;
            }
        })?;
        Ok((o, extra_warn))
    }

    // ------------------------------------------------------------- verify

    /// Integrity check of one restore point, or all of them (`point = None`).
    pub fn verify(&self, job_id: &str, point: Option<&str>, full: bool, trigger: &str) -> Result<Session> {
        let job = self.job(job_id)?.clone();
        self.check_scope(&job)?;
        let _lock = job_lock(self.paths, &job.id)?;
        let mut rep = SessionReporter::start(self.paths, &job, "verify", trigger)?;
        rep.echo = self.echo;
        let res = (|| -> Result<ops::VerifyOutcome> {
            rep.progress(&mut |p, _| p.phase = "Connecting to destination".into());
            let (g, repo) = self.open_repo(&job, false)?;
            let ids = match point {
                Some(p) => vec![p.to_string()],
                None => repo.point_ids()?,
            };
            if ids.is_empty() {
                bail!("There are no restore points to check");
            }
            if let Some(p) = point {
                rep.set_point(p);
            }
            let v = ops::verify(&repo, &ids, full, &rep)?;
            let old = load_state(self.paths)?.jobs.get(&job.id).map(|s| s.points.clone()).unwrap_or_default();
            let summaries = refresh_points(&repo, &old, g.drive.as_deref().unwrap_or(""));
            update_state(self.paths, |s| {
                let st = s.jobs.entry(job.id.clone()).or_default();
                st.points = summaries;
                for p in &mut st.points {
                    if ids.contains(&p.id) {
                        p.verified = if v.bad_points.contains(&p.id) { "failed".into() } else { "ok".into() };
                    }
                }
                st.last_verify = Some(Local::now());
                st.last_verify_result = if v.ok() { "ok".into() } else { "failed".into() };
                if point.is_none() && full {
                    st.last_health_check = Some(Local::now());
                }
            })?;
            Ok(v)
        })();
        let (status, msg) = match &res {
            Ok(v) if v.ok() => (ST_SUCCESS, format!("{} checked, {} objects OK", plural(v.points as i64, "restore point"), v.objects)),
            Ok(v) => (ST_FAILED, format!("{} damaged files in {}", v.damaged.len(), plural(v.bad_points.len() as i64, "restore point"))),
            Err(e) if crate::is_cancelled(e) => (ST_STOPPED, "Stopped by user".into()),
            Err(e) => {
                rep.log(Level::Error, &tell(&e));
                (ST_FAILED, tell(&e))
            }
        };
        Ok(rep.finish(status, &msg))
    }

    // ------------------------------------------------------------- rehearsal

    /// Restores a random sample of a point (default: the newest) to a scratch folder.
    pub fn rehearse(&self, job_id: &str, point: Option<&str>, trigger: &str) -> Result<Session> {
        let job = self.job(job_id)?.clone();
        self.check_scope(&job)?;
        let _lock = job_lock(self.paths, &job.id)?;
        let mut rep = SessionReporter::start(self.paths, &job, "rehearse", trigger)?;
        rep.echo = self.echo;
        let res = (|| -> Result<ops::RehearsalOutcome> {
            rep.progress(&mut |p, _| p.phase = "Connecting to destination".into());
            let (_g, repo) = self.open_repo(&job, false)?;
            let id = match point {
                Some(p) => p.to_string(),
                None => repo.point_ids()?.pop().ok_or_else(|| anyhow!("There are no restore points to rehearse with"))?,
            };
            rep.set_point(&id);
            let r = ops::rehearse(&repo, &id, REHEARSE_FILES, REHEARSE_BYTES, &rep)?;
            update_state(self.paths, |s| {
                let st = s.jobs.entry(job.id.clone()).or_default();
                st.last_rehearsal = Some(Local::now());
                st.last_rehearsal_result = if r.failed.is_empty() { "ok".into() } else { "failed".into() };
            })?;
            Ok(r)
        })();
        let (status, msg) = match &res {
            Ok(r) if r.failed.is_empty() => (
                ST_SUCCESS,
                format!("{} restored ({}), {} also matched the originals", plural(r.files as i64, "random file"), human_bytes(r.bytes), r.compared),
            ),
            Ok(r) => (ST_FAILED, format!("{} of {} files could not be restored", r.failed.len(), r.failed.len() + r.files)),
            Err(e) if crate::is_cancelled(e) => (ST_STOPPED, "Stopped by user".into()),
            Err(e) => {
                rep.log(Level::Error, &tell(&e));
                (ST_FAILED, tell(&e))
            }
        };
        Ok(rep.finish(status, &msg))
    }

    // ------------------------------------------------------------- restore

    /// A restore run, holding the job's reading lock so clean-up cannot delete what is
    /// being restored.
    pub fn restore(&self, job_id: &str, point: &str, spec: &RestoreSpec) -> Result<Session> {
        let job = self.job(job_id)?.clone();
        // restoring to the original location of a system job writes system files: root only
        if job.scope == Scope::System && !is_root() {
            bail!("restoring an administrator job needs administrator rights");
        }
        let mut rep = SessionReporter::start(self.paths, &job, "restore", "manual")?;
        rep.echo = self.echo;
        rep.set_point(point);
        let res = (|| -> Result<ops::RestoreOutcome> {
            rep.progress(&mut |p, _| p.phase = "Connecting to destination".into());
            let (_g, repo, note) = self.open_for_reading(&job)?;
            note.iter().for_each(|n| rep.log(Level::Warn, n));
            // a clean-up is quick: wait for it rather than lose files to it
            let _reading = loop {
                if let Some(l) = FileLock::try_shared(&reading_lock(self.paths, &job.id))? {
                    break l;
                }
                if rep.cancelled() {
                    bail!(crate::Cancelled);
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            };
            ops::restore(&repo, point, spec, &rep)
        })();
        let (status, msg) = match &res {
            Ok(o) if o.problems == 0 => (ST_SUCCESS, format!("{} restored ({}), {} skipped", plural(o.files, "file"), human_bytes(o.bytes), o.skipped)),
            Ok(o) => (ST_WARNING, format!("{} restored, {}", plural(o.files, "file"), plural(o.problems, "problem"))),
            Err(e) if crate::is_cancelled(e) => (ST_STOPPED, "Stopped by user".into()),
            Err(e) => {
                rep.log(Level::Error, &tell(&e));
                (ST_FAILED, tell(&e))
            }
        };
        Ok(rep.finish(status, &msg))
    }

    // ------------------------------------------------------------- browse

    /// Re-reads the repository's restore point list into state.json.
    pub fn rescan(&self, job_id: &str) -> Result<Vec<PointSummary>> {
        let job = self.job(job_id)?.clone();
        let (g, repo) = self.open_repo(&job, false)?;
        let old = load_state(self.paths)?.jobs.get(&job.id).map(|s| s.points.clone()).unwrap_or_default();
        let pts = refresh_points(&repo, &old, g.drive.as_deref().unwrap_or(""));
        let usage = repo.usage().ok();
        let cap = g.capacity();
        let p2 = pts.clone();
        update_state(self.paths, |s| {
            let st = s.jobs.entry(job.id.clone()).or_default();
            st.points = p2;
            st.repo_bytes = usage.unwrap_or(st.repo_bytes);
            if let Some(c) = cap {
                st.dest_free = c.free;
                st.dest_total = c.total;
            }
        })?;
        Ok(pts)
    }

    /// Pins a restore point with a note, or unpins it (`None`).
    pub fn pin(&self, job_id: &str, point: &str, note: Option<&str>) -> Result<()> {
        let job = self.job(job_id)?.clone();
        let _lock = job_lock(self.paths, &job.id)?;
        let (g, repo) = self.open_repo(&job, false)?;
        repo.load_manifest(point)?;
        repo.set_pin(point, note)?;
        self.store_points(&job, &g, &repo)
    }

    /// Deletes one restore point and the data only it used. Pinned points are refused.
    pub fn delete_point(&self, job_id: &str, point: &str) -> Result<()> {
        let job = self.job(job_id)?.clone();
        let _lock = job_lock(self.paths, &job.id)?;
        let (g, repo) = self.open_repo(&job, false)?;
        if repo.pins()?.contains_key(point) {
            bail!("This restore point is pinned. Unpin it first");
        }
        if !repo.point_ids()?.iter().any(|p| p == point) {
            bail!("restore point {point} not found");
        }
        let Some(_free) = FileLock::try_acquire(&reading_lock(self.paths, &job.id))? else { bail!("Files are being restored from this job. Delete the restore point when that is done") };
        ops::delete_points(&repo, &[point.to_string()], &ops::MemReporter::default())?;
        self.store_points(&job, &g, &repo)
    }

    /// Remembers the job's restore points and sizes in state.json, so the window can show
    /// them without reaching the place.
    fn store_points(&self, job: &Job, g: &dest::DestGuard, repo: &Repository) -> Result<()> {
        let old = load_state(self.paths)?.jobs.get(&job.id).map(|s| s.points.clone()).unwrap_or_default();
        let pts = refresh_points(repo, &old, g.drive.as_deref().unwrap_or(""));
        let usage = repo.usage().ok();
        update_state(self.paths, |s| {
            let st = s.jobs.entry(job.id.clone()).or_default();
            st.points = pts;
            st.repo_bytes = usage.unwrap_or(st.repo_bytes);
        })
    }

    /// Runs `f` with the job's point ids (oldest first) and a manifest loader.
    pub fn with_manifests<T>(&self, job_id: &str, f: impl FnOnce(&[String], &dyn Fn(&str) -> Result<crate::manifest::Manifest>) -> Result<T>) -> Result<T> {
        let job = self.job(job_id)?.clone();
        let (_g, repo, _) = self.open_for_reading(&job)?;
        f(&repo.point_ids()?, &|id| repo.load_manifest(id))
    }

    /// Writes one file of a restore point into `dir` (to look at it) and returns its path.
    pub fn extract(&self, job_id: &str, point: &str, path: &str, dir: &std::path::Path) -> Result<std::path::PathBuf> {
        let job = self.job(job_id)?.clone();
        let (_g, repo, _) = self.open_for_reading(&job)?;
        let spec = RestoreSpec { paths: vec![path.into()], target: Some(dir.to_string_lossy().into()), conflict: ops::Conflict::Overwrite };
        let rep = ops::MemReporter::default();
        let o = ops::restore(&repo, point, &spec, &rep)?;
        if o.files == 0 {
            bail!("{}", rep.warnings().pop().unwrap_or_else(|| "nothing to open".into()));
        }
        Ok(ops::restore_dest(&spec, path))
    }

    /// The file list of one restore point, for browsing.
    pub fn manifest(&self, job_id: &str, point: &str) -> Result<crate::manifest::Manifest> {
        let job = self.job(job_id)?.clone();
        let (_g, repo, _) = self.open_for_reading(&job)?;
        repo.load_manifest(point).with_context(|| format!("restore point {point}"))
    }
}

// A rehearsal restores a sample, not everything: up to 25 files and 256 MiB, picked
// at random, is enough to prove the data comes back without taking an hour.
const REHEARSE_FILES: usize = 25;
const REHEARSE_BYTES: i64 = 256 << 20;

/// Runs a job's before/after command, with its output in the log: through `sh` on
/// Linux and `cmd` on Windows, so it is written the way that system's users expect.
fn hook(cmd: &str, which: &str, env: &[(&str, String)], rep: &SessionReporter, stoppable: bool) -> Result<()> {
    use std::io::{Read, Seek};
    if cmd.trim().is_empty() {
        return Ok(());
    }
    rep.log(Level::Info, &format!("Running the \"{which}\" command: {cmd}"));
    rep.progress(&mut |p, _| p.phase = format!("Running the \"{which}\" command"));
    let mut out = tempfile::tempfile()?;
    let (shell, flag) = if cfg!(windows) { ("cmd", "/C") } else { ("sh", "-c") };
    let mut child = std::process::Command::new(shell)
        .args([flag, cmd])
        .envs(env.iter().map(|(k, v)| (*k, v.as_str())))
        .stdin(std::process::Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out.try_clone()?)
        .spawn()
        .with_context(|| format!("cannot run the \"{which}\" command"))?;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if stoppable && rep.cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            bail!(crate::Cancelled);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    let mut text = Vec::new();
    out.rewind()?;
    out.take(64 << 10).read_to_end(&mut text)?;
    for l in String::from_utf8_lossy(&text).lines().take(200) {
        rep.log(Level::Info, &format!("  {l}"));
    }
    if !status.success() {
        bail!("The \"{which}\" command failed ({status}){}", if stoppable { ". The backup did not start" } else { "" });
    }
    Ok(())
}

/// A repository found on a destination that no job here uses.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct FoundRepo {
    /// Folder name, which is also the id of the job that wrote it.
    pub id: String,
    pub job_name: String,
    pub hostname: String,
    pub sources: Vec<String>,
    pub points: usize,
    pub newest: String,
    pub encrypted: bool,
    pub legacy: bool,
    /// Why it cannot be read yet (e.g. the password is needed).
    pub problem: String,
}

/// Looks for repositories on a destination: backups of deleted jobs or of another PC.
pub fn find_repositories(d: &Destination, secret: Option<&str>, known: &[String], password: Option<&str>) -> Result<Vec<FoundRepo>> {
    let g = dest::acquire(d, secret)?;
    let mut out = Vec::new();
    for e in std::fs::read_dir(&g.base)?.flatten() {
        let Some(id) = e.file_name().to_str().map(String::from) else { continue };
        let dir = e.path();
        if known.contains(&id) || !Repository::exists(&dir) {
            continue;
        }
        let mut f = FoundRepo { id, ..Default::default() };
        // readable without the password: how many points, and whether one is needed
        f.encrypted = std::fs::read(Repository::meta_path(&dir))
            .ok()
            .and_then(|b| serde_json::from_slice::<crate::repo::RepoMeta>(&b).ok())
            .is_some_and(|m| m.encryption.is_some());
        match Repository::open(&dir, password).and_then(|r| {
            let ids = r.point_ids()?;
            f.points = ids.len();
            f.newest = ids.last().cloned().unwrap_or_default();
            f.legacy = r.is_legacy();
            match ids.last() {
                Some(id) => r.load_manifest(id).map(Some),
                None => Ok(None),
            }
        }) {
            Ok(Some(m)) => (f.job_name, f.hostname, f.sources) = (m.job_name, m.hostname, m.sources),
            Ok(None) => continue, // no restore points: nothing to recover
            Err(e) => f.problem = tell(&e),
        }
        out.push(f);
    }
    out.sort_by(|a, b| b.newest.cmp(&a.newest));
    Ok(out)
}

impl FoundRepo {
    /// A job for this repository. It is manual-only: nothing is written to the old backups
    /// until someone decides to continue them.
    pub fn adopt(&self, dest: &str) -> Job {
        Job {
            id: self.id.clone(),
            name: if self.job_name.is_empty() { format!("Recovered {}", &self.id[..self.id.len().min(6)]) } else { self.job_name.clone() },
            description: if self.hostname.is_empty() { "Recovered from the destination".into() } else { format!("Recovered, written by {}", self.hostname) },
            sources: self.sources.clone(),
            destination: dest.into(),
            schedule: Schedule { mode: ScheduleMode::Manual, ..Default::default() },
            retention: 999,
            encrypted: self.encrypted,
            legacy: self.legacy,
            created: Some(Local::now()),
            ..Default::default()
        }
    }
}

/// Point summaries for the repository's current points, reusing known ones.
pub fn refresh_points(repo: &Repository, known: &[PointSummary], drive: &str) -> Vec<PointSummary> {
    // not being able to look does not mean they are gone
    let Ok(ids) = repo.point_ids() else { return known.to_vec() };
    let mut out = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        if let Some(k) = known.iter().find(|k| &k.id == id) {
            out.push(k.clone());
            continue;
        }
        match repo.load_manifest(id) {
            Ok(m) => out.push(PointSummary {
                id: id.clone(),
                created: m.created,
                kind: if !m.kind.is_empty() {
                    m.kind.clone()
                } else if i == 0 {
                    "full".into()
                } else {
                    "incremental".into()
                },
                files: m.stats.files,
                size: m.total_size(),
                written: m.stats.bytes_written,
                verified: String::new(),
                drive: drive.into(),
                new_files: m.stats.new_files,
                changed_files: m.stats.changed_files,
                removed_files: m.stats.removed,
                ..Default::default()
            }),
            Err(e) if crate::errors::os_error(&e).is_some() => out.push(PointSummary { id: id.clone(), ..Default::default() }),
            Err(_) => out.push(PointSummary { id: id.clone(), verified: "failed".into(), ..Default::default() }),
        }
    }
    if let Ok(pins) = repo.pins() {
        for p in &mut out {
            p.pinned = pins.contains_key(&p.id);
            p.note = pins.get(&p.id).cloned().unwrap_or_default();
        }
    }
    out
}
