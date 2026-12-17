//! Backup, integrity check, retention and restore on a [`Repository`].
//!
//! Every restore point's manifest lists the complete tree (a synthetic full), so any
//! point restores on its own and retention can drop any point. A *full* point re-reads
//! every file; an *incremental* point re-reads only files whose size or mtime changed
//! since the previous point and reuses the stored data of the rest. Data is deduplicated
//! by content id across all points of the job.

use crate::errors::{self, reason, PlaceFailed};
use crate::manifest::{go_mode, selected, unix_perm, Entry, Manifest};
use crate::repo::Repository;
use crate::retention::{self, Keep};
use crate::store::{Level, Progress, Stats};
use crate::util::{clean, excluded, parallel, parent};
use crate::{model::human_bytes, Cancelled};
use anyhow::{anyhow, bail, Context, Result};
use chrono::Local;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI64;
use std::time::Instant;

/// Receives log lines and progress, and says whether the run should stop.
pub trait Reporter: Sync {
    /// Adds a line to the run's log.
    fn log(&self, level: Level, msg: &str);
    /// Lets `f` update the progress and counters shown in the window.
    fn progress(&self, f: &mut dyn FnMut(&mut Progress, &mut Stats));
    /// True once someone asked the run to stop. Checked often, and cheap to ask.
    fn cancelled(&self) -> bool;
}

/// Collects log lines in memory (tests, CLI helpers).
#[derive(Default)]
pub struct MemReporter {
    pub lines: std::sync::Mutex<Vec<(Level, String)>>,
    pub prog: std::sync::Mutex<(Progress, Stats)>,
    pub cancel: std::sync::atomic::AtomicBool,
    pub echo: bool,
}

impl Reporter for MemReporter {
    fn log(&self, level: Level, msg: &str) {
        if self.echo {
            eprintln!("[{level:?}] {msg}");
        }
        self.lines.lock().unwrap().push((level, msg.to_string()));
    }
    fn progress(&self, f: &mut dyn FnMut(&mut Progress, &mut Stats)) {
        let mut g = self.prog.lock().unwrap();
        let (p, s) = &mut *g;
        f(p, s);
    }
    fn cancelled(&self) -> bool {
        self.cancel.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl MemReporter {
    /// Every warning and error logged so far.
    pub fn warnings(&self) -> Vec<String> {
        self.lines.lock().unwrap().iter().filter(|(l, _)| *l >= Level::Warn).map(|(_, m)| m.clone()).collect()
    }
}

/// Stops here if the run was asked to stop. Sprinkled through every long loop.
fn check(rep: &dyn Reporter) -> Result<()> {
    if rep.cancelled() {
        bail!(Cancelled);
    }
    Ok(())
}

/// Names what the run is doing now ("Scanning sources", "Checking"), for the window.
fn phase(rep: &dyn Reporter, p: &str) {
    let p = p.to_string();
    rep.progress(&mut |pr, _| {
        pr.phase = p.clone();
        pr.current.clear();
    });
}

/// Modification time in nanoseconds since 1970. That is how manifests store it, and
/// comparing it with the last backup is how unchanged files are recognised without reading them.
fn mtime_ns(md: &fs::Metadata) -> i64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        md.mtime() * 1_000_000_000 + md.mtime_nsec()
    }
    #[cfg(not(unix))]
    match md.modified().map(|t| t.duration_since(std::time::UNIX_EPOCH)) {
        Ok(Ok(d)) => d.as_nanos() as i64,
        Ok(Err(before)) => -(before.duration().as_nanos() as i64),
        Err(_) => 0,
    }
}

/// Wraps a file being read so progress moves while it is read and a stop request is
/// noticed even in the middle of one huge file.
struct ReadProgress<'a, R> {
    inner: R,
    rep: &'a dyn Reporter,
    start: Instant,
}

impl<R: Read> Read for ReadProgress<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.rep.cancelled() {
            return Err(io::Error::other(Cancelled));
        }
        let n = self.inner.read(buf)?;
        if n > 0 {
            let el = self.start.elapsed().as_secs_f64();
            self.rep.progress(&mut |pr, _| {
                pr.bytes_done += n as i64;
                if el > 1.0 {
                    pr.rate = (pr.bytes_done as f64 / el) as i64;
                }
            });
        }
        Ok(n)
    }
}

// ================================================================== backup

/// Everything a backup needs to know, already resolved: which folders, which rules,
/// which repository. The runner fills it in from the job; tests fill it in directly.
pub struct BackupSpec {
    pub job_id: String,
    pub job_name: String,
    pub sources: Vec<String>,
    pub excludes: Vec<String>,
    /// Do not descend into other filesystems (volume and entire-computer jobs).
    pub one_file_system: bool,
    /// Read every file again even if unchanged (active full).
    pub force_full: bool,
    /// Bytes per second to read at most; 0 = as fast as possible.
    pub limit_bps: u64,
    /// Files read at once; 0 = what suits the place.
    pub workers: usize,
}

/// What a backup did, for the log, the window and the next backup's decisions.
#[derive(Debug, Clone)]
pub struct BackupOutcome {
    pub point_id: String,
    /// "full" | "incremental"
    pub kind: String,
    pub stats: Stats,
    pub warnings: i64,
    /// Chosen folders that were not there at all.
    pub missing: i64,
    pub entries: usize,
    /// (previous point, description) when most of the files changed or vanished.
    pub unusual: Option<(String, String)>,
}

/// Programs replace their own logs and caches all the time, so a few files that vanish
/// between listing and reading are normal. More than this looks like a disk that went away.
const VANISHED_OK: usize = 20;

/// Enough files to judge, and the share of them that must have changed or vanished.
const UNUSUAL_MIN_FILES: i64 = 40;
/// If half or more of the files changed or disappeared at once, that is worth a warning.
const UNUSUAL_SHARE: f64 = 0.5;

/// Spots a backup that looks like ransomware, a bad script or an emptied folder.
pub fn unusual_change(prev_files: i64, changed: i64, removed: i64) -> Option<String> {
    if prev_files < UNUSUAL_MIN_FILES || ((changed + removed) as f64) < prev_files as f64 * UNUSUAL_SHARE {
        return None;
    }
    Some(format!("{changed} of {prev_files} files changed and {removed} disappeared since the backup before"))
}

/// Sleeps as needed to keep reading below a byte rate.
struct Throttle {
    bps: u64,
    start: Instant,
    read: std::sync::atomic::AtomicU64,
}

