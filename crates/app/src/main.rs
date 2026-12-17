//! Lifeboat: backup and recovery for this PC.
//!
//! On Windows the program is built as a window program, so starting it from the Start
//! menu or Task Scheduler never flashes a black console. When it is started from a
//! terminal with a subcommand, it attaches to that terminal so its output still shows.
//!
//! `lifeboat` opens the app (one window per user: a second start brings the first
//! window forward). The subcommands are what the scheduler, pkexec and the app use.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod cli;
mod gui;
mod instance;

use lifeboat_engine::errors::tell;
use clap::{Parser, Subcommand};
use lifeboat_core::request::Request;
use lifeboat_engine::ops::Conflict;

/// The command line. Without a command Lifeboat opens its window.
#[derive(Parser)]
#[command(name = "lifeboat", version, about = "Backup and recovery for this PC")]
struct Cli {
    /// Work on the administrator jobs (/etc/lifeboat); needs root, use pkexec.
    #[arg(long, global = true)]
    system: bool,
    /// Accepted for compatibility with the old launcher; the app always opens a window.
    #[arg(long, hide = true)]
    window: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
    /// backupmgr:// URL from the old launcher (ignored).
    #[arg(hide = true)]
    url: Option<String>,
}

/// The commands. Each one is a thin layer over the same engine the window uses.
#[derive(Subcommand)]
enum Cmd {
    /// Back up a job now.
    Run {
        /// Job id or name
        job: String,
        /// Read every file again (active full).
        #[arg(long)]
        full: bool,
        #[arg(long, default_value = "manual", hide = true)]
        trigger: String,
        #[arg(long, short)]
        quiet: bool,
    },
    /// Run the jobs whose scheduled time has come (used by the scheduler timer).
    RunDue,
    /// Check the integrity of restore points (all of them unless --point).
    Verify {
        job: String,
        #[arg(long)]
        point: Option<String>,
        /// Only check that the data is present with the right size.
        #[arg(long)]
        quick: bool,
    },
    /// Restore files from a restore point.
    Restore {
        job: String,
        point: String,
        /// Path inside the backup to restore (repeatable); default everything.
        #[arg(long = "path")]
        paths: Vec<String>,
        /// Restore into this folder instead of the original location.
        #[arg(long)]
        to: Option<String>,
        #[arg(long)]
        overwrite: bool,
        #[arg(long, conflicts_with = "overwrite")]
        keep_both: bool,
    },
    /// Restore a random sample to a scratch folder and compare it, to prove restores work.
    Rehearse {
        job: String,
        #[arg(long)]
        point: Option<String>,
    },
    /// Bring the job's second place up to date now.
    Copy { job: String },
    /// List restore points (JSON).
    Points {
        job: String,
        /// Read the list from the destination instead of the cache.
        #[arg(long)]
        rescan: bool,
    },
    /// Print a restore point's file list (JSON).
    Manifest { job: String, point: String },
    /// Every version of one file across the restore points.
    History { job: String, path: String },
    /// Find files by name in any restore point, deleted ones first.
    Find { job: String, name: String },
    /// What changed between two restore points.
    Diff { job: String, old: String, new: String },
    /// Keep a restore point whatever the retention says.
    Pin {
        job: String,
        point: String,
        #[arg(long, default_value = "")]
        note: String,
    },
    Unpin { job: String, point: String },
    /// How much a job would back up, and its largest folders.
    Estimate { job: String },
    /// Look for backups of lost jobs or other PCs on a destination (id).
    FindBackups { destination: String },
    /// Pause your scheduled backups.
    Pause {
        /// Hours
        #[arg(default_value_t = 24)]
        hours: i64,
    },
    /// Turn paused backups on again.
    Resume,
    /// Print what you need to recover on a new PC.
    RecoverySheet,
    /// Health of all jobs. Exit status 1 = warnings, 2 = critical.
    Check {
        #[arg(long)]
        json: bool,
        /// Prometheus text format (node-exporter textfile collector).
        #[arg(long)]
        prometheus: bool,
    },
    /// Numbers for Prometheus. Prints them once, or serves them at
    /// http://ADDRESS/metrics with --listen (127.0.0.1:9437 if no address is given).
    Metrics {
        #[arg(long, num_args = 0..=1, default_missing_value = "127.0.0.1:9437")]
        listen: Option<String>,
    },
    /// Stop a running session.
    Stop { session: String },
    /// Install (or --remove) the per-user scheduler timer.
    Scheduler {
        #[arg(long)]
        remove: bool,
    },
    /// Answer a JSON request on stdin (used by the app).
    #[command(hide = true)]
    Request,
    /// Write administrator jobs from JSON on stdin (root, used by the app).
    #[command(hide = true)]
    ApplyConfig,
    /// Print the Lifeboat 3 jobs as JSON for import (root, used by the app).
    #[command(hide = true)]
    ExportLegacy {
        #[arg(default_value = lifeboat_core::system::LEGACY_STATE)]
        file: String,
    },
}

