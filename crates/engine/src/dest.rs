//! Reaching the places backups go to, and letting go of them afterwards.
//!
//! Linux, as the desktop user: local folders, USB drives through udisks (no password for
//! drives in the active session) and network shares through GVFS, the same way the file
//! manager opens them. As root (administrator jobs): `mount` and `mount.cifs` into
//! /run/lifeboat/mnt, unmounted again when the job is done.
//!
//! Windows: local folders, drives recognised by their volume serial number whatever
//! letter they get, and network shares as \\server\share, logged in with WNetAddConnection2.

use crate::model::*;
use crate::repo::mkdir_private;
#[cfg(unix)]
use crate::store::is_root;
use crate::util::{capacity_of, Capacity};
#[cfg(unix)]
use anyhow::Context;
use anyhow::{anyhow, bail, Result};
use std::fs;
#[cfg(unix)]
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// A place that is ready to use. If Lifeboat had to mount it, dropping the guard
/// unmounts it again, so a backup never leaves a disk or share mounted behind it.
pub struct DestGuard {
    /// The destination's repository folder (…/Lifeboat or …/BackupMgr).
    pub base: PathBuf,
    /// UUID of the drive used (rotation sets).
    pub drive: Option<String>,
    unmount: Option<PathBuf>,
}

impl Drop for DestGuard {
    fn drop(&mut self) {
        if let Some(m) = self.unmount.take() {
            // only Linux administrator jobs mount anything themselves
            let _ = Command::new("sync").status();
            let _ = Command::new("umount").arg(&m).stderr(Stdio::null()).status();
            let _ = fs::remove_dir(&m);
        }
    }
}

impl DestGuard {
    /// The folder of one job's repository on this place.
    pub fn job_dir(&self, job_id: &str) -> PathBuf {
        self.base.join(job_id)
    }
    /// Size and free space of the place's disk.
    pub fn capacity(&self) -> Option<Capacity> {
        capacity_of(&self.base).ok()
    }
}

/// The place's folder below the disk or share it lives on.
fn sub_join(root: &Path, d: &Destination) -> PathBuf {
    let mut p = root.to_path_buf();
    let sub = d.subpath.replace('\\', "/");
    let sub = sub.trim_matches('/');
    if !sub.is_empty() {
        p.push(crate::util::clean(&format!("/{sub}")).trim_start_matches('/'));
    }
    p.push(if d.folder.is_empty() { "Lifeboat" } else { &d.folder });
    p
}

/// Drives of a rotation set that are plugged in now.
#[cfg(unix)]
pub fn connected_drives(d: &Destination) -> Vec<Drive> {
    d.drives.iter().filter(|x| Path::new("/dev/disk/by-uuid").join(&x.uuid).exists()).cloned().collect()
}

/// Where a filesystem is mounted, if it is.
#[cfg(unix)]
fn findmnt_uuid(uuid: &str) -> Option<PathBuf> {
    let out = Command::new("findmnt").args(["-rno", "TARGET", "-S", &format!("UUID={uuid}")]).output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    s.lines().next().filter(|l| !l.is_empty()).map(|l| PathBuf::from(l.replace("\\x20", " ")))
}

/// Where an administrator job mounts disks nobody mounted yet.
#[cfg(unix)]
fn run_dir() -> PathBuf {
    PathBuf::from("/run/lifeboat/mnt")
}

/// Makes a place usable: finds the disk, mounts it or connects to the share.
pub fn acquire(d: &Destination, secret: Option<&str>) -> Result<DestGuard> {
    match d.kind {
        DestKind::Local => {
            if !crate::sys::is_absolute(&d.path) {
                bail!("The place \"{}\" has no full folder path (like {})", d.name, if cfg!(windows) { "D:/Backups" } else { "/mnt/backup" });
            }
            if !Path::new(&d.path).is_dir() {
                bail!("The folder {} does not exist. If it is on another disk, that disk may not be mounted", d.path);
            }
            let base = Path::new(&d.path).join(if d.folder.is_empty() { "Lifeboat" } else { &d.folder });
            mkdir_private(&base).map_err(|e| crate::errors::place_failed("Cannot write", &base, &e))?;
            Ok(DestGuard { base, drive: None, unmount: None })
        }
        DestKind::Removable => acquire_drive(d),
        DestKind::Smb => acquire_smb(d, secret),
    }
}