impl Throttle {
    /// A limit of `bps` bytes per second; 0 means no limit.
    fn new(bps: u64) -> Throttle {
        Throttle { bps, start: Instant::now(), read: Default::default() }
    }
    /// Counts `n` more bytes and sleeps as long as needed to stay under the limit.
    fn took(&self, n: u64) {
        if self.bps == 0 {
            return;
        }
        let read = self.read.fetch_add(n, std::sync::atomic::Ordering::Relaxed) + n;
        let due = read as f64 / self.bps as f64;
        let ahead = due - self.start.elapsed().as_secs_f64();
        if ahead > 0.0 {
            std::thread::sleep(std::time::Duration::from_secs_f64(ahead.min(2.0)));
        }
    }
}

/// A reader that keeps to a [`Throttle`], so a backup leaves bandwidth for everyone else.
struct Throttled<'a, R> {
    inner: R,
    throttle: &'a Throttle,
}

impl<R: Read> Read for Throttled<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.throttle.took(n as u64);
        Ok(n)
    }
}

/// Makes one restore point. In order: find the last restore point to build on, walk the
/// folders, read only files that changed (size and time differ), store their content once,
/// and finally write the manifest. Until that last write nothing about the existing
/// backups has changed, so a run that fails or is stopped leaves them exactly as they were.
pub fn backup(repo: &Repository, spec: &BackupSpec, rep: &dyn Reporter) -> Result<BackupOutcome> {
    repo.clean_tmp();
    let ids = repo.point_ids()?;
    let mut prev: HashMap<String, Entry> = HashMap::new();
    let mut parent_id = String::new();
    let mut prev_sources: Vec<String> = Vec::new();
    if let Some(last) = ids.last() {
        match repo.load_manifest(last) {
            Ok(m) => {
                parent_id = last.clone();
                prev_sources = m.sources.clone();
                for e in m.entries {
                    prev.insert(e.path.clone(), e);
                }
            }
            Err(e) => rep.log(Level::Warn, &format!("Previous restore point unreadable, reading every file: {e:#}")),
        }
    }
    let kind = if prev.is_empty() || spec.force_full { "full" } else { "incremental" };
    if kind == "full" {
        rep.log(
            Level::Info,
            if spec.force_full && !prev.is_empty() { "Active full backup: every file is read again" } else { "No usable restore point yet: full backup" },
        );
    } else {
        rep.log(Level::Info, &format!("Incremental backup based on restore point {parent_id} ({} items)", prev.len()));
    }

    phase(rep, "Reading repository index");
    let have = repo.object_index()?;

    // ---- scan
    phase(rep, "Scanning sources");
    let mut items: Vec<(String, fs::Metadata)> = Vec::new();
    let (mut total_bytes, mut total_files, mut warnings) = (0i64, 0i64, 0i64);
    let (mut vanished, mut missing) = (0, 0);
    let mut seen: HashSet<String> = HashSet::new();
    let mut roots = 0;
    for src in &spec.sources {
        let src = clean(src);
        if let Err(e) = fs::symlink_metadata(&src) {
            warnings += 1;
            missing += 1;
            rep.log(Level::Warn, &format!("{src} is not in this backup: {}", reason(&e)));
            continue;
        }
        roots += 1;
        // parent directories, so a restore recreates them with the right metadata
        let mut p = parent(&src);
        while !crate::sys::is_top(&p) && p != "." {
            if seen.insert(p.clone()) {
                if let Ok(md) = fs::symlink_metadata(&p) {
                    items.push((p.clone(), md));
                }
            }
            p = parent(&p);
        }
        let mut it = walkdir::WalkDir::new(&src)
            .follow_links(false)
            .follow_root_links(false)
            .same_file_system(spec.one_file_system)
            .sort_by_file_name()
            .into_iter();
        while let Some(res) = it.next() {
            check(rep)?;
            let e = match res {
                Ok(e) => e,
                Err(err) => {
                    warnings += 1;
                    let p = err.path().map(|p| p.display().to_string()).unwrap_or_default();
                    rep.log(Level::Warn, &format!("{p} is not in this backup: {}", err.io_error().map(reason).unwrap_or(err.to_string())));
                    continue;
                }
            };
            let p = crate::sys::slash(e.path());
            let is_dir = e.file_type().is_dir();
            if p != src && excluded(&spec.excludes, &p, is_dir) {
                if is_dir {
                    it.skip_current_dir();
                }
                continue;
            }
            if !seen.insert(p.clone()) {
                continue;
            }
            let md = match e.metadata() {
                Ok(m) => m,
                Err(err) => {
                    warnings += 1;
                    rep.log(Level::Warn, &format!("{p} is not in this backup: {}", err.io_error().map(reason).unwrap_or(err.to_string())));
                    continue;
                }
            };
            let ft = md.file_type();
            if !(ft.is_file() || ft.is_dir() || ft.is_symlink()) {
                continue; // sockets, devices, fifos
            }
            if ft.is_file() {
                total_bytes += md.len() as i64;
                total_files += 1;
            }
            items.push((p.clone(), md));
            if items.len() % 2000 == 0 {
                let tf = total_files;
                rep.progress(&mut |pr, _| {
                    pr.current = p.clone();
                    pr.files_total = tf;
                });
            }
        }
    }
    if roots == 0 {
        bail!("Nothing to back up: none of the chosen folders exists right now ({})", spec.sources.join(", "));
    }
    rep.progress(&mut |pr, st| {
        pr.bytes_total = total_bytes;
        pr.files_total = total_files;
        st.total_bytes = total_bytes;
    });
    rep.log(Level::Info, &format!("Found {total_files} files ({}) in {} sources", human_bytes(total_bytes), spec.sources.len()));

    // ---- transfer
    phase(rep, "Transferring");
    let start = Instant::now();
    let throttle = Throttle::new(spec.limit_bps);
    let mut m = Manifest {
        version: if repo.is_legacy() { 1 } else { 2 },
        job_id: spec.job_id.clone(),
        job_name: spec.job_name.clone(),
        created: Some(Local::now()),
        sources: spec.sources.iter().map(|s| clean(s)).collect(),
        kind: kind.into(),
        hostname: crate::util::hostname(),
        parent: parent_id.clone(),
        ..Default::default()
    };
    let mut st = Stats::default();
    // what has to be read: its place in the list, path and size
    let mut todo: Vec<(usize, String, i64)> = Vec::new();
    for (path, md) in &items {
        check(rep)?;
        let (mode, uid, gid, _) = crate::sys::file_info(md);
        let mut e = Entry { path: path.clone(), mode: go_mode(mode), mtime: mtime_ns(md), uid, gid, ..Default::default() };
        let ft = md.file_type();
        if ft.is_dir() {
            e.kind = "d".into();
            st.dirs += 1;
            m.entries.push(e);
            continue;
        }
        if ft.is_symlink() {
            e.kind = "l".into();
            e.link = fs::read_link(path).map(|l| l.to_string_lossy().into()).unwrap_or_default();
            m.entries.push(e);
            continue;
        }
        e.kind = "f".into();
        e.size = md.len() as i64;
        st.files += 1;
        let pe = prev.get(path);
        if kind == "incremental" {
            if let Some(pe) = pe {
                if pe.kind == "f" && pe.size == e.size && pe.mtime == e.mtime && !pe.hash.is_empty() && have.contains_key(&pe.hash) {
                    e.hash = pe.hash.clone();
                    e.stored = pe.stored;
                    st.unchanged += 1;
                    let sz = e.size;
                    rep.progress(&mut |pr, _| {
                        pr.bytes_done += sz;
                        pr.files_done += 1;
                    });
                    m.entries.push(e);
                    continue;
                }
            }
        }
        todo.push((m.entries.len(), path.clone(), e.size));
        m.entries.push(e);
    }

    let mut gone: HashSet<usize> = HashSet::new();
    let workers = if spec.workers > 0 { spec.workers } else { repo.workers() };
    let read = |(_, path, size): &(usize, String, i64)| {
        rep.progress(&mut |pr, _| pr.current = path.clone());
        let done = AtomicI64::new(0);
        let r = store_file(repo, path, rep, start, &throttle, &done);
        // count the whole file, whatever was read of it
        let rest = size - done.into_inner();
        rep.progress(&mut |pr, _| {
            pr.bytes_done += if r.is_err() { rest } else { 0 };
            pr.files_done += 1;
        });
        r
    };
    parallel(workers, &todo, read, |(i, path, _), r| {
        check(rep)?;
        let e = &mut m.entries[*i];
        let pe = prev.get(path);
        match r {
            Ok((h, n, stored, written, mt, changed)) => {
                if changed {
                    warnings += 1;
                    rep.log(Level::Warn, &format!("{path} changed while it was read: this copy of it may be inconsistent"));
                }
                if n != e.size {
                    let d = n - e.size;
                    total_bytes += d;
                    rep.progress(&mut |pr, _| pr.bytes_total += d);
                }
                e.size = n;
                e.mtime = mt;
                e.hash = h;
                e.stored = if repo.is_legacy() { 0 } else { stored };
                st.bytes_read += n;
                if written {
                    st.bytes_written += stored;
                    st.bytes_new += n;
                }
                match pe {
                    Some(pe) if pe.hash == e.hash => st.unchanged += 1,
                    Some(_) => st.changed_files += 1,
                    None => st.new_files += 1,
                }
                let (br, bw) = (st.bytes_read, st.bytes_written);
                rep.progress(&mut |_, s| {
                    s.bytes_read = br;
                    s.bytes_written = bw;
                });
            }
            Err(err) => {
                if crate::is_cancelled(&err) || rep.cancelled() {
                    bail!(Cancelled);
                }
                if errors::is_place_failure(&err) {
                    return Err(err.context("The backup stopped and no restore point was made"));
                }
                let missing = fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
                if missing && vanished < VANISHED_OK {
                    vanished += 1;
                    st.files -= 1;
                    gone.insert(*i);
                    rep.log(Level::Info, &format!("{path} was deleted while the backup ran"));
                    return Ok(());
                }
                warnings += 1;
                st.skipped += 1;
                let why = errors::os_error(&err).map(reason).unwrap_or_else(|| format!("{err:#}"));
                match pe {
                    Some(pe) if pe.kind == "f" && !pe.hash.is_empty() && have.contains_key(&pe.hash) => {
                        rep.log(Level::Warn, &format!("{path} could not be read ({why}): its version from the backup before is kept"));
                        *e = pe.clone();
                    }
                    _ => {
                        rep.log(Level::Warn, &format!("{path} is not in this backup: {why}"));
                        gone.insert(*i);
                    }
                }
            }
        }
        Ok(())
    })?;
    let mut i = 0;
    m.entries.retain(|_| {
        i += 1;
        !gone.contains(&(i - 1))
    });
    let prev_files = prev.values().filter(|e| e.kind == "f").count() as i64;
    st.removed = prev.values().filter(|e| e.kind == "f" && !seen.contains(&e.path)).count() as i64;
    // changing what the job covers is a decision, not an accident
    let unusual = if prev_sources == m.sources { unusual_change(prev_files, st.changed_files, st.removed).map(|t| (parent_id.clone(), t)) } else { None };
    st.total_bytes = total_bytes;
    st.errors = warnings;
    m.stats = st;
    rep.progress(&mut |pr, s| {
        *s = st;
        pr.current.clear();
    });

    phase(rep, "Writing restore point");
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let existing: HashSet<String> = repo.point_ids()?.into_iter().collect();
    let mut point_id = stamp.clone();
    let mut i = 2;
    while existing.contains(&point_id) {
        point_id = format!("{stamp}-{i}");
        i += 1;
    }
    repo.save_manifest(&point_id, &m)?;
    rep.log(
        Level::Info,
        &format!(
            "Restore point {point_id} ({kind}) created: {} files, {} new, {} changed, {} removed, {} unchanged, {} written",
            st.files,
            st.new_files,
            st.changed_files,
            st.removed,
            st.unchanged,
            human_bytes(st.bytes_written)
        ),
    );
    Ok(BackupOutcome { point_id, kind: kind.into(), stats: st, warnings, missing, entries: m.entries.len(), unusual })
}

