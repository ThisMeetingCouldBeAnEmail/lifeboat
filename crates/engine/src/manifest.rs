//! Restore point manifests. The JSON shape is the Lifeboat 3 / BackupMgr 2.x one
//! (short keys, Go `fs.FileMode` bits in `m`), plus optional Lifeboat 4 fields that
//! older versions ignore.

use crate::store::Stats;
use chrono::{DateTime, Local};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashMap;

/// One file, folder or link in a restore point. Field names are one letter on disk:
/// a manifest of a million files stays small, and the Go version wrote them this way.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Entry {
    #[serde(rename = "p")]
    pub path: String,
    /// "f" file, "d" directory, "l" symlink
    #[serde(rename = "t")]
    pub kind: String,
    #[serde(rename = "s", skip_serializing_if = "is_zero")]
    pub size: i64,
    /// Go fs.FileMode bits (permissions in the low 9 bits).
    #[serde(rename = "m")]
    pub mode: u32,
    /// Modification time, nanoseconds since the epoch.
    #[serde(rename = "mt")]
    pub mtime: i64,
    #[serde(rename = "u")]
    pub uid: u32,
    #[serde(rename = "g")]
    pub gid: u32,
    #[serde(rename = "h", skip_serializing_if = "String::is_empty")]
    pub hash: String,
    #[serde(rename = "l", skip_serializing_if = "String::is_empty")]
    pub link: String,
    /// Stored (compressed / encrypted) size of the object, format 2 only.
    #[serde(rename = "z", skip_serializing_if = "is_zero")]
    pub stored: i64,
}

/// Leaves zero numbers out of the file.
fn is_zero(n: &i64) -> bool {
    *n == 0
}

/// Reads `null` as an empty list, as the Go version wrote it.
fn null_vec<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Vec<T>, D::Error> {
    Ok(Option::<Vec<T>>::deserialize(d)?.unwrap_or_default())
}

/// Reads the Go version's "zero time" as no time at all.
fn go_time<'de, D: Deserializer<'de>>(d: D) -> Result<Option<DateTime<Local>>, D::Error> {
    let s = Option::<String>::deserialize(d)?;
    Ok(match s {
        Some(s) if !s.is_empty() && !s.starts_with("0001-01-01") => {
            DateTime::parse_from_rfc3339(&s).ok().map(|t| t.with_timezone(&Local))
        }
        _ => None,
    })
}

/// The list of everything in one restore point.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Manifest {
    pub version: i32,
    pub job_id: String,
    pub job_name: String,
    #[serde(deserialize_with = "go_time")]
    pub created: Option<DateTime<Local>>,
    #[serde(deserialize_with = "null_vec")]
    pub sources: Vec<String>,
    pub stats: Stats,
    #[serde(deserialize_with = "null_vec")]
    pub entries: Vec<Entry>,
    /// "full" or "incremental" (Lifeboat 4). Empty in older points.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub hostname: String,
    /// Point id this one was built on (incremental).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub parent: String,
}

// The Unix mode bits. They are the same numbers on every Unix, and Windows gets
// made-up values in sys::file_info, so there is no need to ask libc for them.
const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFLNK: u32 = 0o120000;
const S_ISUID: u32 = 0o4000;
const S_ISGID: u32 = 0o2000;
const S_ISVTX: u32 = 0o1000;

/// Unix st_mode -> Go fs.FileMode. The first Lifeboat was written in Go, and its
/// manifests used Go's numbering; keeping it means old backups stay readable both ways.
pub fn go_mode(st_mode: u32) -> u32 {
    let mut m = st_mode & 0o777;
    match st_mode & S_IFMT {
        S_IFDIR => m |= 1 << 31,
        S_IFLNK => m |= 1 << 27,
        _ => {}
    }
    if st_mode & S_ISUID != 0 {
        m |= 1 << 23;
    }
    if st_mode & S_ISGID != 0 {
        m |= 1 << 22;
    }
    if st_mode & S_ISVTX != 0 {
        m |= 1 << 20;
    }
    m
}

