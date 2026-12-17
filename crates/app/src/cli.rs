//! The command line: what the scheduler, pkexec, scripts and the window itself run.
//! Output formats and exit codes of the Lifeboat 4 commands are unchanged.

use lifeboat_engine::errors::tell;
use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Local};
use lifeboat_core::request::{self, Request, Response};
use lifeboat_core::{edit, recovery, system};
use lifeboat_engine::conditions;
use lifeboat_engine::health::{self, HealthLevel};
use lifeboat_engine::history::ChangeKind;
use lifeboat_engine::model::*;
use lifeboat_engine::ops::{self, Conflict, RestoreSpec};
use lifeboat_engine::runner::{job_running, Ctx};
use lifeboat_engine::schedule;
use lifeboat_engine::store::{self, is_root, Paths, Secrets, Session};
use serde::Serialize;
use std::io::Read;

/// The folders for user jobs, or with --system for administrator jobs.
pub fn paths(system: bool) -> Paths {
    Paths::for_scope(if system { Scope::System } else { Scope::User })
}

/// Ctrl+C or a stop request ends a running job cleanly: what is copied stays for the
/// next run, but no restore point is written for a half-finished backup.
fn install_signal_handlers() {
    lifeboat_engine::sys::on_stop_request(&lifeboat_engine::SIGNALLED);
}

/// Settings and passwords, read once for one command.
struct Loaded {
    paths: Paths,
    cfg: Config,
    secrets: Secrets,
}

impl Loaded {
    /// What the runner needs; `echo` prints the log to the terminal as well.
    fn ctx(&self, echo: bool) -> Ctx<'_> {
        Ctx { paths: &self.paths, cfg: &self.cfg, secrets: &self.secrets, echo }
    }
}

/// Reads the settings. --system without root fails here, before anything else happens.
fn load(system: bool) -> Result<Loaded> {
    let paths = paths(system);
    if system && !is_root() {
        bail!("--system needs administrator rights: run it with pkexec");
    }
    paths.ensure()?;
    let cfg = store::load_config(&paths)?;
    let secrets = store::load_secrets(&paths)?;
    Ok(Loaded { paths, cfg, secrets })
}

/// Runs a job as a session, reports it and turns the result into an exit code.
pub fn session(system: bool, echo: bool, f: impl FnOnce(&Ctx) -> Result<Session>) -> Result<i32> {
    install_signal_handlers();
    let l = load(system)?;
    let s = f(&l.ctx(echo))?;
    if s.kind != "restore" {
        system::notify_session(&l.cfg, &s);
    }
    println!("{}: {} ({})", s.status, s.message, s.id);
    Ok(match s.status.as_str() {
        store::ST_SUCCESS | store::ST_WARNING => 0,
        store::ST_STOPPED => 3,
        _ => 1,
    })
}

/// `lifeboat restore`: puts files back from a restore point.
pub fn restore(system: bool, job: &str, point: &str, paths: Vec<String>, to: Option<String>, conflict: Conflict) -> Result<i32> {
    let target = to.map(|t| std::path::absolute(t).map(|p| p.to_string_lossy().to_string())).transpose()?;
    session(system, true, |c| c.restore(job, point, &RestoreSpec { paths, target, conflict }))
}

/// `lifeboat points`: lists a job's restore points.
pub fn points(system: bool, job: &str, rescan: bool) -> Result<i32> {
    let l = load(system)?;
    let id = l.ctx(false).job(job)?.id.clone();
    let pts = if rescan { l.ctx(false).rescan(&id)? } else { store::load_state(&l.paths)?.jobs.remove(&id).map(|s| s.points).unwrap_or_default() };
    println!("{}", serde_json::to_string_pretty(&pts)?);
    Ok(0)
}

/// Answers one request; for people as text, for programs as JSON.
pub fn ask(system: bool, json: bool, req: Request) -> Result<i32> {
    load(system)?; // checks the rights
    let r = request::execute(&paths(system), &req)?;
    if json {
        serde_json::to_writer(std::io::stdout().lock(), &r)?;
        return Ok(0);
    }
    let day = |id: &str| lifeboat_engine::retention::point_time(id).map(|t| t.format("%Y-%m-%d %H:%M").to_string()).unwrap_or_else(|| id.into());
    match r {
        Response::Done => println!("done"),
        Response::Manifest(m) => serde_json::to_writer(std::io::stdout().lock(), &m)?,
        Response::Versions(v) => {
            if v.is_empty() {
                bail!("no restore point has this file (give its full path)");
            }
            for x in v {
                println!("{}  {:>10}  in {:<3} points{}", x.point, human_bytes(x.size), x.points, if x.then_deleted { "  deleted afterwards" } else { "" });
            }
        }
        Response::Found(v) => v.iter().for_each(|f| println!("{}  {:>10}  {}{}", f.point, human_bytes(f.size), f.path, if f.in_latest { "" } else { "  (deleted since)" })),
        Response::Diff(d) => {
            for c in &d.changes {
                println!("{} {:>10}  {}", match c.kind { ChangeKind::Added => '+', ChangeKind::Changed => '~', ChangeKind::Removed => '-' }, human_bytes(c.size), c.path);
            }
            println!("{} added, {} changed, {} removed", d.added, d.changed, d.removed);
        }
        Response::Repositories(v) => {
            for f in v {
                println!("{}  {:<28} {:>3} points, newest {}  {}", f.id, if f.job_name.is_empty() { "?" } else { &f.job_name }, f.points, day(&f.newest), f.problem);
            }
        }
    }
    Ok(0)
}

