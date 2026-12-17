//! Everything that works differently on Linux and on Windows, in one place.
//!
//! The rest of Lifeboat talks about paths as plain strings with forward slashes:
//! `/home/me/Documents` on Linux, `C:/Users/me/Documents` on Windows (Windows accepts
//! forward slashes everywhere). That keeps manifests, exclude rules and the file browser
//! identical on both systems. Only the functions below need to know which one we are on.

use std::fs;
use std::io;
use std::path::Path;

/// Where the per-user settings and data live by default.
/// Linux: ~/.config/lifeboat and ~/.local/share/lifeboat (or the XDG folders).
/// Windows: %APPDATA%\Lifeboat and %LOCALAPPDATA%\Lifeboat.
pub fn user_dirs() -> (std::path::PathBuf, std::path::PathBuf) {
    use std::path::PathBuf;
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if cfg!(windows) {
        let home = home_dir();
        let roaming = env("APPDATA").unwrap_or_else(|| home.join("AppData/Roaming"));
        let local = env("LOCALAPPDATA").unwrap_or_else(|| home.join("AppData/Local"));
        (roaming.join("Lifeboat"), local.join("Lifeboat"))
    } else {
        let home = home_dir();
        let cfg = env("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
        let data = env("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share"));
        (cfg.join("lifeboat"), data.join("lifeboat"))
    }
}

/// The user's home folder, as a path with forward slashes.
pub fn home_dir() -> std::path::PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).filter(|v| !v.is_empty()).map(|h| slash(Path::new(&h)).into()).unwrap_or_else(std::env::temp_dir)
}

/// A path as Lifeboat writes it down: forward slashes on every system.
pub fn slash(p: &Path) -> String {
    let s = p.to_string_lossy();
    if cfg!(windows) {
        s.replace('\\', "/")
    } else {
        s.into_owned()
    }
}

/// `C:` or `C:/...`: the drive part of a Windows path, if it has one.
pub fn drive_prefix(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    (cfg!(windows) && b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b.len() == 2 || b[2] == b'/' || b[2] == b'\\')).then(|| &s[..2])
}

/// True for a full path: `/x` on Linux; `C:/x` or `//server/share` on Windows.
pub fn is_absolute(s: &str) -> bool {
    if cfg!(windows) {
        drive_prefix(s).is_some() || s.starts_with("//") || s.starts_with("\\\\")
    } else {
        s.starts_with('/')
    }
}

/// True for the top of a tree: `/`, or a drive such as `C:/` on Windows.
pub fn is_top(s: &str) -> bool {
    s == "/" || (drive_prefix(s).is_some() && s.len() <= 3)
}

/// Turns an absolute path into one that can sit inside another folder:
/// `/home/me/x` becomes `home/me/x`, and `C:/Users/me/x` becomes `C/Users/me/x`.
pub fn relative(s: &str) -> String {
    match drive_prefix(s) {
        Some(d) => format!("{}/{}", &d[..1], s[2..].trim_start_matches('/')),
        None => s.trim_start_matches('/').to_string(),
    }
}

// ------------------------------------------------------------------ Linux

#[cfg(unix)]
mod imp {
    use super::*;
    use std::ffi::CString;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    /// True when running as root.
    pub fn is_root() -> bool {
        unsafe { libc::geteuid() == 0 }
    }

    /// The user Lifeboat runs as.
    pub fn uid() -> u32 {
        unsafe { libc::geteuid() }
    }

    /// Whether a process still runs. /proc is the cheapest way to ask.
    pub fn pid_alive(pid: u32) -> bool {
        Path::new(&format!("/proc/{pid}")).exists()
    }

    /// Asks a running job to stop. It finishes the file it is on and writes no restore point.
    pub fn ask_to_stop(pid: u32) {
        unsafe { libc::kill(pid as i32, libc::SIGTERM) };
    }

