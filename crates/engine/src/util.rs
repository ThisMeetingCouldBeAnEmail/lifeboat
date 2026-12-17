//! Paths, exclude patterns, mounts and disk space.

use anyhow::Result;
use std::path::Path;

/// Lexical path cleanup like Go's filepath.Clean: drops `.` and empty parts, resolves
/// `..`, and on Windows keeps the drive (`C:`) in front and turns `\` into `/`.
///
/// It splits on `/` by hand instead of using `Path::components`, on purpose: on Windows
/// `Path` reads `//x/y` as the network share `y` on server `x`, so a path that once
/// gained a second slash would silently become a different place.
pub fn clean(p: &str) -> String {
    if p.is_empty() {
        return ".".into();
    }
    let p = if cfg!(windows) { p.replace('\\', "/") } else { p.to_string() };
    let (drive, rest) = match crate::sys::drive_prefix(&p) {
        Some(d) => (d.to_string(), &p[2..]),
        None => (String::new(), p.as_str()),
    };
    let abs = rest.starts_with('/') || !drive.is_empty();
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if abs || matches!(parts.last(), Some(l) if *l != "..") {
                    parts.pop();
                } else {
                    parts.push("..");
                }
            }
            s => parts.push(s),
        }
    }
    if abs {
        format!("{drive}/{}", parts.join("/"))
    } else if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    }
}

/// The folder a path is in. The top of a disk is its own parent.
pub fn parent(p: &str) -> String {
    if crate::sys::is_top(p) {
        return p.into();
    }
    match p.rfind('/') {
        // C:/Users -> C:/
        Some(2) if crate::sys::drive_prefix(p).is_some() => p[..3].into(),
        Some(0) => "/".into(),
        Some(i) => p[..i].into(),
        None => ".".into(),
    }
}

/// Matches a name against an exclusion pattern like "*.tmp".
fn glob_match(pattern: &str, name: &str) -> bool {
    glob::Pattern::new(pattern)
        .map(|p| {
            p.matches_with(
                name,
                glob::MatchOptions { case_sensitive: true, require_literal_separator: true, require_literal_leading_dot: false },
            )
        })
        .unwrap_or(false)
}

/// Exclude rules: `name` or `*.ext` match the last path component anywhere, `/abs/path`
/// (globs allowed) matches that subtree, a trailing `/` limits the rule to directories.
pub fn excluded(patterns: &[String], path: &str, is_dir: bool) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    for p in patterns {
        // patterns typed on Windows may use backslashes; paths here never do
        let p = if cfg!(windows) { p.trim().replace('\\', "/") } else { p.trim().to_string() };
        let p = p.as_str();
        if p.is_empty() || p.starts_with('#') {
            continue;
        }
        let dir_only = p.ends_with('/') && p.len() > 1;
        let p = if dir_only { p.trim_end_matches('/') } else { p };
        if dir_only && !is_dir {
            continue;
        }
        if crate::sys::is_absolute(p) {
            if glob_match(p, path) || path == p || path.starts_with(&format!("{p}/")) {
                return true;
            }
            continue;
        }
        if p.contains('/') {
            // relative path pattern: match against the path's tail
            if path.ends_with(&format!("/{p}")) || glob_match(&format!("*/{p}"), path) {
                return true;
            }
            continue;
        }
        if glob_match(p, name) {
            return true;
        }
    }
    false
}

/// Size and free space of a disk.
#[derive(Clone, Debug, Default, Copy, PartialEq, Eq)]
pub struct Capacity {
    pub total: i64,
    pub free: i64,
}

/// Size and free space of the disk `path` is on.
pub fn capacity_of(path: &Path) -> Result<Capacity> {
    let (total, free) = crate::sys::capacity(path)?;
    Ok(Capacity { total, free })
}

/// One mounted filesystem.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub device: String,
    pub target: String,
    pub fstype: String,
}