/// Go fs.FileMode -> Unix permission bits (including setuid/setgid/sticky).
pub fn unix_perm(go: u32) -> u32 {
    let mut p = go & 0o777;
    if go & (1 << 23) != 0 {
        p |= S_ISUID;
    }
    if go & (1 << 22) != 0 {
        p |= S_ISGID;
    }
    if go & (1 << 20) != 0 {
        p |= S_ISVTX;
    }
    p
}

/// True if `p` is one of `paths` or inside one of them. Empty `paths` selects everything.
pub fn selected(paths: &[String], p: &str) -> bool {
    if paths.is_empty() {
        return true;
    }
    paths.iter().any(|s| {
        let s = s.trim_end_matches('/');
        s.is_empty() || p == s || p.starts_with(&format!("{s}/"))
    })
}

/// One row when browsing a folder of a restore point.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct BrowseItem {
    pub name: String,
    pub path: String,
    pub kind: String,
    pub size: i64,
    pub mtime: i64,
    /// Items below (directories).
    pub count: i64,
}

impl Manifest {
    /// Direct children of `dir`. "" lists the backed-up roots (the job's sources).
    pub fn browse(&self, dir: &str) -> Vec<BrowseItem> {
        if dir.is_empty() {
            let mut out = Vec::new();
            for s in &self.sources {
                let path = crate::util::clean(s);
                let prefix = if path == "/" { "/".to_string() } else { format!("{path}/") };
                let mut bi = BrowseItem { name: path.clone(), path: path.clone(), kind: "d".into(), ..Default::default() };
                let mut found = false;
                for e in &self.entries {
                    if e.path == path {
                        found = true;
                        bi.kind = e.kind.clone();
                        bi.mtime = e.mtime;
                        if e.kind == "f" {
                            bi.size = e.size;
                        }
                    } else if e.path.starts_with(&prefix) {
                        found = true;
                        bi.count += 1;
                        if e.kind == "f" {
                            bi.size += e.size;
                        }
                    }
                }
                if found {
                    out.push(bi);
                }
            }
            return out;
        }
        let dir = if dir == "/" { "" } else { dir.trim_end_matches('/') };
        let prefix = format!("{dir}/");
        let mut children: HashMap<&str, BrowseItem> = HashMap::new();
        for e in &self.entries {
            let Some(rest) = e.path.strip_prefix(&prefix) else { continue };
            if rest.is_empty() {
                continue;
            }
            let (name, deeper) = match rest.find('/') {
                Some(i) => (&rest[..i], true),
                None => (rest, false),
            };
            let c = children.entry(name).or_insert_with(|| BrowseItem {
                name: name.into(),
                path: format!("{prefix}{name}"),
                kind: "d".into(),
                ..Default::default()
            });
            if deeper {
                c.count += 1;
                if e.kind == "f" {
                    c.size += e.size;
                }
            } else {
                c.kind = e.kind.clone();
                c.mtime = e.mtime;
                if e.kind == "f" {
                    c.size = e.size;
                }
            }
        }
        let mut out: Vec<BrowseItem> = children.into_values().collect();
        out.sort_by(|a, b| (b.kind == "d").cmp(&(a.kind == "d")).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        out
    }

    /// Case-insensitive search over paths (file-level restore "find").
    pub fn search(&self, q: &str, limit: usize) -> Vec<&Entry> {
        let q = q.to_lowercase();
        self.entries
            .iter()
            .filter(|e| e.path.rsplit('/').next().unwrap_or("").to_lowercase().contains(&q))
            .take(limit)
            .collect()
    }

    /// How much data the files of this restore point add up to.
    pub fn total_size(&self) -> i64 {
        self.entries.iter().filter(|e| e.kind == "f").map(|e| e.size).sum()
    }
}