    /// Ctrl+C, `kill` and logging out all end up here: set the flag the engine checks.
    pub fn on_stop_request(flag: &'static std::sync::atomic::AtomicBool) {
        static FLAG: std::sync::OnceLock<&'static std::sync::atomic::AtomicBool> = std::sync::OnceLock::new();
        let _ = FLAG.set(flag);
        extern "C" fn handler(_: libc::c_int) {
            if let Some(f) = FLAG.get() {
                f.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        unsafe {
            libc::signal(libc::SIGTERM, handler as *const () as libc::sighandler_t);
            libc::signal(libc::SIGINT, handler as *const () as libc::sighandler_t);
            // closing the terminal should not kill a backup that was started from it
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
        }
    }

    /// Size and free space of the disk that holds `p`, in bytes.
    pub fn capacity(p: &Path) -> io::Result<(i64, i64)> {
        let c = CString::new(p.as_os_str().as_encoded_bytes())?;
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let bs = st.f_frsize as i64;
        Ok((st.f_blocks as i64 * bs, st.f_bavail as i64 * bs))
    }

    /// True for folders on a network share, also one opened through gvfs.
    pub fn is_network(p: &Path) -> bool {
        let Ok(c) = CString::new(p.as_os_str().as_encoded_bytes()) else { return false };
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
            return false;
        }
        // FUSE (gvfs), CIFS, SMB2 and NFS
        matches!(st.f_type as u32, 0x6573_5546 | 0xff53_4d42 | 0xfe53_4d42 | 0x6969)
    }

    /// This computer's name, as Prometheus labels and notifications show it.
    pub fn hostname() -> String {
        fs::read_to_string("/proc/sys/kernel/hostname").map(|s| s.trim().to_string()).unwrap_or_default()
    }

    /// What a manifest records about a file besides its content:
    /// (Unix mode bits, owner, group, disk it is on).
    pub fn file_info(md: &fs::Metadata) -> (u32, u32, u32, u64) {
        (md.mode(), md.uid(), md.gid(), md.dev())
    }

    /// Unix mode bits from a manifest back onto a restored file.
    pub fn set_mode(p: &Path, mode: u32) -> io::Result<()> {
        fs::set_permissions(p, fs::Permissions::from_mode(mode))
    }

    /// Gives a restored file back to its owner, if we are allowed to.
    pub fn set_owner(p: &Path, uid: u32, gid: u32) {
        if is_root() || uid == self::uid() {
            let _ = std::os::unix::fs::lchown(p, Some(uid), Some(gid));
        }
    }

    /// Restores a symbolic link.
    pub fn symlink(target: &str, link: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    /// New files that only their owner may read (passwords, temp files of a restore).
    pub fn private(o: &mut fs::OpenOptions, mode: u32) -> &mut fs::OpenOptions {
        o.mode(mode)
    }

    /// A folder only its owner can open (where the backups are kept).
    pub fn mkdir_private(p: &Path) -> io::Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().recursive(true).mode(0o700).create(p)
    }

    /// The error code behind "the disk is failing or the connection dropped".
    pub fn is_io_failure(code: i32) -> bool {
        code == libc::EIO
    }

    /// A file system that does not do what was asked (fsync on a folder, chmod on SMB).
    pub fn is_unsupported(e: &io::Error) -> bool {
        e.kind() == io::ErrorKind::Unsupported || matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP))
    }
}

