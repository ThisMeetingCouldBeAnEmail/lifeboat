//! Looking across restore points: the versions of one file, files by name in any point,
//! and what changed between two points. Manifests are loaded one at a time, since a large
//! job's manifests do not all fit comfortably in memory.

use crate::manifest::{Entry, Manifest};
use anyhow::Result;
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// One distinct content of a file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Version {
    /// Newest point that holds this content.
    pub point: String,
    /// Oldest point of the unbroken run with this content.
    pub since: String,
    /// Restore points holding it.
    pub points: usize,
    pub size: i64,
    pub mtime: i64,
    /// The file was gone in the point right after `point`.
    pub then_deleted: bool,
}

/// Versions of `path`, newest first. `ids` oldest first.
pub fn versions(ids: &[String], path: &str, load: &dyn Fn(&str) -> Result<Manifest>) -> Result<Vec<Version>> {
    let mut out: Vec<Version> = Vec::new();
    let mut last: Option<String> = None; // content of the previous (older) point
    for id in ids {
        // an unreadable point is skipped rather than shown as "deleted"
        let Ok(m) = load(id) else { continue };
        match m.entries.into_iter().find(|e| e.path == path && e.kind == "f") {
            Some(e) => {
                if last.as_deref() == Some(&e.hash) {
                    let v = out.last_mut().expect("a previous version");
                    v.point = id.clone();
                    v.points += 1;
                } else {
                    out.push(Version { point: id.clone(), since: id.clone(), points: 1, size: e.size, mtime: e.mtime, then_deleted: false });
                }
                last = Some(e.hash);
            }
            None => {
                if last.take().is_some() {
                    out.last_mut().expect("a previous version").then_deleted = true;
                }
            }
        }
    }
    out.reverse();
    Ok(out)
}

/// A file found while searching all restore points.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Found {
    pub path: String,
    pub kind: String,
    pub size: i64,
    pub mtime: i64,
    /// Newest point that has it.
    pub point: String,
    pub in_latest: bool,
}

/// Files and folders whose name contains `q` in any point, newest copy of each.
/// Deleted ones first: they are what people look for.
pub fn find(ids: &[String], q: &str, limit: usize, load: &dyn Fn(&str) -> Result<Manifest>) -> Result<Vec<Found>> {
    let q = q.trim().to_lowercase();
    let mut out: BTreeMap<String, Found> = BTreeMap::new();
    for (i, id) in ids.iter().rev().enumerate() {
        let Ok(m) = load(id) else { continue };
        for e in m.search(&q, limit * 4) {
            out.entry(e.path.clone()).or_insert_with(|| Found {
                path: e.path.clone(),
                kind: e.kind.clone(),
                size: e.size,
                mtime: e.mtime,
                point: id.clone(),
                in_latest: i == 0,
            });
        }
    }
    let mut v: Vec<Found> = out.into_values().collect();
    v.sort_by(|a, b| a.in_latest.cmp(&b.in_latest).then_with(|| b.point.cmp(&a.point)).then_with(|| a.path.cmp(&b.path)));
    v.truncate(limit);
    Ok(v)
}

/// How a file differs between two restore points.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Changed,
    Removed,
}

/// One file that differs between two restore points.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub kind: ChangeKind,
    pub path: String,
    pub size: i64,
    /// Size in the older point (changed files).
    pub old_size: i64,
}

/// Everything that differs between two restore points.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Diff {
    pub added: usize,
    pub changed: usize,
    pub removed: usize,
    pub changes: Vec<Change>,
}

