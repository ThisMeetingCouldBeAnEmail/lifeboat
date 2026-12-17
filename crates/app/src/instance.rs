//! One window per user. The first copy holds `app.lock` in a private folder and
//! listens for others. A second copy finds the lock taken, sends `activate` and exits;
//! the first copy then brings its window to the front.
//!
//! Linux listens on a Unix socket (`app.sock`). Windows has no such thing in Rust's
//! standard library, so there the first copy listens on a random local TCP port and
//! writes its number to `app.port`. Either way the only thing anyone can say is
//! "come to the front".

use anyhow::{Context, Result};
use lifeboat_engine::store::FileLock;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::net::{UnixListener as Listener, UnixStream as Stream};
#[cfg(windows)]
use std::net::{TcpListener as Listener, TcpStream as Stream};

/// Waits for a second copy to knock: a Unix socket in the user's runtime folder.
#[cfg(unix)]
fn listen(dir: &Path) -> std::io::Result<Listener> {
    let sock = dir.join("app.sock");
    let _ = std::fs::remove_file(&sock); // left over from a crash
    Listener::bind(&sock)
}

/// Knocks on the first copy.
#[cfg(unix)]
fn connect(dir: &Path) -> std::io::Result<Stream> {
    Stream::connect(dir.join("app.sock"))
}

/// Waits for a second copy to knock: Windows has no Unix sockets for this, so a TCP port
/// on 127.0.0.1, written to a file only this user can read.
#[cfg(windows)]
fn listen(dir: &Path) -> std::io::Result<Listener> {
    let l = Listener::bind("127.0.0.1:0")?;
    std::fs::write(dir.join("app.port"), l.local_addr()?.port().to_string())?;
    Ok(l)
}

/// Knocks on the first copy at the port it wrote down.
#[cfg(windows)]
fn connect(dir: &Path) -> std::io::Result<Stream> {
    let port: u16 = std::fs::read_to_string(dir.join("app.port"))?.trim().parse().map_err(|_| std::io::ErrorKind::InvalidData)?;
    Stream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(2))
}

/// Whether this copy of the app is the one that shows the window.
pub enum Instance {
    Primary { lock: FileLock, listener: Listener },
    /// Another copy was running and has been asked to show itself.
    Activated,
}

/// A folder only this user can use, cleared at logout where the system does that.
#[cfg(windows)]
pub fn runtime_dir() -> PathBuf {
    lifeboat_engine::sys::user_dirs().1.join("run")
}

/// $XDG_RUNTIME_DIR/lifeboat, emptied by the system at logout.
#[cfg(unix)]
pub fn runtime_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join(format!("lifeboat-{}", unsafe { libc::getuid() })));
    base.join("lifeboat")
}

/// Becomes the one window, or tells the window that is already open to come forward
/// and returns. A lock decides who is first, so two quick starts cannot both win.
pub fn claim() -> Result<Instance> {
    let dir = runtime_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let _ = lifeboat_engine::sys::set_mode(&dir, 0o700);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(lock) = FileLock::try_acquire(&dir.join("app.lock"))? {
            let listener = listen(&dir).with_context(|| format!("Lifeboat cannot open its window: listening in {} failed", dir.display()))?;
            return Ok(Instance::Primary { lock, listener });
        }
        // someone else holds the lock: ask it to come to the front
        match connect(&dir) {
            Ok(mut s) => {
                let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
                let token = std::env::var("XDG_ACTIVATION_TOKEN").or_else(|_| std::env::var("DESKTOP_STARTUP_ID")).unwrap_or_default();
                writeln!(s, "activate {token}")?;
                let mut reply = String::new();
                let _ = BufReader::new(&s).read_line(&mut reply);
                return Ok(Instance::Activated);
            }
            Err(_) if Instant::now() < deadline => {
                // the first copy is still starting up
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(e).context("Lifeboat is already running but does not answer. End the process \"lifeboat\" and try again"),
        }
    }
}

/// Serves activation requests; `on_activate` runs on the listener thread.
pub fn serve(listener: Listener, on_activate: impl Fn() + Send + 'static) {
    std::thread::Builder::new()
        .name("single-instance".into())
        .spawn(move || {
            for conn in listener.incoming().flatten() {
                let mut line = String::new();
                let mut r = BufReader::new(&conn);
                let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
                if r.read_line(&mut line).is_ok() && line.starts_with("activate") {
                    on_activate();
                    let _ = (&conn).write_all(b"ok\n");
                }
            }
        })
        .expect("spawn listener");
}

/// Raises our window on KDE Plasma (Wayland or X11) through a one-shot KWin script.
/// Wayland does not let an app focus itself, but the compositor can.
#[cfg(unix)]
pub fn kwin_raise(pid: u32) -> bool {
    let script = format!(
        r#"(function() {{
    const list = workspace.windowList ? workspace.windowList() : workspace.clientList();
    for (const w of list) {{
        if (w.pid === {pid} && w.normalWindow) {{
            if (w.minimized) w.minimized = false;
            if (workspace.activeWindow !== undefined) workspace.activeWindow = w; else workspace.activeClient = w;
            console.info("lifeboat-activate: raised " + w.caption);
            return;
        }}
    }}
    console.info("lifeboat-activate: no window for pid {pid}");
}})();
"#
    );
    let path = runtime_dir().join("raise.js");
    if std::fs::write(&path, script).is_err() {
        return false;
    }
    let name = format!("lifeboat-raise-{pid}");
    let gd = |args: &[&str]| std::process::Command::new("gdbus").args(["call", "--session", "--dest", "org.kde.KWin"]).args(args).output();
    let _ = gd(&["--object-path", "/Scripting", "--method", "org.kde.kwin.Scripting.unloadScript", &name]);
    let Ok(out) = gd(&["--object-path", "/Scripting", "--method", "org.kde.kwin.Scripting.loadScript", &path.to_string_lossy(), &name]) else {
        return false;
    };
    // "(3,)"
    let s = String::from_utf8_lossy(&out.stdout);
    let Some(id) = s.trim().trim_start_matches('(').split(',').next().and_then(|x| x.trim().parse::<i32>().ok()) else { return false };
    if id < 0 {
        return false;
    }
    let ok = gd(&["--object-path", &format!("/Scripting/Script{id}"), "--method", "org.kde.kwin.Script.run"]).map(|o| o.status.success()).unwrap_or(false);
    std::thread::sleep(Duration::from_millis(300));
    let _ = gd(&["--object-path", "/Scripting", "--method", "org.kde.kwin.Scripting.unloadScript", &name]);
    ok
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[test]
    fn second_copy_activates_the_first() {
        let dir = std::env::temp_dir().join(format!("lifeboat-instance-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("XDG_RUNTIME_DIR", &dir);
        let Instance::Primary { lock, listener } = claim().unwrap() else { panic!("first copy must be primary") };
        let hit = Arc::new(AtomicBool::new(false));
        let h2 = hit.clone();
        serve(listener, move || h2.store(true, Ordering::SeqCst));
        // a second start finds the first and asks it to come forward
        assert!(matches!(claim().unwrap(), Instance::Activated));
        assert!(hit.load(Ordering::SeqCst), "the first copy got the activate request");
        // when the first copy is gone (lock released, socket left behind), the next start is primary
        drop(lock);
        assert!(matches!(claim().unwrap(), Instance::Primary { .. }));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