/// (id, plaintext size, stored size, newly written, mtime ns, changed while reading)
fn store_file(repo: &Repository, path: &str, rep: &dyn Reporter, start: Instant, throttle: &Throttle, done: &AtomicI64) -> Result<(String, i64, i64, bool, i64, bool)> {
    let f = fs::File::open(path)?;
    let before = f.metadata()?;
    let mut r = ReadProgress { inner: io::BufReader::with_capacity(1 << 20, Throttled { inner: f, throttle }), rep, start };
    let (id, n, stored, written) = repo.put(&mut r, &mut |b| {
        done.fetch_add(b.len() as i64, std::sync::atomic::Ordering::Relaxed);
    })?;
    // deleted since: the copy is complete
    let Ok(after) = fs::metadata(path) else { return Ok((id, n, stored, written, mtime_ns(&before), false)) };
    let changed = after.len() as i64 != n || mtime_ns(&after) != mtime_ns(&before);
    Ok((id, n, stored, written, mtime_ns(&before), changed))
}

// ================================================================== verify

/// What a check found.
#[derive(Debug, Clone, Default)]
pub struct VerifyOutcome {
    pub points: usize,
    pub objects: usize,
    pub bytes: i64,
    /// Bytes all backup data takes up on the place.
    pub stored: i64,
    /// (file path, problem)
    pub damaged: Vec<(String, String)>,
    /// Restore points that cannot be restored completely.
    pub bad_points: Vec<String>,
}