/// Files that differ between two points, largest first (at most `limit` listed).
pub fn diff(old: &Manifest, new: &Manifest, limit: usize) -> Diff {
    let files = |m: &'_ Manifest| -> HashMap<String, Entry> { m.entries.iter().filter(|e| e.kind == "f").map(|e| (e.path.clone(), e.clone())).collect() };
    let mut before = files(old);
    let mut d = Diff::default();
    for e in new.entries.iter().filter(|e| e.kind == "f") {
        match before.remove(&e.path) {
            None => {
                d.added += 1;
                d.changes.push(Change { kind: ChangeKind::Added, path: e.path.clone(), size: e.size, old_size: 0 });
            }
            Some(o) if o.hash != e.hash => {
                d.changed += 1;
                d.changes.push(Change { kind: ChangeKind::Changed, path: e.path.clone(), size: e.size, old_size: o.size });
            }
            Some(_) => {}
        }
    }
    d.removed = before.len();
    d.changes.extend(before.into_values().map(|o| Change { kind: ChangeKind::Removed, path: o.path, size: o.size, old_size: o.size }));
    d.changes.sort_by(|a, b| b.size.max(b.old_size).cmp(&a.size.max(a.old_size)).then_with(|| a.path.cmp(&b.path)));
    d.changes.truncate(limit);
    d
}

/// How long until the destination is full at the current pace.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Forecast {
    pub bytes_per_day: i64,
    pub days_left: i64,
}

/// From what each point added. Needs a few days of history to say anything.
pub fn forecast(points: &[(DateTime<Local>, i64)], free: i64) -> Option<Forecast> {
    let (first, last) = (points.first()?, points.last()?);
    let days = (last.0 - first.0).num_hours() as f64 / 24.0;
    if points.len() < 4 || days < 3.0 {
        return None;
    }
    // the first point is the initial copy, not growth
    let per_day = (points[1..].iter().map(|p| p.1).sum::<i64>() as f64 / days) as i64;
    (per_day > 0).then(|| Forecast { bytes_per_day: per_day, days_left: free / per_day })
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;

    fn m(files: &[(&str, &str)]) -> Manifest {
        Manifest {
            entries: files.iter().map(|(p, h)| Entry { path: p.to_string(), kind: "f".into(), hash: h.to_string(), size: h.len() as i64, ..Default::default() }).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn versions_of_a_file() {
        let all: HashMap<&str, Manifest> =
            [("1", m(&[("/a", "x")])), ("2", m(&[("/a", "x")])), ("3", m(&[("/a", "yy")])), ("4", m(&[])), ("5", m(&[("/a", "x")]))].into();
        let ids: Vec<String> = ["1", "2", "bad", "3", "4", "5"].map(String::from).to_vec();
        let load = |id: &str| all.get(id).cloned().ok_or_else(|| anyhow!("unreadable"));
        let v = versions(&ids, "/a", &load).unwrap();
        let short: Vec<_> = v.iter().map(|v| (v.since.as_str(), v.point.as_str(), v.points, v.then_deleted)).collect();
        assert_eq!(short, [("5", "5", 1, false), ("3", "3", 1, true), ("1", "2", 2, false)]);
        let f = find(&ids, "A", 10, &load).unwrap();
        assert_eq!((f.len(), f[0].point.as_str(), f[0].in_latest), (1, "5", true));
    }

    #[test]
    fn deleted_files_are_found_first() {
        let all: HashMap<&str, Manifest> = [("1", m(&[("/d/tax.pdf", "x"), ("/d/tax2.pdf", "x")])), ("2", m(&[("/d/tax2.pdf", "x")]))].into();
        let f = find(&["1".into(), "2".into()], "tax", 10, &|id| Ok(all[id].clone())).unwrap();
        assert_eq!((f[0].path.as_str(), f[0].in_latest, f[1].in_latest), ("/d/tax.pdf", false, true));
    }

    #[test]
    fn difference_between_points() {
        let d = diff(&m(&[("/same", "s"), ("/gone", "ggg"), ("/mod", "a")]), &m(&[("/same", "s"), ("/mod", "bb"), ("/new", "n")]), 10);
        assert_eq!((d.added, d.changed, d.removed), (1, 1, 1));
        assert_eq!(d.changes[0].path, "/gone");
    }

    #[test]
    fn forecast_needs_history() {
        let now = Local::now();
        let at = |d: i64, n: i64| (now - chrono::Duration::days(d), n);
        assert_eq!(forecast(&[at(1, 1000), at(0, 10)], 1000), None);
        let f = forecast(&[at(10, 1_000_000), at(6, 100), at(3, 100), at(0, 100)], 3000).unwrap();
        assert_eq!((f.bytes_per_day, f.days_left), (30, 100));
    }
}