/// Finds one of the allowed disks by its filesystem id and mounts it if nobody has.
#[cfg(unix)]
fn acquire_drive(d: &Destination) -> Result<DestGuard> {
    let present = connected_drives(d);
    let Some(drive) = present.first() else {
        let names: Vec<String> = d.drives.iter().map(|x| format!("\"{}\"", if x.label.is_empty() { &x.uuid } else { &x.label })).collect();
        bail!("The backup drive is not plugged in. Connect {}", names.join(" or "));
    };
    let dev = Path::new("/dev/disk/by-uuid").join(&drive.uuid);
    let (mp, unmount) = if let Some(mp) = findmnt_uuid(&drive.uuid) {
        (mp, None)
    } else if is_root() {
        let mp = run_dir().join(&d.id);
        fs::create_dir_all(&mp)?;
        let out = Command::new("mount").args(["-o", "noatime,nosuid,nodev"]).arg(&dev).arg(&mp).output()?;
        if !out.status.success() {
            bail!("The drive \"{}\" cannot be opened: {}", if drive.label.is_empty() { &drive.uuid } else { &drive.label }, String::from_utf8_lossy(&out.stderr).trim());
        }
        (mp.clone(), Some(mp))
    } else {
        let out = Command::new("udisksctl").args(["mount", "--no-user-interaction", "-b"]).arg(&dev).output().context("run udisksctl")?;
        if !out.status.success() {
            bail!("The drive \"{}\" cannot be opened: {}", if drive.label.is_empty() { &drive.uuid } else { &drive.label }, String::from_utf8_lossy(&out.stderr).trim());
        }
        let mp = findmnt_uuid(&drive.uuid).ok_or_else(|| anyhow!("The drive was opened, but its folder was not found. Unplug it and plug it in again"))?;
        (mp, None)
    };
    let base = sub_join(&mp, d);
    mkdir_private(&base).map_err(|e| crate::errors::place_failed("Cannot write", &base, &e))?;
    Ok(DestGuard { base, drive: Some(drive.uuid.clone()), unmount })
}

/// "//host/share/sub" -> (host, share)
pub fn split_server(s: &str) -> Result<(String, String)> {
    let s = s.trim().replace('\\', "/");
    let s = s.strip_prefix("smb:").unwrap_or(&s).trim_start_matches('/').to_string();
    let mut it = s.split('/').filter(|x| !x.is_empty());
    let host = it.next().ok_or_else(|| anyhow!("The address \"{s}\" is not complete. It must look like //server/share"))?;
    let share = it.next().ok_or_else(|| anyhow!("The address \"{s}\" is not complete. It must look like //server/share"))?;
    Ok((host.to_string(), share.to_string()))
}

/// Where the desktop's file manager makes network shares appear as folders.
#[cfg(unix)]
fn gvfs_dir() -> PathBuf {
    let uid = unsafe { libc::getuid() };
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(format!("/run/user/{uid}"))).join("gvfs")
}

/// True when gvfsd-fuse serves ~/.../gvfs. Without it (Debian: package gvfs-fuse) gio can
/// mount a share but it never appears as a folder, and backups cannot reach it.
#[cfg(unix)]
fn gvfs_fuse_active() -> bool {
    let dir = gvfs_dir();
    let dir = dir.to_string_lossy();
    fs::read_to_string("/proc/self/mounts")
        .map(|m| m.lines().any(|l| {
            let mut f = l.split_whitespace();
            let (_, mp, ty) = (f.next(), f.next(), f.next());
            mp == Some(&*dir) && ty.is_some_and(|t| t.starts_with("fuse"))
        }))
        .unwrap_or(false)
}