/// The helper side of `request::call` for administrator jobs.
pub fn request_stdin(system: bool) -> Result<i32> {
    let mut b = Vec::new();
    std::io::stdin().read_to_end(&mut b)?;
    ask(system, true, serde_json::from_slice(&b)?)
}

/// `lifeboat stop`: asks a run to stop, through the cancel file and, on Linux, a signal.
pub fn stop(system: bool, session: &str) -> Result<i32> {
    let p = paths(system);
    store::request_cancel(&p, session)?;
    if let Ok(s) = store::load_session(&p, session) {
        if s.pid != 0 && !system && s.status == store::ST_RUNNING && !s.is_stale() {
            lifeboat_engine::sys::ask_to_stop(s.pid);
        }
    }
    println!("stop requested");
    Ok(0)
}

/// Runs every job whose scheduled time has come, one after another. Called every few
/// minutes by lifeboat-scheduler.timer (user jobs) and lifeboat-system.timer (root).
pub fn run_due(system: bool) -> Result<i32> {
    install_signal_handlers();
    let l = load(system)?;
    let state = store::load_state(&l.paths)?;
    let mut rc = 0;
    let legacy_active = l.cfg.jobs.iter().any(|j| j.legacy) && system::legacy_service_active();
    for job in &l.cfg.jobs {
        if lifeboat_engine::SIGNALLED.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        let st = state.jobs.get(&job.id).cloned().unwrap_or_default();
        if !schedule::is_due(job, &st, Local::now()) || job_running(&l.paths, &job.id) {
            continue;
        }
        if job.legacy && legacy_active {
            eprintln!("{}: skipped, the Lifeboat 3 service (backupmgr.service) still runs this job", job.name);
            continue;
        }
        if let Some(why) = conditions::waiting_for(job, l.cfg.destination(&job.destination), &l.cfg.settings, Local::now()) {
            eprintln!("{}: {why}", job.name);
            continue;
        }
        eprintln!("{}: starting scheduled backup", job.name);
        match l.ctx(false).backup(&job.id, "schedule", false) {
            Ok(s) => {
                eprintln!("{}: {} - {}", job.name, s.status, s.message);
                if s.status == store::ST_FAILED {
                    rc = 1;
                }
                system::notify_session(&l.cfg, &s);
            }
            Err(e) => {
                eprintln!("{}: {}", job.name, tell(&e));
                rc = 1;
            }
        }
    }
    if !system {
        system::notify_health();
    }
    Ok(rc)
}

// ------------------------------------------------------------------ health

/// What `check --json` prints.
#[derive(Serialize)]
struct CheckOut {
    level: HealthLevel,
    jobs: Vec<health::JobHealth>,
}

/// `lifeboat check`: how every job stands. Exits with 0 when all is well, 1 for a
/// warning and 2 when something is at risk, so a script or a monitoring agent can act
/// on it without reading the text.
pub fn check(json: bool, prometheus: bool) -> Result<i32> {
    let now = Local::now();
    let jobs = system::all_jobs();
    if prometheus {
        print!("{}", health::prometheus(&jobs, now));
        return Ok(0);
    }
    let hs: Vec<health::JobHealth> = jobs.iter().map(|(j, s, set)| health::evaluate_with(j, s, set, now)).collect();
    let level = hs.iter().map(|h| h.level).max().unwrap_or(HealthLevel::Unknown);
    if json {
        println!("{}", serde_json::to_string_pretty(&CheckOut { level, jobs: hs })?);
    } else {
        if hs.is_empty() {
            println!("No backup jobs configured.");
        }
        for h in &hs {
            println!(
                "{:<28} {:<18} points: {:<3} last success: {:<16} next: {}",
                h.job_name,
                h.level.label(),
                h.points,
                h.last_success.map(|t| human_age(t, now)).unwrap_or_else(|| "never".into()),
                h.next_run.map(|t| t.format("%a %d %b %H:%M").to_string()).unwrap_or_else(|| "-".into())
            );
            for i in &h.issues {
                println!("    - {}", i.text);
            }
        }
    }
    Ok(match level {
        HealthLevel::Ok | HealthLevel::Unknown => 0,
        HealthLevel::Warning => 1,
        HealthLevel::Critical => 2,
    })
}