impl VerifyOutcome {
    /// True when nothing was damaged or missing.
    pub fn ok(&self) -> bool {
        self.damaged.is_empty() && self.bad_points.is_empty()
    }
}

/// Checks restore points. Quick: every object exists with the expected size.
/// Full: every object is read back, decrypted, decompressed and its content id recomputed.
/// Damaged objects are moved aside so the next backup stores the file again.
pub fn verify(repo: &Repository, point_ids: &[String], full: bool, rep: &dyn Reporter) -> Result<VerifyOutcome> {
    let mut out = VerifyOutcome::default();
    // object id -> (plain size, stored size, a path using it, points using it)
    let mut objs: HashMap<String, (i64, i64, String, Vec<String>)> = HashMap::new();
    phase(rep, "Reading restore points");
    for id in point_ids {
        check(rep)?;
        match repo.load_manifest(id) {
            Ok(m) => {
                out.points += 1;
                for e in m.entries {
                    if e.kind == "f" && !e.hash.is_empty() {
                        let o = objs.entry(e.hash.clone()).or_insert((e.size, e.stored, e.path.clone(), Vec::new()));
                        if o.3.last() != Some(id) {
                            o.3.push(id.clone());
                        }
                    }
                }
            }
            // a connection problem says nothing about the data
            Err(e) if errors::is_place_failure(&e) || !repo.reachable() => return Err(unreachable(repo, &e)),
            Err(e) => {
                rep.log(Level::Error, &format!("{e:#}"));
                out.bad_points.push(id.clone());
            }
        }
    }
    out.objects = objs.len();
    let total: i64 = objs.values().map(|o| o.0).sum();
    out.bytes = total;
    let mode = if full { "full (read back and checksum every block)" } else { "quick (presence and size)" };
    rep.log(Level::Info, &format!("Checking {} restore points: {} objects, {}, mode {mode}", out.points, objs.len(), human_bytes(total)));
    let n = objs.len() as i64;
    rep.progress(&mut |pr, _| {
        pr.phase = "Checking integrity".into();
        pr.bytes_done = 0;
        pr.files_done = 0;
        pr.files_total = n;
        pr.bytes_total = if full { total } else { 0 };
    });
    let mut keys: Vec<&String> = objs.keys().collect();
    keys.sort();
    let mut bad_pts: HashSet<String> = HashSet::new();
    let start = Instant::now();
    let index = repo.object_index()?;
    out.stored = index.values().sum::<u64>() as i64;
    let mut aside: Vec<&String> = Vec::new();
    let look = |k: &&String| -> Result<Verdict> {
        let (size, stored, path, _) = &objs[*k];
        let Some(found) = index.get(*k).map(|n| *n as i64) else {
            return match repo.obj_path(k).try_exists() {
                Ok(true) => Ok(Verdict::Good), // written just now
                Ok(false) => Ok(Verdict::Bad("its backup data is missing".into(), false)),
                Err(e) => Err(unreachable(repo, &e.into())),
            };
        };
        let expect = if repo.is_legacy() { *size } else { *stored };
        let wrong_size = expect > 0 && found != expect;
        if wrong_size && repo.is_legacy() {
            return Ok(Verdict::Bad(format!("its backup data has the wrong size ({found} bytes instead of {expect})"), true));
        }
        // another size can also mean another compression level, so only the content decides
        if !full && !wrong_size {
            return Ok(Verdict::Good);
        }
        rep.progress(&mut |pr, _| pr.current = path.clone());
        let mut cb = |n: usize| {
            let el = start.elapsed().as_secs_f64();
            if full {
                rep.progress(&mut |pr, _| {
                    pr.bytes_done += n as i64;
                    if el > 1.0 {
                        pr.rate = (pr.bytes_done as f64 / el) as i64;
                    }
                })
            }
        };
        let mut r = repo.check_object(k, &mut cb, &|| rep.cancelled());
        if r.as_ref().is_err_and(|e| !crate::is_cancelled(e)) {
            // once more: networks hiccup
            std::thread::sleep(std::time::Duration::from_millis(400));
            r = repo.check_object(k, &mut |_| {}, &|| rep.cancelled());
        }
        match r {
            Ok(true) => Ok(Verdict::Good),
            Ok(false) => Ok(Verdict::Bad("its backup data is damaged (wrong checksum)".into(), true)),
            Err(e) if crate::is_cancelled(&e) => Err(e),
            Err(e) if !repo.reachable() => Err(unreachable(repo, &e)),
            Err(e) => {
                let os = errors::os_error(&e);
                Ok(Verdict::Bad(format!("its backup data cannot be read: {}", os.map(reason).unwrap_or_default()), os.is_some_and(crate::errors::is_io_failure)))
            }
        }
    };
    parallel(if full { repo.workers() } else { 1 }, &keys, look, |k, r| {
        check(rep)?;
        if let Verdict::Bad(why, set_aside) = r? {
            let (_, _, path, pts) = &objs[*k];
            rep.log(Level::Error, &format!("{path}: {why}"));
            if set_aside {
                aside.push(k);
            }
            out.damaged.push((path.clone(), why));
            bad_pts.extend(pts.iter().cloned());
        }
        rep.progress(&mut |pr, _| pr.files_done += 1);
        Ok(())
    })?;
    if !aside.is_empty() {
        if !repo.reachable() {
            return Err(unreachable(repo, &anyhow!("the connection was lost")));
        }
        aside.iter().for_each(|k| repo.quarantine(k));
        rep.log(Level::Warn, "Damaged data was set aside: files that still exist on this PC are stored again by the next backup");
    }
    for p in bad_pts {
        if !out.bad_points.contains(&p) {
            out.bad_points.push(p);
        }
    }
    out.bad_points.sort();
    if out.ok() {
        rep.log(Level::Info, &format!("Integrity check passed: {} restore points, all {} objects OK", out.points, out.objects));
    } else {
        rep.log(
            Level::Error,
            &format!(
                "Integrity check failed: {} damaged files, {} affected restore points",
                out.damaged.len(),
                out.bad_points.len()
            ),
        );
    }
    Ok(out)
}

/// What checking one object found.
enum Verdict {
    Good,
    /// What is wrong, and whether the data is of no use any more.
    Bad(String, bool),
}