// Shared folders are reached through the desktop's own mounts, so no root rights
// or stored mount entries are needed. Without gvfs-fuse that cannot work.
#[cfg(unix)]
const NO_GVFS_FUSE: &str = "shared folders need gvfs-fuse, which is not installed or not running. \
    Install it (Debian/Ubuntu: sudo apt install gvfs-fuse), then log out and in again";

/// The folder of a share that is already connected, whatever case its name has.
#[cfg(unix)]
fn find_gvfs(host: &str, share: &str) -> Option<PathBuf> {
    let want_h = format!("server={}", host.to_lowercase());
    let want_s = format!("share={}", share.to_lowercase());
    fs::read_dir(gvfs_dir()).ok()?.flatten().map(|e| e.path()).find(|p| {
        let n = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        n.starts_with("smb-share:") && n.split(',').any(|x| x.ends_with(&want_h)) && n.split(',').any(|x| x == want_s)
    })
}

/// Turns a raw mount error (mount.cifs or gio) into a message that says what to do.
/// Most NAS refuse guest logins; gio then only says "Invalid argument", so a destination
/// without user name and password gets a message that names the destination and the fix.
fn smb_error(host: &str, share: &str, d: &Destination, secret: Option<&str>, raw: &str) -> String {
    let raw = raw.trim();
    let raw = if raw.is_empty() { "no reason given" } else { raw };
    let low = raw.to_lowercase();
    let has = |keys: &[&str]| keys.iter().any(|k| low.contains(k));
    let guest = d.username.trim().is_empty() && secret.map_or(true, |s| s.is_empty());
    let target = format!("Cannot connect to //{host}/{share}");

    if has(&["error(112)", "error(113)", "error(115)", "no route to host", "connection refused", "timed out", "unreachable"]) {
        return format!("{target}: the server does not answer. It may be off, or this PC is on another network ({raw})");
    }
    if has(&["error(2)", "no such file", "does not exist", "bad network name"]) {
        return format!("{target}: {host} answers, but has no share called \"{share}\" ({raw})");
    }
    if has(&["error(13)", "error(22)", "invalid argument", "permission denied", "access denied", "logon failure", "authentication"]) {
        return if guest {
            format!(
                "{target}: {host} does not allow guests. The place \"{}\" has no user name or password: \
                 open Places → {} → Edit and enter the NAS account ({raw})",
                d.name, d.name
            )
        } else {
            format!("{target}: {host} refused the user \"{}\". Check the user name and password under Places → {} → Edit ({raw})", d.username, d.name)
        };
    }
    format!("{target}: {raw}")
}

