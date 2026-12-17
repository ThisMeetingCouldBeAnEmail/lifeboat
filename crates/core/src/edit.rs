//! Changing jobs, places and settings. Every edit starts from the configuration on disk,
//! not from what a window last saw, and administrator changes go through pkexec.
//!
//! When something moves between the user's and the administrator's configuration it is
//! written to its new home first: a refused password never loses a job.

use crate::{launch, sandboxed, system};
use anyhow::{anyhow, bail, Context, Result};
use lifeboat_engine::model::*;
use lifeboat_engine::runner::FoundRepo;
use lifeboat_engine::store::{self, is_root, FileLock, JobState, Paths, Secrets};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A change the user made in the window. Every change to settings goes through
/// [`apply`], so a user job and an administrator job are changed the same way.
#[derive(Clone, Debug)]
pub enum Edit {
    /// Adds or replaces a job, optionally with its encryption password and a new place.
    SaveJob { job: Job, password: Option<String>, new_place: Option<(Destination, String)> },
    DeleteJob(String),
    /// `None` keeps the stored password.
    SavePlace { place: Destination, secret: Option<String> },
    DeletePlace(String),
    Settings(Settings),
    /// Makes a job for backups found on a place.
    Adopt { found: FoundRepo, place: String, password: Option<String> },
}

/// What goes to `pkexec lifeboat --system apply-config` on stdin.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SystemUpdate {
    pub config: Config,
    /// key -> value; an empty value removes the secret
    pub secrets: BTreeMap<String, String>,
    /// Imported job state (Lifeboat 3 import).
    pub states: BTreeMap<String, JobState>,
}

/// Replaces the job with the same id, or adds it.
fn put_job(cfg: &mut Config, job: Job) {
    match cfg.job_mut(&job.id) {
        Some(x) => *x = job,
        None => cfg.jobs.push(job),
    }
}

/// Replaces the place with the same id, or adds it.
fn put_place(cfg: &mut Config, d: Destination) {
    match cfg.destinations.iter_mut().find(|x| x.id == d.id) {
        Some(x) => *x = d,
        None => cfg.destinations.push(d),
    }
}

/// Changes the user's settings under the state lock, so a run that finishes at the
/// same moment cannot write over the change.
fn edit_user<T>(f: impl FnOnce(&mut Config, &mut Secrets) -> Result<T>) -> Result<T> {
    let p = Paths::user();
    p.ensure()?;
    let _l = FileLock::acquire(&p.data_dir.join("config.lock"))?;
    let (mut cfg, mut sec) = (store::load_config(&p)?, store::load_secrets(&p)?);
    let r = f(&mut cfg, &mut sec)?;
    store::save_secrets(&p, &sec)?;
    store::save_config(&p, &cfg)?;
    Ok(r)
}

/// Hands new administrator settings to `pkexec lifeboat --system apply-config`. The
/// window never writes /etc itself; the one root process it starts does.
pub fn send_system(up: &SystemUpdate) -> Result<()> {
    launch::capture(Scope::System, &["apply-config"], Some(serde_json::to_vec(up)?)).map(|_| ())
}

/// Changes the administrator settings: read them, change the copy, send it back.
fn edit_system(f: impl FnOnce(&mut Config, &mut BTreeMap<String, String>) -> Result<()>) -> Result<()> {
    let mut up = SystemUpdate { config: store::load_config(&Paths::system())?, ..Default::default() };
    f(&mut up.config, &mut up.secrets)?;
    send_system(&up)
}

/// The user's settings and passwords, read fresh from disk.
fn user_cfg() -> Result<(Config, Secrets)> {
    let p = Paths::user();
    Ok((store::load_config(&p)?, store::load_secrets(&p)?))
}