/// The run ends because the place went away, not because something in it is damaged.
fn unreachable(repo: &Repository, e: &anyhow::Error) -> anyhow::Error {
    let why = errors::os_error(e).map(reason).unwrap_or_else(|| format!("{e:#}"));
    PlaceFailed(format!("The check stopped because {} cannot be read: {why}. Nothing was marked as damaged", repo.dir.display())).into()
}

// ================================================================== retention

/// Removes the restore points `keep` does not cover, and the data no other point uses.
/// Pinned points always stay; if the pins cannot be read, nothing is removed.
pub fn apply_retention(repo: &Repository, keep: impl Into<Keep>, rep: &dyn Reporter) -> Result<Vec<String>> {
    let ids = repo.point_ids()?;
    let pins = repo.pins().context("No clean-up was done")?;
    let plan = retention::plan(&ids, &keep.into(), &pins.into_keys().collect());
    let drop: Vec<String> = plan.into_iter().filter(|(_, why)| why.is_empty()).map(|(id, _)| id).collect();
    delete_points(repo, &drop, rep)
}

/// Deletes restore points and every object that only they used.
pub fn delete_points(repo: &Repository, drop: &[String], rep: &dyn Reporter) -> Result<Vec<String>> {
    if drop.is_empty() {
        return Ok(Vec::new());
    }
    let ids = repo.point_ids()?;
    phase(rep, "Applying retention");
    let kept: Vec<&String> = ids.iter().filter(|id| !drop.contains(id)).collect();
    let mut refs: HashSet<String> = HashSet::new();
    for id in &kept {
        // never delete data while a kept point is unreadable
        let m = repo.load_manifest(id).context("No clean-up was done")?;
        refs.extend(m.entries.into_iter().filter(|e| !e.hash.is_empty()).map(|e| e.hash));
    }
    let index = repo.object_index()?;
    for id in drop {
        check(rep)?;
        repo.delete_point(id)?;
        rep.log(Level::Info, &format!("Retention: removed restore point {id}"));
    }
    let (mut freed, mut removed) = (0i64, 0i64);
    for (id, size) in index {
        if !refs.contains(&id) && fs::remove_file(repo.obj_path(&id)).is_ok() {
            freed += size as i64;
            removed += 1;
        }
    }
    rep.log(Level::Info, &format!("Retention: kept {} restore points, removed {removed} unused objects, freed {}", kept.len(), human_bytes(freed)));
    Ok(drop.to_vec())
}

// ================================================================== copy

/// What copying the backups to the second place did.
#[derive(Debug, Clone, Default)]
pub struct CopyOutcome {
    pub points: usize,
    pub copied: usize,
    pub bytes: i64,
    pub removed: usize,
}

/// Makes `to` a copy of the repository: an independent one, readable with the same password.
///
/// Data goes over before the restore points that need it, so an interrupted copy is still a
/// valid repository. A source without restore points is never copied over an existing copy,
/// and data is only removed from the copy when no restore point needs it: a source that was
/// wiped or damaged does not take the copy with it.
pub fn copy_repository(repo: &Repository, to: &Path, rep: &dyn Reporter) -> Result<CopyOutcome> {
    let ids = repo.point_ids()?;
    if ids.is_empty() {
        bail!("there is nothing to copy yet");
    }
    let meta = |d: &Path| fs::read(Repository::meta_path(d)).ok();
    if Repository::find(to)? && meta(to) != meta(&repo.dir) {
        bail!("{} already holds backups of another job: nothing was copied", to.display());
    }
    phase(rep, "Copying to the second place");
    for d in ["objects", "points", "tmp"] {
        crate::repo::mkdir_private(&to.join(d)).map_err(|e| errors::place_failed("Cannot save the copy", to, &e))?;
    }
    let mut out = CopyOutcome { points: ids.len(), ..Default::default() };
    if let Some(b) = meta(&repo.dir) {
        crate::store::write_atomic(&Repository::meta_path(to), &b, 0o600)?;
    }
    let there = Repository::index_of(to)?;
    let mut todo: Vec<(String, u64)> = repo.object_index()?.into_iter().filter(|(id, n)| there.get(id) != Some(n)).collect();
    todo.sort();
    let (total, n) = (todo.iter().map(|t| t.1 as i64).sum::<i64>(), todo.len() as i64);
    rep.progress(&mut |p, _| {
        (p.bytes_done, p.bytes_total, p.files_done, p.files_total) = (0, total, 0, n);
    });
    let start = Instant::now();
    let copy = |(id, size): &(String, u64)| -> Result<Option<u64>> {
        check(rep)?;
        // the copy has this already, but different: never replace it with something damaged
        if there.contains_key(id) && !repo.check_object(id, &mut |_| {}, &|| rep.cancelled())? {
            return Ok(None);
        }
        let dst = to.join("objects").join(&id[..2]).join(id);
        copy_file(&repo.obj_path(id), &dst, to, rep, start)?;
        Ok(Some(*size))
    };
    let mut kept = 0;
    parallel(repo.workers().max(if crate::util::is_network(to) { 8 } else { 1 }), &todo, copy, |_, r| {
        match r? {
            Some(n) => {
                out.copied += 1;
                out.bytes += n as i64;
            }
            None => kept += 1,
        }
        rep.progress(&mut |p, _| p.files_done += 1);
        Ok(())
    })?;
    if kept > 0 {
        rep.log(Level::Warn, &format!("{} damaged in {}: the copy keeps its own version. Run a check", crate::model::plural(kept, "data file"), repo.dir.display()));
    }
    let names = |d: &Path| -> Result<HashSet<std::ffi::OsString>> { Ok(fs::read_dir(d.join("points"))?.map(|e| e.map(|e| e.file_name())).collect::<io::Result<_>>()?) };
    let (here, over) = (names(&repo.dir)?, names(to)?);
    if !over.is_empty() && here.is_disjoint(&over) {
        bail!("the copy holds other restore points than this repository: it was left alone");
    }
    for f in &here {
        let (a, b) = (repo.dir.join("points").join(f), to.join("points").join(f));
        if fs::metadata(&b).map(|m| m.len()).ok() != fs::metadata(&a).map(|m| m.len()).ok() {
            copy_file(&a, &b, to, rep, start)?;
        }
    }
    match fs::read(repo.dir.join("pins")) {
        Ok(b) => crate::store::write_atomic(&to.join("pins"), &b, 0o600)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => drop(fs::remove_file(to.join("pins"))),
        Err(e) => return Err(errors::place_failed("Cannot read the pins", &repo.dir, &e)),
    }
    let gone: Vec<_> = over.difference(&here).collect();
    if !gone.is_empty() {
        let mut refs: HashSet<String> = HashSet::new();
        for id in &ids {
            refs.extend(repo.load_manifest(id)?.entries.into_iter().map(|e| e.hash));
        }
        for f in &gone {
            fs::remove_file(to.join("points").join(f))?;
            out.removed += 1;
        }
        for id in Repository::index_of(to)?.into_keys().filter(|id| !refs.contains(id)) {
            let _ = fs::remove_file(to.join("objects").join(&id[..2]).join(&id));
        }
    }
    rep.log(Level::Info, &format!("Copied to {}: {} new objects ({}), {} restore points", to.display(), out.copied, human_bytes(out.bytes), out.points));
    Ok(out)
}