/// Undoes the escaping /proc/self/mounts uses for odd characters in paths.
#[cfg(unix)]
fn unescape_mount(s: &str) -> String {
    // /proc/self/mounts escapes space, tab, newline and backslash as \ooo
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c)) {
            let v = (b[i + 1] - b'0') * 64 + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0');
            out.push(v);
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// What is mounted where. On Windows: one entry per drive letter.
#[cfg(windows)]
pub fn mounts() -> Vec<Mount> {
    ('A'..='Z')
        .map(|l| format!("{l}:/"))
        .filter(|d| Path::new(d).is_dir())
        .map(|d| Mount { device: d[..2].to_string(), target: d, fstype: "ntfs".into() })
        .collect()
}

/// What is mounted where, from the kernel's own list.
#[cfg(not(windows))]
pub fn mounts() -> Vec<Mount> {
    let s = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    s.lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some(Mount { device: unescape_mount(it.next()?), target: unescape_mount(it.next()?), fstype: it.next()?.to_string() })
        })
        .collect()
}

// Filesystems that live on a disk. Everything else (proc, tmpfs, network shares)
// is left out of "every local disk" backups.
const DISK_FS: &[&str] = &["ext2", "ext3", "ext4", "xfs", "btrfs", "f2fs", "vfat", "exfat", "ntfs", "ntfs3", "jfs", "reiserfs", "bcachefs", "zfs"];

/// Local disk filesystems worth backing up as volumes: real block devices, not
/// removable media under /media or /run/media, not snap/loop images.
pub fn local_volumes() -> Vec<Mount> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<Mount> = mounts()
        .into_iter()
        .filter(|m| DISK_FS.contains(&m.fstype.as_str()))
        .filter(|m| cfg!(windows) || (m.device.starts_with("/dev/") && !m.device.starts_with("/dev/loop")))
        .filter(|m| !m.target.starts_with("/media/") && !m.target.starts_with("/run/") && !m.target.starts_with("/snap/"))
        .filter(|m| seen.insert(m.target.clone()))
        .collect();
    out.sort_by(|a, b| a.target.cmp(&b.target));
    out
}