/// Connects to a share with the stored password: through the desktop (gio) for user
/// jobs, with mount.cifs for administrator jobs, which run outside any desktop.
#[cfg(unix)]
fn acquire_smb(d: &Destination, secret: Option<&str>) -> Result<DestGuard> {
    let (host, share) = split_server(&d.server)?;
    if is_root() {
        let mp = run_dir().join(&d.id);
        fs::create_dir_all(&mp)?;
        if crate::util::which("mount.cifs").is_none() {
            bail!("Administrator jobs need the package cifs-utils to open network shares, and it is not installed (Debian/Ubuntu: sudo apt install cifs-utils)");
        }
        let cred = PathBuf::from("/run/lifeboat").join(format!("cred-{}", d.id));
        {
            let mut f = crate::sys::private(fs::OpenOptions::new().write(true).create(true).truncate(true), 0o600).open(&cred)?;
            let user = if d.username.is_empty() { "guest" } else { &d.username };
            write!(f, "username={user}\npassword={}\n", secret.unwrap_or(""))?;
            if !d.domain.is_empty() {
                writeln!(f, "domain={}", d.domain)?;
            }
        }
        let mut opts = format!("credentials={},uid=0,gid=0,file_mode=0600,dir_mode=0700,iocharset=utf8,noperm,nobrl,nosuid,nodev", cred.display());
        if !d.smb_version.is_empty() {
            opts.push_str(&format!(",vers={}", d.smb_version));
        }
        let out = Command::new("timeout").args(["40", "mount", "-t", "cifs", &format!("//{host}/{share}")]).arg(&mp).args(["-o", &opts]).output();
        let _ = fs::remove_file(&cred);
        let out = out?;
        if !out.status.success() {
            bail!("{}", smb_error(&host, &share, d, secret, &String::from_utf8_lossy(&out.stderr)));
        }
        let base = sub_join(&mp, d);
        mkdir_private(&base).map_err(|e| crate::errors::place_failed("Cannot write", &base, &e))?;
        return Ok(DestGuard { base, drive: None, unmount: Some(mp) });
    }
    if !gvfs_fuse_active() {
        bail!("Cannot connect to //{host}/{share}: {NO_GVFS_FUSE}");
    }
    let root = match find_gvfs(&host, &share) {
        Some(p) => p,
        None => {
            let user_part = if d.username.is_empty() {
                String::new()
            } else if d.domain.is_empty() {
                format!("{}@", d.username)
            } else {
                format!("{};{}@", d.domain, d.username)
            };
            let url = format!("smb://{user_part}{host}/{share}");
            let mut cmd = Command::new("timeout");
            cmd.args(["40", "gio", "mount"]);
            if d.username.is_empty() && secret.is_none() {
                cmd.arg("-a");
            }
            let mut child = cmd.arg(&url).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("run gio mount")?;
            if let Some(mut si) = child.stdin.take() {
                // gio asks for user, domain and password in turn; answer all three
                let _ = write!(si, "{}\n{}\n{}\n", d.username, d.domain, secret.unwrap_or(""));
            }
            let out = child.wait_with_output()?;
            match find_gvfs(&host, &share) {
                Some(p) => p,
                None => bail!(
                    "{}",
                    smb_error(&host, &share, d, secret, String::from_utf8_lossy(&out.stderr).trim().lines().last().unwrap_or(""))
                ),
            }
        }
    };
    let base = sub_join(&root, d);
    mkdir_private(&base).map_err(|e| crate::errors::place_failed("Cannot write", &base, &e))?;
    Ok(DestGuard { base, drive: None, unmount: None })
}

/// Checks that the destination is reachable and writable; returns its space.
pub fn test(d: &Destination, secret: Option<&str>) -> Result<Capacity> {
    let g = acquire(d, secret)?;
    let probe = g.base.join(format!(".write-test-{}", new_id()));
    fs::write(&probe, b"ok").map_err(|e| crate::errors::place_failed("Cannot write", &g.base, &e))?;
    let _ = fs::remove_file(&probe);
    capacity_of(&g.base)
}

/// External drives currently attached (for the destination wizard).
#[derive(Clone, Debug, Default)]
pub struct UsbFs {
    pub uuid: String,
    pub label: String,
    pub fstype: String,
    pub size: i64,
    pub device: String,
    pub model: String,
    pub mountpoint: String,
}

/// Filesystems on removable disks, for the "Add a disk" list.
#[cfg(unix)]
pub fn usb_filesystems() -> Vec<UsbFs> {
    let Ok(out) = Command::new("lsblk").args(["-J", "-b", "-o", "NAME,PATH,UUID,LABEL,FSTYPE,SIZE,TRAN,HOTPLUG,RM,MOUNTPOINT,MODEL"]).output() else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else { return Vec::new() };
    /// Walks lsblk's tree: a partition is removable when its disk is.
    fn walk(n: &serde_json::Value, usb: bool, model: &str, res: &mut Vec<UsbFs>) {
        let usb = usb || n["tran"] == "usb" || n["hotplug"] == true || n["rm"] == true;
        let model = n["model"].as_str().filter(|m| !m.is_empty()).unwrap_or(model).trim().to_string();
        if usb && n["uuid"].is_string() && n["fstype"].is_string() && n["fstype"] != "swap" {
            res.push(UsbFs {
                uuid: n["uuid"].as_str().unwrap_or("").into(),
                label: n["label"].as_str().unwrap_or("").into(),
                fstype: n["fstype"].as_str().unwrap_or("").into(),
                size: n["size"].as_i64().unwrap_or(0),
                device: n["path"].as_str().unwrap_or("").into(),
                model: model.clone(),
                mountpoint: n["mountpoint"].as_str().unwrap_or("").into(),
            });
        }
        for c in n["children"].as_array().into_iter().flatten() {
            walk(c, usb, &model, res);
        }
    }
    let mut res = Vec::new();
    for n in v["blockdevices"].as_array().into_iter().flatten() {
        walk(n, false, "", &mut res);
    }
    res
}