/// Applies an edit and says what happened. Blocks (pkexec may ask for a password).
pub fn apply(edit: Edit) -> Result<String> {
    match edit {
        Edit::SaveJob { job, password, new_place } => save_job(job, password, new_place),
        Edit::DeleteJob(id) => {
            let (ucfg, _) = user_cfg()?;
            if let Some(j) = ucfg.job(&id) {
                let name = j.name.clone();
                edit_user(|c, s| {
                    c.jobs.retain(|x| x.id != id);
                    s.set(&Secrets::job_key(&id), "");
                    Ok(())
                })?;
                return Ok(format!("\"{name}\" deleted. Its restore points are still on the destination"));
            }
            edit_system(|c, _| {
                c.jobs.retain(|x| x.id != id);
                Ok(())
            })?;
            Ok("Job deleted. Its restore points are still on the destination".into())
        }
        Edit::SavePlace { place, secret } => {
            let key = Secrets::dest_key(&place.id);
            let name = place.name.clone();
            if place.scope == Scope::System {
                edit_system(|c, s| {
                    put_place(c, place);
                    s.extend(secret.map(|v| (key, v)));
                    Ok(())
                })?;
            } else {
                edit_user(|c, s| {
                    put_place(c, place);
                    secret.iter().for_each(|v| s.set(&key, v));
                    Ok(())
                })?;
            }
            Ok(format!("\"{name}\" saved"))
        }
        Edit::DeletePlace(id) => {
            let (ucfg, _) = user_cfg()?;
            let scfg = store::load_config(&Paths::system()).unwrap_or_default();
            if ucfg.jobs.iter().chain(&scfg.jobs).any(|j| j.destination == id || j.copy_to == id) {
                bail!("A backup job still uses this place. Change or delete the job first");
            }
            if scfg.destination(&id).is_some() {
                edit_system(|c, _| {
                    c.destinations.retain(|d| d.id != id);
                    Ok(())
                })?;
            }
            edit_user(|c, s| {
                c.destinations.retain(|d| d.id != id);
                s.set(&Secrets::dest_key(&id), "");
                Ok(())
            })?;
            Ok("Place removed. Backups stored there were not touched".into())
        }
        Edit::Settings(s) => {
            edit_user(|c, _| {
                c.settings = s;
                Ok(())
            })?;
            Ok(String::new())
        }
        Edit::Adopt { found, place, password } => {
            if !found.problem.is_empty() {
                bail!("{}", found.problem);
            }
            let job = found.adopt(&place);
            let (id, mut name) = (job.id.clone(), job.name.clone());
            edit_user(|c, s| {
                if c.destination(&place).is_none() {
                    bail!("This place only exists for administrator jobs. Save it for your own jobs first");
                }
                let mut job = job;
                if c.jobs.iter().any(|j| j.name == job.name) {
                    job.name = format!("{} (recovered)", job.name);
                    name = job.name.clone();
                }
                password.iter().for_each(|p| s.set(&Secrets::job_key(&id), p));
                put_job(c, job);
                Ok(())
            })?;
            crate::request::execute(&Paths::user(), &crate::request::Request::Rescan { job: id })?;
            Ok(format!("\"{name}\" is back, with {}", plural(found.points as i64, "restore point")))
        }
    }
}

/// Saves a job from the editor, with its password and a place made in the same dialog.
fn save_job(job: Job, password: Option<String>, new_place: Option<(Destination, String)>) -> Result<String> {
    let (id, name) = (job.id.clone(), job.name.clone());
    let (ucfg, usec) = user_cfg()?;
    let scfg = store::load_config(&Paths::system()).unwrap_or_default();
    // both places must exist in the same configuration as the job
    let missing = |own: &Config, other: &Config| -> Result<Vec<Destination>> {
        let mut out = Vec::new();
        for id in [&job.destination, &job.copy_to] {
            if let Some((d, _)) = new_place.as_ref().filter(|(d, _)| &d.id == id) {
                out.push(d.clone());
            } else if own.destination(id).is_none() && !(id.is_empty() && *id == job.copy_to) {
                out.push(other.destination(id).cloned().ok_or_else(|| anyhow!("Choose where to keep the backups"))?);
            }
        }
        Ok(out)
    };
    if !job.copy_to.is_empty() && job.copy_to == job.destination {
        bail!("The second copy must go to another place than the first");
    }
    if job.scope == Scope::System {
        let places = missing(&scfg, &ucfg)?;
        edit_system(|c, s| {
            for d in places {
                let key = Secrets::dest_key(&d.id);
                let secret = new_place.as_ref().filter(|(n, _)| n.id == d.id).map(|(_, s)| s.clone()).or_else(|| usec.get(&key).map(String::from));
                s.extend(secret.map(|v| (key, v)));
                put_place(c, Destination { scope: Scope::System, ..d });
            }
            let pw = password.or_else(|| usec.get(&Secrets::job_key(&id)).map(String::from));
            s.extend(pw.map(|p| (Secrets::job_key(&id), p)));
            put_job(c, job);
            Ok(())
        })?;
        if ucfg.job(&id).is_some() {
            edit_user(|c, s| {
                c.jobs.retain(|x| x.id != id);
                s.set(&Secrets::job_key(&id), "");
                Ok(())
            })?;
        }
        return Ok(format!("\"{name}\" saved"));
    }
    let places = missing(&ucfg, &scfg)?;
    let scheduled = job.enabled && job.schedule.mode != ScheduleMode::Manual;
    edit_user(|c, s| {
        for d in places {
            if let Some((_, secret)) = new_place.as_ref().filter(|(n, _)| n.id == d.id) {
                s.set(&Secrets::dest_key(&d.id), secret);
            }
            put_place(c, Destination { scope: Scope::User, ..d });
        }
        password.iter().for_each(|p| s.set(&Secrets::job_key(&id), p));
        put_job(c, job);
        Ok(())
    })?;
    if scfg.job(&id).is_some() {
        edit_system(|c, _| {
            c.jobs.retain(|x| x.id != id);
            Ok(())
        })
        .context("The job is saved for your user, but the administrator copy of it could not be removed, so it would run twice")?;
    }
    if scheduled && !sandboxed() && !system::scheduler_installed() {
        system::install_scheduler(false).context("The job is saved, but the scheduler could not be switched on, so it only runs by hand")?;
        return Ok(format!("\"{name}\" saved, and the scheduler is on"));
    }
    Ok(format!("\"{name}\" saved"))
}

