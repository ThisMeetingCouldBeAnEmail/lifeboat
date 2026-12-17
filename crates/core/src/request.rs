//! Short questions and changes about restore points: one typed protocol, whoever owns the
//! job. The user's jobs are answered in this process; administrator jobs by the same code
//! running as root behind `pkexec lifeboat --system request` (JSON on stdin and stdout).

use crate::launch;
use anyhow::{bail, Result};
use lifeboat_engine::history::{self, Diff, Found, Version};
use lifeboat_engine::manifest::Manifest;
use lifeboat_engine::model::*;
use lifeboat_engine::runner::{self, Ctx, FoundRepo};
use lifeboat_engine::store::{self, Paths, Secrets};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A question the window asks in the background, so reading a big restore point or
/// searching history never freezes the window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// The file list of a restore point.
    Manifest { job: String, point: String },
    /// Every version of one file.
    Versions { job: String, path: String },
    /// Files by name in any restore point.
    Find { job: String, query: String },
    /// What changed between two points.
    Diff { job: String, old: String, new: String },
    /// Pin with a note, or unpin.
    Pin { job: String, point: String, note: Option<String> },
    DeletePoint { job: String, point: String },
    /// Read the restore point list from the destination again.
    Rescan { job: String },
    /// "I know about the unusual backup."
    Acknowledge { job: String },
    /// Repositories on a destination that belong to no job here.
    FindRepositories { dest: String, password: Option<String> },
}

/// The answer to a [`Request`].
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Response {
    Done,
    Manifest(Manifest),
    Versions(Vec<Version>),
    Found(Vec<Found>),
    Diff(Diff),
    Repositories(Vec<FoundRepo>),
}

// Enough results to find a file, few enough to show at once.
const FIND_LIMIT: usize = 500;
const DIFF_LIMIT: usize = 2000;

/// Answers a request in this process.
pub fn execute(paths: &Paths, req: &Request) -> Result<Response> {
    let cfg = store::load_config(paths)?;
    let secrets = store::load_secrets(paths)?;
    let ctx = Ctx { paths, cfg: &cfg, secrets: &secrets, echo: false };
    Ok(match req {
        Request::Manifest { job, point } => Response::Manifest(ctx.manifest(job, point)?),
        Request::Versions { job, path } => Response::Versions(ctx.with_manifests(job, |ids, load| history::versions(ids, path, load))?),
        Request::Find { job, query } => Response::Found(ctx.with_manifests(job, |ids, load| history::find(ids, query, FIND_LIMIT, load))?),
        Request::Diff { job, old, new } => Response::Diff(ctx.with_manifests(job, |_, load| Ok(history::diff(&load(old)?, &load(new)?, DIFF_LIMIT)))?),
        Request::Pin { job, point, note } => {
            ctx.pin(job, point, note.as_deref())?;
            Response::Done
        }
        Request::DeletePoint { job, point } => {
            ctx.delete_point(job, point)?;
            Response::Done
        }
        Request::Rescan { job } => {
            ctx.rescan(job)?;
            Response::Done
        }
        Request::Acknowledge { job } => {
            let id = ctx.job(job)?.id.clone();
            store::update_state(paths, |s| s.jobs.entry(id).or_default().unusual.clear())?;
            Response::Done
        }
        Request::FindRepositories { dest, password } => {
            let Some(d) = cfg.destination(dest) else { bail!("This place was removed in the meantime") };
            let known: Vec<String> = cfg.jobs.iter().map(|j| j.id.clone()).collect();
            Response::Repositories(runner::find_repositories(d, secrets.get(&Secrets::dest_key(&d.id)), &known, password.as_deref())?)
        }
    })
}

/// Answers a request with the rights of `scope`. Blocks; call it off the UI thread.
pub fn call(scope: Scope, req: &Request) -> Result<Response> {
    if scope == Scope::User {
        return execute(&Paths::user(), req);
    }
    let out = launch::capture(scope, &["request"], Some(serde_json::to_vec(req)?))?;
    serde_json::from_slice(&out).map_err(|_| anyhow::anyhow!("The administrator part of Lifeboat ({}) gave an answer this version does not understand. Both parts must have the same version: run sudo dist/install.sh", crate::system::SYSTEM_EXE))
}

/// Puts one file of a restore point in a private, read-only place to look at it.
pub fn preview(job: &Job, point: &str, path: &str) -> Result<PathBuf> {
    if job.scope == Scope::System {
        bail!("Files of administrator jobs cannot be opened directly. Restore the file to a folder first");
    }
    let p = Paths::user();
    let (cfg, secrets) = (store::load_config(&p)?, store::load_secrets(&p)?);
    let dir = p.data_dir.join("preview").join(point);
    std::fs::create_dir_all(&dir)?;
    let f = Ctx { paths: &p, cfg: &cfg, secrets: &secrets, echo: false }.extract(&job.id, point, path, &dir)?;
    // not executable, and not editable: changes here would be lost
    lifeboat_engine::sys::set_mode(&f, 0o400)?;
    Ok(f)
}

/// Removes what [`preview`] left behind.
pub fn clear_previews() {
    let _ = std::fs::remove_dir_all(Paths::user().data_dir.join("preview"));
}