// ------------------------------------------------------------------ Windows

/// Every drive letter in use, with what Windows knows about the volume behind it.
#[cfg(windows)]
fn volumes() -> Vec<UsbFs> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumeInformationW};
    let mut out = Vec::new();
    for l in 'A'..='Z' {
        let root = format!("{l}:\\");
        let w: Vec<u16> = std::ffi::OsStr::new(&root).encode_wide().chain([0]).collect();
        let (mut name, mut fs_name, mut serial) = ([0u16; 261], [0u16; 261], 0u32);
        let ok = unsafe {
            GetVolumeInformationW(w.as_ptr(), name.as_mut_ptr(), 261, &mut serial, std::ptr::null_mut(), std::ptr::null_mut(), fs_name.as_mut_ptr(), 261)
        };
        if ok == 0 {
            continue; // empty card reader, disconnected network drive
        }
        // 3 = fixed disk, 2 = removable; network and optical drives are no backup drives
        let kind = unsafe { GetDriveTypeW(w.as_ptr()) };
        if kind != 2 && kind != 3 {
            continue;
        }
        let text = |b: &[u16]| String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]);
        out.push(UsbFs {
            uuid: format!("{:04X}-{:04X}", serial >> 16, serial & 0xffff),
            label: text(&name),
            fstype: text(&fs_name).to_lowercase(),
            size: crate::sys::capacity(Path::new(&root)).map(|c| c.0).unwrap_or(0),
            device: format!("{l}:"),
            model: String::new(),
            mountpoint: format!("{l}:/"),
        });
    }
    out
}

/// The allowed disks that are plugged in now.
#[cfg(windows)]
pub fn connected_drives(d: &Destination) -> Vec<Drive> {
    let here = volumes();
    d.drives.iter().filter(|x| here.iter().any(|v| v.uuid.eq_ignore_ascii_case(&x.uuid))).cloned().collect()
}

/// Finds one of the allowed disks by its volume serial. Windows mounts disks by itself.
#[cfg(windows)]
fn acquire_drive(d: &Destination) -> Result<DestGuard> {
    let here = volumes();
    let found = d.drives.iter().find_map(|x| here.iter().find(|v| v.uuid.eq_ignore_ascii_case(&x.uuid)).map(|v| (x, v)));
    let Some((drive, v)) = found else {
        let names: Vec<String> = d.drives.iter().map(|x| format!("\"{}\"", if x.label.is_empty() { &x.uuid } else { &x.label })).collect();
        bail!("The backup drive is not plugged in. Connect {}", names.join(" or "));
    };
    let base = sub_join(Path::new(&v.mountpoint), d);
    mkdir_private(&base).map_err(|e| crate::errors::place_failed("Cannot write", &base, &e))?;
    Ok(DestGuard { base, drive: Some(drive.uuid.clone()), unmount: None })
}

/// Drives that could take backups: everything but the one Windows runs from.
#[cfg(windows)]
pub fn usb_filesystems() -> Vec<UsbFs> {
    let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()).to_uppercase();
    volumes().into_iter().filter(|v| v.device != system).collect()
}