/// Writes the administrator configuration (root side of [`send_system`]).
pub fn apply_system(up: SystemUpdate) -> Result<usize> {
    if !is_root() {
        bail!("apply-config must run as root (pkexec)");
    }
    let p = Paths::system();
    p.ensure()?;
    let mut cfg = up.config;
    for j in &mut cfg.jobs {
        j.scope = Scope::System;
        if j.id.is_empty() || j.name.trim().is_empty() {
            bail!("A job needs a name");
        }
        for s in &j.sources {
            if !lifeboat_engine::sys::is_absolute(s) {
                bail!("\"{}\": the folder {s:?} must be a full path starting with /", j.name);
            }
        }
    }
    store::save_config(&p, &cfg)?;
    let mut sec = store::load_secrets(&p)?;
    // drop secrets of things that no longer exist
    sec.values.retain(|k, _| {
        k.strip_prefix("dest:").map(|id| cfg.destination(id).is_some()).or_else(|| k.strip_prefix("job:").map(|id| cfg.job(id).is_some())).unwrap_or(true)
    });
    for (k, v) in &up.secrets {
        sec.set(k, v);
    }
    store::save_secrets(&p, &sec)?;
    if !up.states.is_empty() {
        store::update_state(&p, |s| {
            for (k, v) in &up.states {
                s.jobs.entry(k.clone()).or_insert_with(|| v.clone());
            }
        })?;
    }
    Ok(cfg.jobs.len())
}

/// Reads the Lifeboat 3 state (root only) for review before [`import_legacy`].
pub fn export_legacy(file: &str) -> Result<SystemUpdate> {
    let b = std::fs::read(file).with_context(|| format!("read {file}"))?;
    let imp = lifeboat_engine::legacy::import_state(&b)?;
    Ok(SystemUpdate { config: Config { jobs: imp.jobs, destinations: imp.destinations, ..Default::default() }, secrets: imp.secrets.values, states: imp.states })
}

/// Reads and imports the Lifeboat 3 jobs. They stay administrator jobs in the old format.
pub fn import_legacy() -> Result<String> {
    let up: SystemUpdate = serde_json::from_slice(&launch::capture(Scope::System, &["export-legacy"], None)?)?;
    let n = up.config.jobs.len();
    let mut config = store::load_config(&Paths::system())?;
    let imp = lifeboat_engine::legacy::Imported {
        jobs: up.config.jobs,
        destinations: up.config.destinations,
        secrets: Secrets { values: up.secrets.clone() },
        states: up.states.clone(),
    };
    lifeboat_engine::legacy::merge(&mut config, &imp);
    send_system(&SystemUpdate { config, secrets: up.secrets, states: up.states })?;
    Ok(format!("{} imported from Lifeboat 3", plural(n as i64, "job")))
}
