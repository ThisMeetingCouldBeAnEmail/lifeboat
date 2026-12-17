//! Starting Lifeboat processes. Backups, checks and restores always run as their own
//! process, so closing the window never interrupts one; administrator jobs go through pkexec.

use crate::system::SYSTEM_EXE;
use anyhow::{bail, Result};
use lifeboat_engine::model::Scope;
use lifeboat_engine::ops::Conflict;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Long work on a job, followed through its session file.
#[derive(Clone, Debug, PartialEq)]
pub enum Task {
    Backup { full: bool },
    Verify { point: Option<String>, full: bool },
    Rehearse { point: Option<String> },
    /// Bring the second place up to date.
    Copy,
    Restore { point: String, paths: Vec<String>, to: Option<String>, conflict: Conflict },
}

impl Task {
    /// The command line that runs this task.
    pub fn args(&self, job: &str) -> Vec<String> {
        // `--opt=value` keeps values that start with a dash from being read as options
        let mut a: Vec<String> = Vec::new();
        match self {
            Task::Backup { full } => {
                a.extend(["run".into(), "--quiet".into()]);
                full.then(|| a.push("--full".into()));
            }
            Task::Verify { point, full } => {
                a.push("verify".into());
                a.extend(point.iter().map(|p| format!("--point={p}")));
                (!full).then(|| a.push("--quick".into()));
            }
            Task::Rehearse { point } => {
                a.push("rehearse".into());
                a.extend(point.iter().map(|p| format!("--point={p}")));
            }
            Task::Copy => a.push("copy".into()),
            Task::Restore { paths, to, conflict, .. } => {
                a.push("restore".into());
                a.extend(paths.iter().map(|p| format!("--path={p}")));
                a.extend(to.iter().map(|t| format!("--to={t}")));
                match conflict {
                    Conflict::Overwrite => a.push("--overwrite".into()),
                    Conflict::KeepBoth => a.push("--keep-both".into()),
                    Conflict::Skip => {}
                }
            }
        }
        a.extend(["--".into(), job.into()]);
        if let Task::Restore { point, .. } = self {
            a.push(point.clone());
        }
        a
    }
}

/// The binary pkexec should run: the root-owned system copy if installed
/// (its polkit policy names that path), else this binary.
pub fn admin_exe() -> PathBuf {
    if Path::new(SYSTEM_EXE).is_file() {
        PathBuf::from(SYSTEM_EXE)
    } else {
        std::env::current_exe().unwrap_or_else(|_| PathBuf::from("lifeboat"))
    }
}

/// The command line that runs Lifeboat itself for `scope`: as is for user jobs,
/// through pkexec for administrator jobs, so the password prompt comes from the system.
fn command(scope: Scope, args: &[String]) -> Command {
    match scope {
        Scope::System => {
            let mut c = Command::new("pkexec");
            c.arg(admin_exe()).arg("--system").args(args);
            c
        }
        Scope::User => {
            let mut c = Command::new(std::env::current_exe().unwrap_or_else(|_| PathBuf::from("lifeboat")));
            c.args(args);
            c
        }
    }
}

/// Administrator jobs run through pkexec and polkit, which Windows does not have.
fn no_admin_here(scope: Scope) -> Result<()> {
    if cfg!(windows) && scope == Scope::System {
        bail!("Administrator jobs are not available on Windows. Make it a job of your own user instead");
    }
    Ok(())
}

/// pkexec says 126 when its window was closed and 127 when it did not get the rights.
fn refused(code: i32) -> &'static str {
    if code == 126 {
        "The administrator password window was closed, so nothing was done"
    } else {
        "Administrator rights were not granted, so nothing was done"
    }
}

/// What a failed `lifeboat` process said last, without its prefix.
fn complaint(scope: Scope, stderr: &str) -> String {
    let t = stderr.trim().lines().last().unwrap_or("").trim_start_matches("lifeboat: ").to_string();
    if scope == Scope::System && (stderr.contains("unrecognized subcommand") || stderr.contains("unexpected argument")) {
        return format!("The administrator part of Lifeboat ({SYSTEM_EXE}) is an older version that cannot do this. Update it with sudo dist/install.sh");
    }
    if t.is_empty() { "Lifeboat ended without saying why".into() } else { t }
}

/// Starts a task that outlives the caller. Returns once it is clearly under way, or with
/// the reason it could not start (including a refused authorization).
pub fn start(scope: Scope, job: &str, task: &Task) -> Result<()> {
    no_admin_here(scope)?;
    let mut c = command(scope, &task.args(job));
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    // The task gets a session of its own, so closing the window (or the terminal it
    // was started from) does not take the backup down with it.
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    let mut child = c.spawn()?;
    // drain stderr all along: a full pipe would block a chatty job
    let mut err = child.stderr.take().expect("piped");
    let errors = std::thread::spawn(move || {
        let (mut tail, mut buf) = (Vec::new(), [0u8; 4096]);
        while let Ok(n @ 1..) = err.read(&mut buf) {
            tail.extend_from_slice(&buf[..n]);
            let cut = tail.len().saturating_sub(8192);
            tail.drain(..cut);
        }
        String::from_utf8_lossy(&tail).into_owned()
    });
    // pkexec shows its password dialog first, and exits with 126/127 when refused
    let wait = Duration::from_millis(1500);
    let t = Instant::now();
    while t.elapsed() < wait {
        if let Some(st) = child.try_wait()? {
            return match st.code() {
                Some(0) | Some(3) => Ok(()),
                Some(c @ (126 | 127)) if scope == Scope::System => bail!(refused(c)),
                _ => bail!("{}", complaint(scope, &errors.join().unwrap_or_default())),
            };
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Runs `lifeboat <args>` to the end and returns its output.
pub fn capture(scope: Scope, args: &[&str], stdin: Option<Vec<u8>>) -> Result<Vec<u8>> {
    no_admin_here(scope)?;
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let mut c = command(scope, &args);
    c.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn()?;
    if let (Some(b), Some(mut si)) = (stdin, child.stdin.take()) {
        // a refused pkexec closes the pipe; its exit status says why
        let _ = si.write_all(&b);
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        if let Some(c @ (126 | 127)) = out.status.code().filter(|_| scope == Scope::System) {
            bail!(refused(c));
        }
        bail!("{}", complaint(scope, &String::from_utf8_lossy(&out.stderr)));
    }
    Ok(out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_arguments() {
        let t = Task::Restore { point: "p1".into(), paths: vec!["/a b".into(), "-x".into()], to: Some("/t".into()), conflict: Conflict::KeepBoth };
        assert_eq!(t.args("j"), ["restore", "--path=/a b", "--path=-x", "--to=/t", "--keep-both", "--", "j", "p1"]);
        assert_eq!(Task::Verify { point: None, full: false }.args("j"), ["verify", "--quick", "--", "j"]);
    }
}