/// Connects to a share with the stored password, without a drive letter.
#[cfg(windows)]
fn acquire_smb(d: &Destination, secret: Option<&str>) -> Result<DestGuard> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::NetworkManagement::WNet::{WNetAddConnection2W, NETRESOURCEW, RESOURCETYPE_DISK};
    let (host, share) = split_server(&d.server)?;
    let unc = format!("\\\\{host}\\{share}");
    if !Path::new(&unc).is_dir() {
        // not open yet: log in the way "Map network drive" does, without a drive letter
        let w = |s: &str| -> Vec<u16> { std::ffi::OsStr::new(s).encode_wide().chain([0]).collect() };
        let mut remote = w(&unc);
        let user = match (d.domain.trim(), d.username.trim()) {
            (_, "") => None,
            ("", u) => Some(w(u)),
            (dom, u) => Some(w(&format!("{dom}\\{u}"))),
        };
        let pass = secret.filter(|s| !s.is_empty()).map(w);
        let res = NETRESOURCEW {
            dwScope: 0,
            dwType: RESOURCETYPE_DISK,
            dwDisplayType: 0,
            dwUsage: 0,
            lpLocalName: std::ptr::null_mut(),
            lpRemoteName: remote.as_mut_ptr(),
            lpComment: std::ptr::null_mut(),
            lpProvider: std::ptr::null_mut(),
        };
        let code = unsafe {
            WNetAddConnection2W(&res, pass.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()), user.as_ref().map_or(std::ptr::null(), |u| u.as_ptr()), 0)
        };
        if code != 0 {
            // the words smb_error looks for, then what Windows itself said
            let kind = match code {
                53 | 121 | 1231 | 1232 => "unreachable",
                67 => "bad network name",
                5 | 86 | 1326 | 1907 | 1909 => "logon failure",
                _ => "",
            };
            let raw = format!("{kind} {}", std::io::Error::from_raw_os_error(code as i32));
            bail!("{}", smb_error(&host, &share, d, secret, raw.trim()));
        }
    }
    let base = sub_join(Path::new(&unc), d);
    mkdir_private(&base).map_err(|e| crate::errors::place_failed("Cannot write", &base, &e))?;
    Ok(DestGuard { base, drive: None, unmount: None })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn server_split() {
        assert_eq!(split_server("//nas/backup").unwrap(), ("nas".into(), "backup".into()));
        assert_eq!(split_server("smb://nas/backup/sub").unwrap(), ("nas".into(), "backup".into()));
        assert_eq!(split_server("\\\\nas\\b").unwrap(), ("nas".into(), "b".into()));
        assert!(split_server("//nas").is_err());
    }

    fn smb_dest(user: &str) -> Destination {
        Destination { name: "BACKUPS".into(), username: user.into(), ..Default::default() }
    }

    #[test]
    fn smb_error_guest_refused() {
        // what gio prints when a Synology refuses an anonymous mount
        let raw = "gio: smb://192.168.1.10/backups/: Failed to mount Windows share: Invalid argument";
        let m = smb_error("192.168.1.10", "BACKUPS", &smb_dest(""), None, raw);
        assert!(m.contains("does not allow guests"), "{m}");
        assert!(m.contains("Places → BACKUPS → Edit"), "{m}");
        assert!(m.ends_with("Invalid argument)"), "{m}");
        // mount.cifs as root, guest
        let m = smb_error("nas", "b", &smb_dest(""), Some(""), "mount error(13): Permission denied");
        assert!(m.contains("does not allow guests"), "{m}");
    }

    #[test]
    fn smb_error_wrong_password() {
        let m = smb_error("nas", "b", &smb_dest("alex"), Some("x"), "mount error(13): Permission denied");
        assert!(m.contains("refused the user \"alex\""), "{m}");
        let m = smb_error("nas", "b", &smb_dest("alex"), Some("x"), "Failed to mount Windows share: Invalid argument");
        assert!(m.contains("Check the user name and password"), "{m}");
    }

    #[test]
    fn smb_error_other() {
        let m = smb_error("nas", "b", &smb_dest(""), None, "mount error(113): could not connect");
        assert!(m.contains("the server does not answer"), "{m}");
        let m = smb_error("nas", "b", &smb_dest("alex"), Some("x"), "mount error(2): No such file or directory");
        assert!(m.contains("no share called \"b\""), "{m}");
        assert_eq!(smb_error("nas", "b", &smb_dest(""), None, "  "), "Cannot connect to //nas/b: no reason given");
        assert_eq!(smb_error("nas", "b", &smb_dest(""), None, "weird"), "Cannot connect to //nas/b: weird");
    }
}