/// Reads the command line and runs it. On Windows the program is a window app, so it
/// first borrows the console it was started from, if any, to print to.
fn main() {
    #[cfg(windows)]
    if std::env::args().len() > 1 {
        use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
    let a = Cli::parse();
    let _ = (a.window, &a.url);
    let res = match a.cmd {
        None => gui::run(),
        Some(Cmd::Run { job, full, trigger, quiet }) => cli::session(a.system, !quiet, |c| c.backup(&job, &trigger, full)),
        Some(Cmd::RunDue) => cli::run_due(a.system),
        Some(Cmd::Verify { job, point, quick }) => cli::session(a.system, true, |c| c.verify(&job, point.as_deref(), !quick, "manual")),
        Some(Cmd::Rehearse { job, point }) => cli::session(a.system, true, |c| c.rehearse(&job, point.as_deref(), "manual")),
        Some(Cmd::Copy { job }) => cli::session(a.system, true, |c| c.copy(&job, "manual")),
        Some(Cmd::Restore { job, point, paths, to, overwrite, keep_both }) => {
            let c = match (overwrite, keep_both) {
                (true, _) => Conflict::Overwrite,
                (_, true) => Conflict::KeepBoth,
                _ => Conflict::Skip,
            };
            cli::restore(a.system, &job, &point, paths, to, c)
        }
        Some(Cmd::Points { job, rescan }) => cli::points(a.system, &job, rescan),
        Some(Cmd::Manifest { job, point }) => cli::ask(a.system, false, Request::Manifest { job, point }),
        Some(Cmd::History { job, path }) => cli::ask(a.system, false, Request::Versions { job, path }),
        Some(Cmd::Find { job, name }) => cli::ask(a.system, false, Request::Find { job, query: name }),
        Some(Cmd::Diff { job, old, new }) => cli::ask(a.system, false, Request::Diff { job, old, new }),
        Some(Cmd::Pin { job, point, note }) => cli::ask(a.system, false, Request::Pin { job, point, note: Some(note) }),
        Some(Cmd::Unpin { job, point }) => cli::ask(a.system, false, Request::Pin { job, point, note: None }),
        Some(Cmd::FindBackups { destination }) => cli::ask(a.system, false, Request::FindRepositories { dest: destination, password: None }),
        Some(Cmd::Request) => cli::request_stdin(a.system),
        Some(Cmd::Estimate { job }) => cli::estimate(a.system, &job),
        Some(Cmd::Pause { hours }) => cli::pause(Some(hours)),
        Some(Cmd::Resume) => cli::pause(None),
        Some(Cmd::RecoverySheet) => cli::recovery_sheet(),
        Some(Cmd::Check { json, prometheus }) => cli::check(json, prometheus),
        Some(Cmd::Metrics { listen }) => cli::metrics(listen.as_deref()),
        Some(Cmd::Stop { session }) => cli::stop(a.system, &session),
        Some(Cmd::Scheduler { remove }) => cli::scheduler(remove),
        Some(Cmd::ApplyConfig) => cli::apply_config(),
        Some(Cmd::ExportLegacy { file }) => cli::export_legacy(&file),
    };
    match res {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("lifeboat: {}", tell(&e));
            std::process::exit(1);
        }
    }
}