// ------------------------------------------------------------------ metrics

/// The page `lifeboat metrics` serves, built fresh for every scrape.
fn metrics_page() -> String {
    let (jobs, places) = system::metric_facts();
    lifeboat_engine::metrics::render(&jobs, &places, Local::now())
}

/// `lifeboat metrics`: print the page once, or keep answering Prometheus.
///
/// The server is deliberately tiny: one request at a time, GET only, nothing to
/// configure. The page is built from the files on every request, so it is always as
/// fresh as the window. It holds job names and sizes, never paths or passwords.
pub fn metrics(listen: Option<&str>) -> Result<i32> {
    use std::io::{BufRead, BufReader, Write};
    let Some(addr) = listen else {
        print!("{}", metrics_page());
        return Ok(0);
    };
    let server = std::net::TcpListener::bind(addr).map_err(|e| anyhow!("Cannot listen on {addr}: {}", lifeboat_engine::errors::reason(&e)))?;
    eprintln!("Lifeboat metrics on http://{addr}/metrics");
    for conn in server.incoming() {
        let Ok(mut conn) = conn else { continue };
        // a client that connects and says nothing must not block everyone else
        let _ = conn.set_read_timeout(Some(std::time::Duration::from_secs(5)));
        let mut line = String::new();
        if BufReader::new(&conn).read_line(&mut line).is_err() {
            continue;
        }
        let path = line.split_whitespace().nth(1).unwrap_or("");
        let (status, kind, body) = match (line.split_whitespace().next(), path) {
            (Some("GET"), "/metrics") => ("200 OK", "text/plain; version=0.0.4; charset=utf-8", metrics_page()),
            (Some("GET"), "/") => ("200 OK", "text/html; charset=utf-8", "<p>Lifeboat metrics: <a href=\"/metrics\">/metrics</a></p>\n".to_string()),
            (Some("GET"), _) => ("404 Not Found", "text/plain", "not found\n".to_string()),
            _ => ("405 Method Not Allowed", "text/plain", "only GET\n".to_string()),
        };
        let _ = write!(conn, "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    }
    Ok(0)
}

// ------------------------------------------------------------------ the rest

/// `lifeboat estimate`: how big a job's backup would be.
pub fn estimate(system: bool, job: &str) -> Result<i32> {
    let l = load(system)?;
    let ctx = l.ctx(false);
    let e = ops::estimate(&ctx.backup_spec(ctx.job(job)?, None, false), &|| false)?;
    println!("{} files, {}", e.files, human_bytes(e.bytes));
    for (p, n) in &e.largest {
        println!("{:>10}  {p}", human_bytes(*n));
    }
    for p in &e.missing {
        println!("   missing  {p}");
    }
    Ok(0)
}

/// `lifeboat pause`: holds scheduled runs for a while, or resumes them.
pub fn pause(hours: Option<i64>) -> Result<i32> {
    let until: Option<DateTime<Local>> = match hours {
        Some(h) if !(1..=24 * 31).contains(&h) => return Err(anyhow!("pause for 1 to 744 hours")),
        h => h.map(|h| Local::now() + chrono::Duration::hours(h)),
    };
    let mut s = store::load_config(&Paths::user())?.settings;
    s.paused_until = until;
    edit::apply(edit::Edit::Settings(s))?;
    println!("{}", until.map(|t| format!("Scheduled backups paused until {}", t.format("%a %d %b %H:%M"))).unwrap_or_else(|| "Scheduled backups are on".into()));
    Ok(0)
}

/// `lifeboat recovery-sheet`: prints the recovery sheet.
pub fn recovery_sheet() -> Result<i32> {
    let (u, s) = (store::load_config(&Paths::user())?, store::load_config(&Paths::system()).unwrap_or_default());
    let jobs: Vec<_> = [&u, &s].iter().flat_map(|c| c.jobs.iter().map(|j| (j, c.destination(&j.destination)))).collect();
    print!("{}", recovery::sheet(&jobs));
    Ok(0)
}

/// `lifeboat --system apply-config`: takes new administrator settings from the window,
/// on standard input. This is the only way the window changes /etc/lifeboat.
pub fn apply_config() -> Result<i32> {
    let mut b = Vec::new();
    std::io::stdin().read_to_end(&mut b)?;
    println!("saved {} administrator jobs", edit::apply_system(serde_json::from_slice(&b)?)?);
    Ok(0)
}

/// Reads a Lifeboat 3 state file and prints what would be imported.
pub fn export_legacy(file: &str) -> Result<i32> {
    println!("{}", serde_json::to_string(&edit::export_legacy(file)?)?);
    Ok(0)
}

/// `lifeboat scheduler`: adds or removes the timer that runs due jobs.
pub fn scheduler(remove: bool) -> Result<i32> {
    println!("{}", system::install_scheduler(remove)?);
    Ok(0)
}