// ------------------------------------------------------------------ Windows

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, BOOL, FALSE, TRUE};
    use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    /// A path as Windows' own functions want it: UTF-16, backslashes, ending in a zero.
    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().map(|c| if c == '/' as u16 { '\\' as u16 } else { c }).chain([0]).collect()
    }

    /// Administrator jobs are a Linux feature for now; on Windows every job is the user's own.
    pub fn is_root() -> bool {
        false
    }

    /// Windows has no numeric users; owners are not stored or restored there.
    pub fn uid() -> u32 {
        0
    }

    /// True while the process is running. Used to tell a crashed run from a running one.
    pub fn pid_alive(pid: u32) -> bool {
        const STILL_ACTIVE: u32 = 259;
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
            if h.is_null() {
                return false;
            }
            let mut code = 0u32;
            let ok = GetExitCodeProcess(h, &mut code) != 0;
            CloseHandle(h);
            ok && code == STILL_ACTIVE
        }
    }

    /// Windows has no SIGTERM. A run checks for a stop request file every second,
    /// so writing that file (which the callers always do) is all it takes.
    pub fn ask_to_stop(_pid: u32) {}

    /// Ctrl+C or closing the console window asks the run to stop cleanly, like SIGTERM on Linux.
    pub fn on_stop_request(flag: &'static std::sync::atomic::AtomicBool) {
        use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
        static FLAG: std::sync::OnceLock<&'static std::sync::atomic::AtomicBool> = std::sync::OnceLock::new();
        let _ = FLAG.set(flag);
        unsafe extern "system" fn handler(_: u32) -> BOOL {
            if let Some(f) = FLAG.get() {
                f.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            TRUE
        }
        unsafe { SetConsoleCtrlHandler(Some(handler), TRUE) };
    }

    /// Free and total bytes of the disk `p` is on, as this user may use them.
    pub fn capacity(p: &Path) -> io::Result<(i64, i64)> {
        let (mut free, mut total) = (0u64, 0u64);
        if unsafe { GetDiskFreeSpaceExW(wide(p).as_ptr(), &mut free, &mut total, std::ptr::null_mut()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((total as i64, free as i64))
    }

    /// Network shares are reached as \\server\share or as a mapped drive letter.
    pub fn is_network(p: &Path) -> bool {
        let s = slash(p);
        if s.starts_with("//") {
            return true;
        }
        let Some(d) = drive_prefix(&s) else { return false };
        const DRIVE_REMOTE: u32 = 4;
        unsafe { GetDriveTypeW(wide(Path::new(&format!("{d}/"))).as_ptr()) == DRIVE_REMOTE }
    }

    /// This computer's name.
    pub fn hostname() -> String {
        std::env::var("COMPUTERNAME").unwrap_or_default()
    }

    /// Windows keeps no Unix modes or owners. Folders and files get the usual 755 / 644
    /// (444 when read-only), so manifests look the same as on Linux. The disk is told
    /// apart by its drive letter elsewhere; 0 here.
    pub fn file_info(md: &fs::Metadata) -> (u32, u32, u32, u64) {
        let kind = if md.is_dir() { 0o040000 } else if md.is_symlink() { 0o120000 } else { 0o100000 };
        let perm = if md.is_dir() { 0o755 } else if md.permissions().readonly() { 0o444 } else { 0o644 };
        (kind | perm, 0, 0, 0)
    }

    /// Only "read-only" means something on Windows.
    pub fn set_mode(p: &Path, mode: u32) -> io::Result<()> {
        let mut perm = fs::metadata(p)?.permissions();
        perm.set_readonly(mode & 0o222 == 0);
        fs::set_permissions(p, perm)
    }

    /// Owners are not restored on Windows: files belong to whoever restores them.
    pub fn set_owner(_: &Path, _: u32, _: u32) {}

    /// Symbolic links need developer mode or administrator rights on Windows;
    /// without them this fails and the restore says so for that one link.
    pub fn symlink(target: &str, link: &Path) -> io::Result<()> {
        std::os::windows::fs::symlink_file(target, link)
    }

    /// Files in the user's own profile are private on Windows already.
    pub fn private(o: &mut fs::OpenOptions, _mode: u32) -> &mut fs::OpenOptions {
        o
    }

    /// New folders inherit the user's profile permissions, which are private already.
    pub fn mkdir_private(p: &Path) -> io::Result<()> {
        fs::create_dir_all(p)
    }

    /// ERROR_CRC, ERROR_IO_DEVICE and ERROR_DEVICE_HARDWARE_ERROR.
    pub fn is_io_failure(code: i32) -> bool {
        matches!(code, 23 | 1117 | 483)
    }

    /// ERROR_INVALID_FUNCTION and ERROR_NOT_SUPPORTED.
    pub fn is_unsupported(e: &io::Error) -> bool {
        e.kind() == io::ErrorKind::Unsupported || matches!(e.raw_os_error(), Some(1 | 50))
    }
}

pub use imp::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn paths_without_a_drive() {
        // on Linux there are no drive letters, so these stay as they are
        assert_eq!(relative("/home/me/x"), "home/me/x");
        assert!(is_absolute("/x") && !is_absolute("x"));
        assert!(is_top("/") && !is_top("/home"));
    }

    #[cfg(windows)]
    #[test]
    fn paths_with_a_drive() {
        assert_eq!(relative("C:/Users/me"), "C/Users/me");
        assert!(is_absolute("C:/x") && is_absolute("//server/share") && !is_absolute("/x") && !is_absolute("x"));
        assert!(is_top("C:/") && !is_top("C:/Users"));
    }
}