/// Excludes always applied to entire-computer and volume jobs: things the system
/// makes again by itself, caches, and other mounted disks.
pub fn system_excludes() -> Vec<String> {
    if cfg!(windows) {
        return [
            "pagefile.sys", "hiberfil.sys", "swapfile.sys", "$Recycle.Bin/", "System Volume Information/",
            "C:/Windows/Temp", "C:/Users/*/AppData/Local/Temp", "C:/ProgramData/Lifeboat/data/sessions",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
    }
    [
        "/proc", "/sys", "/dev", "/run", "/tmp", "/var/tmp", "/mnt", "/media", "/lost+found", "/swapfile", "/swap.img",
        "/var/cache/apt/archives/*.deb", "/var/lib/lifeboat/sessions", "/home/*/.cache", "/root/.cache",
        "/home/*/.local/share/Trash", "/var/lib/docker/overlay2", "/var/lib/systemd/coredump",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// Mountpoint containing `p` (longest prefix match).
pub fn mount_of(p: &Path) -> Option<Mount> {
    let p = p.canonicalize().ok()?;
    // Windows answers with \\?\C:\..., which means the same as C:/...
    let ps = crate::sys::slash(&p);
    let ps = ps.strip_prefix("//?/").unwrap_or(&ps);
    mounts()
        .into_iter()
        .filter(|m| ps == m.target || ps.starts_with(&format!("{}/", m.target.trim_end_matches('/'))) || m.target == "/")
        .max_by_key(|m| m.target.len())
}

/// This computer's name.
pub fn hostname() -> String {
    crate::sys::hostname()
}

/// Where a program is on PATH, if anywhere.
pub fn which(cmd: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(["/usr/sbin", "/sbin", "/usr/bin", "/bin"].iter().map(std::path::PathBuf::from))
        .map(|d| d.join(cmd))
        .find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_paths() {
        assert_eq!(clean("/a/b/../c/"), "/a/c");
        assert_eq!(clean("/../x"), "/x");
        assert_eq!(clean("a/./b"), "a/b");
        assert_eq!(clean("/"), "/");
        assert_eq!(clean("a//b"), "a/b");
        assert_eq!(clean("../a/.."), "..");
    }

    // The bug this guards against: C:/Data/Docs once became C:/ because "//Data/Docs"
    // reads as a network share on Windows, and a folder job backed up the whole drive.
    #[cfg(windows)]
    #[test]
    fn exclude_rules_windows() {
        let p: Vec<String> = ["*.tmp", "node_modules/", "C:\\Users\\u\\skip", "C:/Windows"].iter().map(|s| s.to_string()).collect();
        assert!(excluded(&p, "C:/Users/u/a.tmp", false));
        assert!(excluded(&p, "D:/x/node_modules", true));
        assert!(excluded(&p, "C:/Users/u/skip/f", false));
        assert!(!excluded(&p, "C:/Users/u/skipper", false));
        assert!(excluded(&p, "C:/Windows", true));
        assert!(!excluded(&p, "C:/Users/u/a.txt", false));
    }

    #[cfg(windows)]
    #[test]
    fn clean_windows_paths() {
        assert_eq!(clean("C:/Data/Docs"), "C:/Data/Docs");
        assert_eq!(clean("C:\\Data\\Docs\\"), "C:/Data/Docs");
        assert_eq!(clean("C:/Data/../Users"), "C:/Users");
        assert_eq!(clean("C:/.."), "C:/");
        assert_eq!(clean("C:/"), "C:/");
        assert_eq!(parent("C:/Data"), "C:/");
        assert_eq!(parent("C:/"), "C:/");
    }

    #[cfg(unix)]
    #[test]
    fn exclude_rules() {
        let p: Vec<String> = ["*.tmp", "node_modules/", "/home/u/skip", "/proc"].iter().map(|s| s.to_string()).collect();
        assert!(excluded(&p, "/home/u/a.tmp", false));
        assert!(excluded(&p, "/x/node_modules", true));
        assert!(!excluded(&p, "/x/node_modules", false));
        assert!(excluded(&p, "/home/u/skip/f", false));
        assert!(!excluded(&p, "/home/u/skipper", false));
        assert!(excluded(&p, "/proc", true));
        assert!(!excluded(&p, "/home/u/a.txt", false));
    }

    #[cfg(unix)]
    #[test]
    fn mount_unescape() {
        assert_eq!(unescape_mount("/mnt/my\\040disk"), "/mnt/my disk");
    }
}

/// True for folders on a network share (mounted, opened through gvfs, or \\server\share).
pub fn is_network(p: &Path) -> bool {
    crate::sys::is_network(p)
}

/// Runs `work` on up to `n` threads and gives each result to `each` on this one, in the
/// order they finish. The first error from `each` stops the rest and is returned.
pub fn parallel<T: Sync, R: Send>(n: usize, items: &[T], work: impl Fn(&T) -> R + Sync, mut each: impl FnMut(&T, R) -> Result<()>) -> Result<()> {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
    let (next, stop) = (AtomicUsize::new(0), AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|s| {
        for _ in 0..n.clamp(1, items.len().max(1)) {
            let (tx, work, next, stop) = (tx.clone(), &work, &next, &stop);
            s.spawn(move || {
                while !stop.load(Relaxed) {
                    let i = next.fetch_add(1, Relaxed);
                    let Some(t) = items.get(i) else { break };
                    if tx.send((i, work(t))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        let mut res = Ok(());
        for (i, r) in rx {
            if res.is_ok() {
                res = each(&items[i], r);
                if res.is_err() {
                    stop.store(true, Relaxed);
                }
            }
        }
        res
    })
}