/// Copies one file into the second place: first to a temporary file there, then
/// renamed into place, so a copy that breaks off never leaves half a file behind.
fn copy_file(from: &Path, to: &Path, root: &Path, rep: &dyn Reporter, start: Instant) -> Result<()> {
    let mut r = ReadProgress { inner: fs::File::open(from)?, rep, start };
    let mut t = tempfile::Builder::new().prefix("cp-").tempfile_in(root.join("tmp")).context("cannot write the copy")?;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        t.write_all(&buf[..n]).context("cannot write the copy")?;
    }
    crate::repo::sync(t.as_file()).context("cannot write the copy")?;
    let dir = to.parent().expect("inside the repository");
    if !dir.is_dir() {
        fs::create_dir(dir).or_else(|e| if e.kind() == io::ErrorKind::AlreadyExists { Ok(()) } else { Err(e) })?;
    }
    t.persist(to).map_err(|e| anyhow!("cannot write the copy: {}", e.error))?;
    Ok(())
}

// ================================================================== rehearsal

/// What a restore rehearsal proved.
#[derive(Debug, Clone, Default)]
pub struct RehearsalOutcome {
    pub files: usize,
    pub bytes: i64,
    /// Restored files that were also compared with the untouched original on this PC.
    pub compared: usize,
    /// (path, problem)
    pub failed: Vec<(String, String)>,
}

/// Restores a random sample of a point into a scratch folder, which proves more than an
/// integrity check: the files really come back, and match the originals still on this PC.
pub fn rehearse(repo: &Repository, point_id: &str, files: usize, max_bytes: i64, rep: &dyn Reporter) -> Result<RehearsalOutcome> {
    use rand::seq::SliceRandom;
    let m = repo.load_manifest(point_id)?;
    let mut pool: Vec<&Entry> = m.entries.iter().filter(|e| e.kind == "f" && !e.hash.is_empty()).collect();
    if pool.is_empty() {
        bail!("restore point {point_id} holds no files");
    }
    pool.shuffle(&mut rand::thread_rng());
    let mut left = max_bytes;
    let mut pick: Vec<&Entry> = Vec::new();
    for e in &pool {
        if pick.len() == files {
            break;
        }
        if e.size <= left {
            left -= e.size;
            pick.push(e);
        }
    }
    if pick.is_empty() {
        // only huge files: take the smallest
        pick.extend(pool.iter().min_by_key(|e| e.size));
    }
    let total: i64 = pick.iter().map(|e| e.size).sum();
    rep.log(Level::Info, &format!("Rehearsing a restore of {} random files ({}) from restore point {point_id}", pick.len(), human_bytes(total)));
    let n = pick.len() as i64;
    rep.progress(&mut |pr, _| {
        pr.phase = "Rehearsing a restore".into();
        pr.bytes_total = total;
        pr.files_total = n;
    });
    let scratch = tempfile::Builder::new().prefix("lifeboat-rehearsal-").tempdir().context("no room for a rehearsal")?;
    let start = Instant::now();
    let mut out = RehearsalOutcome::default();
    for (i, e) in pick.iter().enumerate() {
        check(rep)?;
        let pc = e.path.clone();
        rep.progress(&mut |pr, _| pr.current = pc.clone());
        let d = scratch.path().join(i.to_string());
        let problem = match restore_file(repo, e, &d, rep, start) {
            Err(err) if crate::is_cancelled(&err) => return Err(err),
            Err(err) if !repo.reachable() => return Err(err.context("The rehearsal stopped: the backups cannot be read right now")),
            Err(err) => Some(format!("{err:#}")),
            Ok(()) => match fs::symlink_metadata(&e.path) {
                // unchanged original on this PC: the bytes must match too
                Ok(md) if md.is_file() && md.len() as i64 == e.size && mtime_ns(&md) == e.mtime => match same_content(&d, Path::new(&e.path)) {
                    Ok(true) => {
                        out.compared += 1;
                        None
                    }
                    Ok(false) => Some("differs from the original, which has the same size and date".into()),
                    Err(_) => None, // the original cannot be read now; the checksum already matched
                },
                _ => None,
            },
        };
        match problem {
            None => {
                out.files += 1;
                out.bytes += e.size;
            }
            Some(why) => {
                rep.log(Level::Error, &format!("{}: {why}", e.path));
                out.failed.push((e.path.clone(), why));
            }
        }
        let _ = fs::remove_file(&d);
        rep.progress(&mut |pr, _| pr.files_done += 1);
    }
    rep.log(Level::Info, &format!("Rehearsal: {} restored, {} also compared with the original, {} failed", out.files, out.compared, out.failed.len()));
    Ok(out)
}

/// Compares two files byte by byte.
fn same_content(a: &Path, b: &Path) -> io::Result<bool> {
    let (mut a, mut b) = (io::BufReader::new(fs::File::open(a)?), io::BufReader::new(fs::File::open(b)?));
    let (mut x, mut y) = (vec![0u8; 1 << 16], vec![0u8; 1 << 16]);
    loop {
        let n = a.read(&mut x)?;
        if n == 0 {
            return Ok(b.read(&mut y)? == 0);
        }
        match b.read_exact(&mut y[..n]) {
            Ok(()) if x[..n] == y[..n] => {}
            Ok(()) => return Ok(false),
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(e) => return Err(e),
        }
    }
}

// ================================================================== estimate

/// How big a backup of some folders would be, before making one.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Estimate {
    pub files: i64,
    pub bytes: i64,
    /// Largest folders (up to three levels below a source), biggest first.
    pub largest: Vec<(String, i64)>,
    pub unreadable: i64,
    pub missing: Vec<String>,
}

/// Walks the sources like a backup would, without reading any file.
pub fn estimate(spec: &BackupSpec, cancelled: &dyn Fn() -> bool) -> Result<Estimate> {
    let mut out = Estimate::default();
    let mut folders: HashMap<PathBuf, i64> = HashMap::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for src in &spec.sources {
        let src = clean(src);
        if fs::symlink_metadata(&src).is_err() {
            out.missing.push(src);
            continue;
        }
        let mut it = walkdir::WalkDir::new(&src).follow_root_links(false).same_file_system(spec.one_file_system).into_iter();
        while let Some(res) = it.next() {
            if cancelled() {
                bail!(Cancelled);
            }
            let Ok(e) = res else {
                out.unreadable += 1;
                continue;
            };
            let p = crate::sys::slash(e.path());
            let is_dir = e.file_type().is_dir();
            if p != src && excluded(&spec.excludes, &p, is_dir) {
                if is_dir {
                    it.skip_current_dir();
                }
                continue;
            }
            if !e.file_type().is_file() || !seen.insert(e.path().to_path_buf()) {
                continue;
            }
            let Ok(md) = e.metadata() else {
                out.unreadable += 1;
                continue;
            };
            out.files += 1;
            out.bytes += md.len() as i64;
            for a in e.path().ancestors().skip(1) {
                let depth = a.strip_prefix(&src).map(|r| r.components().count());
                match depth {
                    Ok(1..=3) => *folders.entry(a.to_path_buf()).or_default() += md.len() as i64,
                    Ok(0) | Err(_) => break,
                    _ => {}
                }
            }
        }
    }
    let mut v: Vec<(String, i64)> = folders.into_iter().map(|(p, n)| (crate::sys::slash(&p), n)).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.len().cmp(&b.0.len())));
    // a folder whose size is (nearly) all one subfolder says nothing: keep the subfolder
    let all = v.clone();
    v.retain(|(p, n)| !all.iter().any(|(q, m)| q.len() > p.len() && q.starts_with(&format!("{p}/")) && *m as f64 > *n as f64 * 0.9));
    v.truncate(8);
    out.largest = v;
    Ok(out)
}

// ================================================================== restore

/// What a restore does when the file is already there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Conflict {
    /// Leave existing files alone.
    #[default]
    Skip,
    /// Replace existing files.
    Overwrite,
    /// Restore next to the existing file as "name (restored <point>)".
    KeepBoth,
}

/// What to restore and where.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct RestoreSpec {
    /// Selected paths; empty restores the whole point.
    pub paths: Vec<String>,
    /// Alternate folder; None restores to the original location.
    pub target: Option<String>,
    pub conflict: Conflict,
}

/// What a restore did.
#[derive(Debug, Clone, Default)]
pub struct RestoreOutcome {
    pub files: i64,
    pub bytes: i64,
    pub skipped: i64,
    pub problems: i64,
}

/// Where an entry goes. To an alternate folder, a selection is placed directly in it
/// (selecting /home/u/Docs puts Docs/ in the folder); a whole-point restore keeps full paths.
pub fn restore_dest(spec: &RestoreSpec, p: &str) -> PathBuf {
    let Some(t) = spec.target.as_deref().filter(|t| !t.is_empty()) else { return PathBuf::from(p) };
    let root = spec.paths.iter().map(|s| s.trim_end_matches('/')).filter(|s| p == *s || p.starts_with(&format!("{s}/"))).max_by_key(|s| s.len());
    match root {
        Some(r) if !r.is_empty() => {
            let base = parent(r);
            let rel = if crate::sys::is_top(&base) { crate::sys::relative(p) } else { p.strip_prefix(&base).unwrap_or(p).trim_start_matches('/').to_string() };
            PathBuf::from(clean(&format!("{t}/{rel}")))
        }
        // the whole point: C:/Users/me/x lands in <target>/C/Users/me/x
        _ => PathBuf::from(clean(&format!("{t}/{}", crate::sys::relative(p)))),
    }
}

/// A free name next to an existing file: "Report (restored 20261217-2130).pdf".
fn keep_both_name(d: &Path, point: &str) -> PathBuf {
    let name = d.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name.as_str(), ""),
    };
    let mut c = d.with_file_name(format!("{stem} (restored {point}){ext}"));
    let mut i = 2;
    while fs::symlink_metadata(&c).is_ok() {
        c = d.with_file_name(format!("{stem} (restored {point} {i}){ext}"));
        i += 1;
    }
    c
}

/// Puts files from a restore point back. Folders first, then files, then the folders'
/// own dates and permissions (writing files into a folder would change its date again).
/// It checks for free space before writing anything, so a restore that cannot fit
/// does not leave a half-restored folder behind.
pub fn restore(repo: &Repository, point_id: &str, spec: &RestoreSpec, rep: &dyn Reporter) -> Result<RestoreOutcome> {
    // paths typed on the command line may use backslashes or end in a slash; restore
    // points store them cleaned, with forward slashes
    let spec = &RestoreSpec { paths: spec.paths.iter().map(|p| clean(p)).collect(), ..spec.clone() };
    let m = repo.load_manifest(point_id)?;
    if let Some(t) = &spec.target {
        if !t.is_empty() && !crate::sys::is_absolute(t) {
            bail!("the restore folder must be an absolute path");
        }
    }
    // an ancestor directory entry of a selection is needed only to recreate metadata: skip it
    let sel: Vec<&Entry> = m.entries.iter().filter(|e| selected(&spec.paths, &e.path)).collect();
    if sel.is_empty() {
        bail!("nothing selected exists in restore point {point_id}");
    }
    let total: i64 = sel.iter().filter(|e| e.kind == "f").map(|e| e.size).sum();
    room_for(spec, &sel)?;
    let where_ = spec.target.clone().filter(|t| !t.is_empty()).unwrap_or_else(|| "the original location".into());
    rep.log(Level::Info, &format!("Restoring {} items ({}) from restore point {point_id} to {where_}", sel.len(), human_bytes(total)));
    let n = sel.len() as i64;
    rep.progress(&mut |pr, _| {
        pr.phase = "Restoring".into();
        pr.bytes_total = total;
        pr.bytes_done = 0;
        pr.files_total = n;
        pr.files_done = 0;
    });
    let chown = |p: &Path, e: &Entry| crate::sys::set_owner(p, e.uid, e.gid);
    let start = Instant::now();
    let mut out = RestoreOutcome::default();
    let mut dirs: Vec<(&Entry, PathBuf)> = Vec::new();
    // directories first so files land in place
    let mut ordered = sel.clone();
    ordered.sort_by_key(|e| (e.kind != "d", e.path.clone()));
    for e in ordered {
        check(rep)?;
        let mut d = restore_dest(spec, &e.path);
        let pc = e.path.clone();
        rep.progress(&mut |pr, _| pr.current = pc.clone());
        match e.kind.as_str() {
            "d" => {
                if let Err(err) = fs::create_dir_all(&d) {
                    out.problems += 1;
                    rep.log(Level::Warn, &format!("Cannot create {}: {err}", d.display()));
                }
                dirs.push((e, d));
            }
            "l" => {
                if let Some(p) = d.parent() {
                    let _ = fs::create_dir_all(p);
                }
                if fs::symlink_metadata(&d).is_ok() {
                    match spec.conflict {
                        Conflict::Skip => {
                            out.skipped += 1;
                            rep.progress(&mut |pr, _| pr.files_done += 1);
                            continue;
                        }
                        Conflict::Overwrite => {
                            let _ = fs::remove_file(&d);
                        }
                        Conflict::KeepBoth => d = keep_both_name(&d, point_id),
                    }
                }
                if let Err(err) = crate::sys::symlink(&e.link, &d) {
                    out.problems += 1;
                    rep.log(Level::Warn, &format!("Cannot create link {}: {err}", d.display()));
                }
                chown(&d, e);
            }
            "f" => {
                if fs::symlink_metadata(&d).is_ok() {
                    match spec.conflict {
                        Conflict::Skip => {
                            out.skipped += 1;
                            let sz = e.size;
                            rep.progress(&mut |pr, _| {
                                pr.bytes_done += sz;
                                pr.files_done += 1;
                            });
                            continue;
                        }
                        Conflict::Overwrite => {}
                        Conflict::KeepBoth => d = keep_both_name(&d, point_id),
                    }
                }
                match restore_file(repo, e, &d, rep, start) {
                    Ok(()) => {
                        chown(&d, e);
                        out.files += 1;
                        out.bytes += e.size;
                    }
                    Err(err) => {
                        if crate::is_cancelled(&err) || rep.cancelled() {
                            bail!(Cancelled);
                        }
                        let os = errors::os_error(&err);
                        if os.is_some_and(crate::errors::is_full) {
                            bail!("The restore stopped at {}: {}. {} before that are restored", d.display(), os.map(reason).unwrap_or_default(), crate::model::plural(out.files, "file"));
                        }
                        if os.is_some() && !repo.reachable() {
                            bail!(PlaceFailed(format!("The restore stopped because {} cannot be read: {}. {} before that are restored", repo.dir.display(), os.map(reason).unwrap_or_default(), crate::model::plural(out.files, "file"))));
                        }
                        out.problems += 1;
                        let why = os.map(reason).unwrap_or_else(|| format!("{err:#}"));
                        rep.log(Level::Error, &format!("{} was not restored: {why}", d.display()));
                    }
                }
            }
            _ => {}
        }
        rep.progress(&mut |pr, _| pr.files_done += 1);
    }
    // directory metadata last, deepest first, so file writes don't change it again
    dirs.sort_by(|a, b| b.1.cmp(&a.1));
    for (e, d) in dirs {
        let _ = crate::sys::set_mode(&d, unix_perm(e.mode));
        chown(&d, e);
        set_mtime(&d, e.mtime);
    }
    rep.log(
        Level::Info,
        &format!("Restore finished: {} files ({}) restored, {} skipped, {} problems", out.files, human_bytes(out.bytes), out.skipped, out.problems),
    );
    Ok(out)
}

/// Refuses a restore that cannot fit, before anything is written.
fn room_for(spec: &RestoreSpec, sel: &[&Entry]) -> Result<()> {
    // per filesystem: what is new there
    let mut need: HashMap<u64, (i64, PathBuf)> = HashMap::new();
    for e in sel.iter().filter(|e| e.kind == "f") {
        let d = restore_dest(spec, &e.path);
        if spec.conflict != Conflict::KeepBoth && fs::symlink_metadata(&d).is_ok() {
            continue;
        }
        let Some((dir, md)) = d.ancestors().skip(1).find_map(|a| Some((a, fs::metadata(a).ok()?))) else { continue };
        // Linux tells disks apart by device number; Windows by drive letter
        let disk = if cfg!(windows) { crate::sys::slash(dir).bytes().next().unwrap_or(0) as u64 } else { crate::sys::file_info(&md).3 };
        need.entry(disk).or_insert((0, dir.into())).0 += e.size;
    }
    for (n, dir) in need.values() {
        if let Ok(c) = crate::util::capacity_of(dir) {
            if c.total > 0 && *n > c.free {
                bail!("Not enough room for this restore: it needs {}, and {} has {} free. Nothing was restored", human_bytes(*n), dir.display(), human_bytes(c.free));
            }
        }
    }
    Ok(())
}

/// Writes one restored file: into a new temporary file next to it, checked against its
/// hash, then renamed over the target. The old file is replaced only by a complete, correct one.
fn restore_file(repo: &Repository, e: &Entry, d: &Path, rep: &dyn Reporter, start: Instant) -> Result<()> {
    if let Some(p) = d.parent() {
        fs::create_dir_all(p)?;
    }
    let src = repo.get(&e.hash)?;
    let tmp = PathBuf::from(format!("{}.lifeboat-tmp", d.display()));
    let res = (|| -> Result<()> {
        // a new file, never one (or a link) that somebody put there
        let _ = fs::remove_file(&tmp);
        let f = crate::sys::private(fs::OpenOptions::new().write(true).create_new(true), 0o600).open(&tmp)?;
        let mut out = io::BufWriter::with_capacity(1 << 20, f);
        let mut h = repo.new_hasher();
        let mut r = ReadProgress { inner: src, rep, start };
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let k = match r.read(&mut buf) {
                Ok(0) => break,
                Ok(k) => k,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    if e.get_ref().map(|i| i.is::<Cancelled>()).unwrap_or(false) {
                        bail!(Cancelled);
                    }
                    return Err(e.into());
                }
            };
            h.update(&buf[..k]);
            out.write_all(&buf[..k])?;
        }
        out.flush()?;
        if h.finish() != e.hash {
            bail!("its backup data is damaged (wrong checksum)");
        }
        Ok(())
    })();
    if let Err(err) = res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    let _ = crate::sys::set_mode(&tmp, unix_perm(e.mode));
    set_mtime(&tmp, e.mtime);
    if let Err(e) = fs::rename(&tmp, d) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

/// Sets access and modification time (ns since the epoch), not following symlinks.
pub fn set_mtime(p: &Path, ns: i64) {
    let t = std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_nanos(ns.max(0) as u64)).unwrap_or(std::time::UNIX_EPOCH);
    let _ = fs::set_times_nofollow(p, fs::FileTimes::new().set_accessed(t).set_modified(t));
}
