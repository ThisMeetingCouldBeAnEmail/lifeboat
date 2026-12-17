//! End-to-end tests of the engine on real files in temporary folders.

#[cfg(unix)]
use lifeboat_engine::manifest::{go_mode, Entry, Manifest};
use lifeboat_engine::model::*;
use lifeboat_engine::ops::{self, BackupSpec, Conflict, MemReporter, RestoreSpec};
use lifeboat_engine::repo::Repository;
use lifeboat_engine::runner::Ctx;
use lifeboat_engine::store::{self, Paths, Secrets};
use std::fs;
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

fn write(p: &Path, data: &[u8]) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, data).unwrap();
}

/// A little tree: text, a 3 MB pseudo-random file (several encryption frames), an empty
/// file, a symlink, an excluded file and a nested folder.
fn make_tree(root: &Path) {
    write(&root.join("docs/readme.txt"), b"hello lifeboat\n");
    write(&root.join("docs/notes/todo.md"), b"- back up\n- restore\n");
    let mut big = Vec::with_capacity(3 << 20);
    let mut x: u32 = 12345;
    for _ in 0..(3 << 20) {
        x = x.wrapping_mul(1103515245).wrapping_add(12345);
        big.push((x >> 16) as u8);
    }
    write(&root.join("data/big.bin"), &big);
    write(&root.join("data/empty"), b"");
    write(&root.join("data/log.txt"), "2026-12-14 03:00:00 INFO backup finished without problems\n".repeat(20000).as_bytes());
    write(&root.join("cache/skip.tmp"), b"temporary");
    // links and permission bits only exist as such on Linux
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("docs/readme.txt", root.join("link-to-readme")).unwrap();
        fs::set_permissions(root.join("docs/notes/todo.md"), fs::Permissions::from_mode(0o640)).unwrap();
    }
}

fn spec(src: &Path, force_full: bool) -> BackupSpec {
    BackupSpec {
        job_id: "job1".into(),
        job_name: "Test".into(),
        sources: vec![src.to_string_lossy().into()],
        excludes: vec!["*.tmp".into()],
        one_file_system: false,
        force_full,
        limit_bps: 0,
        workers: 0,
    }
}

fn rep() -> MemReporter {
    MemReporter::default()
}

fn assert_same_file(a: &Path, b: &Path) {
    assert_eq!(fs::read(a).unwrap(), fs::read(b).unwrap(), "{} vs {}", a.display(), b.display());
    let (ma, mb) = (fs::metadata(a).unwrap(), fs::metadata(b).unwrap());
    assert_eq!(ma.modified().unwrap(), mb.modified().unwrap(), "date of {}", b.display());
    #[cfg(unix)]
    assert_eq!(ma.mode() & 0o7777, mb.mode() & 0o7777, "mode of {}", b.display());
    #[cfg(windows)]
    assert_eq!(ma.permissions().readonly(), mb.permissions().readonly(), "read-only of {}", b.display());
}

fn restored(target: &Path, src: &Path, rel: &str) -> PathBuf {
    // whole-point restores to a folder keep the full original path (C:/x becomes C/x)
    target.join(lifeboat_engine::sys::relative(&lifeboat_engine::sys::slash(src))).join(rel)
}

fn roundtrip(level: i32, password: Option<&str>) {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    make_tree(&src);
    let repo_dir = t.path().join("dest/job1");
    let repo = Repository::create(&repo_dir, false, level, password).unwrap();

    // full backup
    let r = rep();
    let o1 = ops::backup(&repo, &spec(&src, false), &r).unwrap();
    assert_eq!(o1.kind, "full");
    assert_eq!(o1.stats.files, 5, "5 files (skip.tmp excluded)");
    assert_eq!(o1.warnings, 0, "{:?}", r.warnings());
    if level > 0 {
        assert!(o1.stats.bytes_written < o1.stats.bytes_read, "compression shrinks: {:?}", o1.stats);
    }

    // incremental: nothing changed -> nothing read, nothing written
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let o2 = ops::backup(&repo, &spec(&src, false), &rep()).unwrap();
    assert_eq!(o2.kind, "incremental");
    assert_eq!(o2.stats.unchanged, 5);
    assert_eq!(o2.stats.bytes_read, 0);
    assert_eq!(o2.stats.bytes_written, 0);

    // change one file, add one
    write(&src.join("docs/readme.txt"), b"hello lifeboat, version 2\n");
    write(&src.join("docs/new.txt"), b"brand new");
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let o3 = ops::backup(&repo, &spec(&src, false), &rep()).unwrap();
    assert_eq!(o3.kind, "incremental");
    assert_eq!(o3.stats.changed_files, 1);
    assert_eq!(o3.stats.new_files, 1);
    assert_eq!(o3.stats.unchanged, 4);
    assert_eq!(repo.point_ids().unwrap().len(), 3);

    // active full re-reads everything but stores nothing new (deduplicated)
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let o4 = ops::backup(&repo, &spec(&src, true), &rep()).unwrap();
    assert_eq!(o4.kind, "full");
    assert!(o4.stats.bytes_read >= 3 << 20);
    assert_eq!(o4.stats.bytes_written, 0);

    // integrity check of everything
    let v = ops::verify(&repo, &repo.point_ids().unwrap(), true, &rep()).unwrap();
    assert!(v.ok(), "{v:?}");
    assert_eq!(v.points, 4);

    // whole-point restore of the first point to another folder gives the old content
    let out = t.path().join("restore1");
    let ro = ops::restore(
        &repo,
        &o1.point_id,
        &RestoreSpec { paths: vec![], target: Some(out.to_string_lossy().into()), conflict: Conflict::Skip },
        &rep(),
    )
    .unwrap();
    assert_eq!(ro.problems, 0);
    assert_eq!(fs::read(restored(&out, &src, "docs/readme.txt")).unwrap(), b"hello lifeboat\n");
    assert_same_file(&src.join("data/big.bin"), &restored(&out, &src, "data/big.bin"));
    assert_same_file(&src.join("docs/notes/todo.md"), &restored(&out, &src, "docs/notes/todo.md"));
    #[cfg(unix)]
    assert_eq!(fs::read_link(restored(&out, &src, "link-to-readme")).unwrap(), Path::new("docs/readme.txt"));
    assert!(!restored(&out, &src, "cache/skip.tmp").exists());
    assert!(restored(&out, &src, "data/empty").exists());

    // file-level restore of one folder from the latest point lands directly in the target
    let out2 = t.path().join("restore2");
    let sel = src.join("docs").to_string_lossy().to_string();
    ops::restore(
        &repo,
        &o3.point_id,
        &RestoreSpec { paths: vec![sel], target: Some(out2.to_string_lossy().into()), conflict: Conflict::Skip },
        &rep(),
    )
    .unwrap();
    assert_eq!(fs::read(out2.join("docs/readme.txt")).unwrap(), b"hello lifeboat, version 2\n");
    assert_eq!(fs::read(out2.join("docs/new.txt")).unwrap(), b"brand new");
    assert!(!out2.join("data").exists());
}

#[test]
fn backup_incremental_restore_plain() {
    roundtrip(0, None);
}

#[test]
fn backup_incremental_restore_compressed() {
    roundtrip(3, None);
}

#[test]
fn backup_incremental_restore_encrypted() {
    roundtrip(3, Some("correct horse battery staple"));
}

#[test]
fn encryption_hides_content_and_needs_password() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    write(&src.join("secret.txt"), b"the launch code is 0000 0000 0000 0000");
    let dir = t.path().join("repo");
    let repo = Repository::create(&dir, false, 0, Some("pw1")).unwrap();
    let o = ops::backup(&repo, &spec(&src, false), &rep()).unwrap();
    // no plaintext anywhere in the repository
    for e in walkdir::WalkDir::new(&dir).into_iter().flatten().filter(|e| e.file_type().is_file()) {
        let b = fs::read(e.path()).unwrap();
        assert!(!b.windows(11).any(|w| w == b"launch code"), "plaintext in {}", e.path().display());
        assert!(!b.windows(10).any(|w| w == b"secret.txt"), "file name in {}", e.path().display());
    }
    // content ids are keyed, not plain SHA-256
    use sha2::Digest;
    let plain_id = hex::encode(sha2::Sha256::digest(b"the launch code is 0000 0000 0000 0000"));
    assert!(!repo.obj_path(&plain_id).exists());
    drop(repo);
    assert!(Repository::open(&dir, None).is_err());
    let e = Repository::open(&dir, Some("wrong")).err().unwrap().to_string();
    assert!(e.contains("wrong or missing encryption password"), "{e}");
    let repo = Repository::open(&dir, Some("pw1")).unwrap();
    let m = repo.load_manifest(&o.point_id).unwrap();
    assert!(m.entries.iter().any(|e| e.path.ends_with("secret.txt")));
}

#[test]
fn integrity_check_finds_and_heals_corruption() {
    for (level, pw) in [(0, None), (3, None), (3, Some("pw"))] {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src");
        make_tree(&src);
        let dir = t.path().join("repo");
        let repo = Repository::create(&dir, false, level, pw).unwrap();
        let o = ops::backup(&repo, &spec(&src, false), &rep()).unwrap();
        let m = repo.load_manifest(&o.point_id).unwrap();
        let big = m.entries.iter().find(|e| e.path.ends_with("big.bin")).unwrap().hash.clone();
        let small = m.entries.iter().find(|e| e.path.ends_with("todo.md")).unwrap().hash.clone();

        // flip one byte in the middle of the big object: same size, only a full check sees it
        let p = repo.obj_path(&big);
        let mut b = fs::read(&p).unwrap();
        let mid = b.len() / 2;
        b[mid] ^= 0x55;
        fs::write(&p, &b).unwrap();
        let quick = ops::verify(&repo, &[o.point_id.clone()], false, &rep()).unwrap();
        assert!(quick.ok(), "quick check only looks at presence and size");
        let full = ops::verify(&repo, &[o.point_id.clone()], true, &rep()).unwrap();
        assert!(!full.ok(), "level {level}: full check must find the flipped byte");
        assert_eq!(full.bad_points, vec![o.point_id.clone()]);
        assert!(!p.exists(), "damaged object set aside");

        // delete another object: the quick check finds it
        fs::remove_file(repo.obj_path(&small)).unwrap();
        let quick = ops::verify(&repo, &[o.point_id.clone()], false, &rep()).unwrap();
        assert!(quick.damaged.iter().any(|(path, why)| path.ends_with("todo.md") && why.contains("missing")));

        // restoring a damaged file fails loudly instead of writing garbage
        let out = t.path().join("out");
        let ro = ops::restore(
            &repo,
            &o.point_id,
            &RestoreSpec { paths: vec![], target: Some(out.to_string_lossy().into()), conflict: Conflict::Skip },
            &rep(),
        )
        .unwrap();
        assert_eq!(ro.problems, 2);

        // the next backup stores the missing data again and everything checks out
        let o2 = ops::backup(&repo, &spec(&src, false), &rep()).unwrap();
        let again = fs::metadata(src.join("data/big.bin")).unwrap().len() + fs::metadata(src.join("docs/notes/todo.md")).unwrap().len();
        assert_eq!(o2.stats.bytes_read as u64, again, "only the two damaged files are read again");
        let v = ops::verify(&repo, &[o2.point_id.clone()], true, &rep()).unwrap();
        assert!(v.ok(), "{v:?}");
    }
}

#[test]
fn damaged_manifest_is_reported() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    make_tree(&src);
    let repo = Repository::create(&t.path().join("repo"), false, 3, None).unwrap();
    let o = ops::backup(&repo, &spec(&src, false), &rep()).unwrap();
    let p = t.path().join("repo/points").join(format!("{}.lbp", o.point_id));
    let mut b = fs::read(&p).unwrap();
    b.truncate(b.len() / 2);
    fs::write(&p, b).unwrap();
    let v = ops::verify(&repo, &[o.point_id.clone()], true, &rep()).unwrap();
    assert_eq!(v.bad_points, vec![o.point_id]);
}

#[test]
fn retention_keeps_n_points_and_frees_data() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    let repo = Repository::create(&t.path().join("repo"), false, 0, None).unwrap();
    let mut ids = Vec::new();
    for i in 0..4 {
        write(&src.join("f.txt"), format!("version {i}").as_bytes());
        write(&src.join("same.txt"), b"never changes");
        ids.push(ops::backup(&repo, &spec(&src, false), &rep()).unwrap().point_id);
        std::thread::sleep(std::time::Duration::from_millis(1100));
    }
    assert_eq!(repo.object_index().unwrap().len(), 5);
    let removed = ops::apply_retention(&repo, 2, &rep()).unwrap();
    assert_eq!(removed, ids[..2].to_vec());
    assert_eq!(repo.point_ids().unwrap(), ids[2..].to_vec());
    assert_eq!(repo.object_index().unwrap().len(), 3, "versions 0 and 1 of f.txt are gone");
    assert!(ops::verify(&repo, &repo.point_ids().unwrap(), true, &rep()).unwrap().ok());
}

#[test]
fn restore_conflict_policies() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    write(&src.join("a.txt"), b"backed up");
    let repo = Repository::create(&t.path().join("repo"), false, 3, None).unwrap();
    let o = ops::backup(&repo, &spec(&src, false), &rep()).unwrap();
    write(&src.join("a.txt"), b"edited later");
    let orig = |c| RestoreSpec { paths: vec![src.join("a.txt").to_string_lossy().into()], target: None, conflict: c };

    let r = ops::restore(&repo, &o.point_id, &orig(Conflict::Skip), &rep()).unwrap();
    assert_eq!(r.skipped, 1);
    assert_eq!(fs::read(src.join("a.txt")).unwrap(), b"edited later");

    ops::restore(&repo, &o.point_id, &orig(Conflict::KeepBoth), &rep()).unwrap();
    assert_eq!(fs::read(src.join("a.txt")).unwrap(), b"edited later");
    let copy = src.join(format!("a (restored {}).txt", o.point_id));
    assert_eq!(fs::read(copy).unwrap(), b"backed up");

    ops::restore(&repo, &o.point_id, &orig(Conflict::Overwrite), &rep()).unwrap();
    assert_eq!(fs::read(src.join("a.txt")).unwrap(), b"backed up");
}

#[test]
fn restore_destination_mapping() {
    let s = RestoreSpec { paths: vec!["/home/u/Docs".into()], target: Some("/tmp/out".into()), conflict: Conflict::Skip };
    assert_eq!(ops::restore_dest(&s, "/home/u/Docs/a/b.txt"), PathBuf::from("/tmp/out/Docs/a/b.txt"));
    let s = RestoreSpec { paths: vec![], target: Some("/tmp/out".into()), conflict: Conflict::Skip };
    assert_eq!(ops::restore_dest(&s, "/home/u/x"), PathBuf::from("/tmp/out/home/u/x"));
    let s = RestoreSpec { paths: vec![], target: None, conflict: Conflict::Skip };
    assert_eq!(ops::restore_dest(&s, "/home/u/x"), PathBuf::from("/home/u/x"));
}

/// A repository written the way Lifeboat 3 / BackupMgr 2.x (Go) writes it.
#[cfg(unix)]
fn make_legacy_repo(dir: &Path, src: &Path) -> String {
    use sha2::Digest;
    fs::create_dir_all(dir.join("points")).unwrap();
    let mut m = Manifest { version: 1, job_id: "legacy1".into(), job_name: "Old job".into(), ..Default::default() };
    m.sources = vec![src.to_string_lossy().into()];
    for (rel, data) in [("hello.txt", &b"from the go version"[..]), ("sub/x.bin", &[0u8, 1, 2, 3, 255][..])] {
        let p = src.join(rel);
        write(&p, data);
        let h = hex::encode(sha2::Sha256::digest(data));
        write(&dir.join("objects").join(&h[..2]).join(&h), data);
        let md = fs::symlink_metadata(&p).unwrap();
        m.entries.push(Entry {
            path: p.to_string_lossy().into(),
            kind: "f".into(),
            size: data.len() as i64,
            mode: go_mode(md.mode()),
            mtime: md.mtime() * 1_000_000_000 + md.mtime_nsec(),
            uid: md.uid(),
            gid: md.gid(),
            hash: h,
            ..Default::default()
        });
    }
    let md = fs::metadata(src).unwrap();
    m.entries.insert(0, Entry { path: src.to_string_lossy().into(), kind: "d".into(), mode: go_mode(md.mode()), ..Default::default() });
    // Go writes "created" as RFC 3339 and the zero time as 0001-01-01
    let mut v = serde_json::to_value(&m).unwrap();
    v["created"] = "2026-12-14T16:57:22.860841919+01:00".into();
    let mut zw = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    zw.write_all(serde_json::to_string(&v).unwrap().as_bytes()).unwrap();
    fs::write(dir.join("points/20261214-165722.json.gz"), zw.finish().unwrap()).unwrap();
    "20261214-165722".into()
}

// Lifeboat 3 only ever ran on Linux.
#[cfg(unix)]
#[test]
fn lifeboat3_repository_stays_compatible() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    let dir = t.path().join("BackupMgr/legacy1");
    let old_point = make_legacy_repo(&dir, &src);

    let repo = Repository::open(&dir, None).unwrap();
    assert!(repo.is_legacy());
    assert!(ops::verify(&repo, &[old_point.clone()], true, &rep()).unwrap().ok());

    // restore an old point
    let out = t.path().join("out");
    ops::restore(&repo, &old_point, &RestoreSpec { paths: vec![], target: Some(out.to_string_lossy().into()), conflict: Conflict::Skip }, &rep()).unwrap();
    assert_eq!(fs::read(restored(&out, &src, "hello.txt")).unwrap(), b"from the go version");

    // continue the chain: incremental on top of the Go point, still in the old format
    write(&src.join("added.txt"), b"added by lifeboat 4");
    let o = ops::backup(&repo, &BackupSpec { job_id: "legacy1".into(), ..spec(&src, false) }, &rep()).unwrap();
    assert_eq!(o.kind, "incremental");
    assert_eq!(o.stats.unchanged, 2);
    assert!(!dir.join("repo.json").exists(), "no format-2 marker");
    assert!(dir.join("points").join(format!("{}.json.gz", o.point_id)).exists());
    // the new point is plain gzip JSON with raw SHA-256 objects, as the old version expects
    let raw = fs::read(dir.join("points").join(format!("{}.json.gz", o.point_id))).unwrap();
    let mut s = String::new();
    std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(&raw[..]), &mut s).unwrap();
    let v: serde_json::Value = serde_json::from_str(&s).unwrap();
    let added = v["entries"].as_array().unwrap().iter().find(|e| e["p"].as_str().unwrap().ends_with("added.txt")).unwrap();
    let h = added["h"].as_str().unwrap();
    use sha2::Digest;
    assert_eq!(h, hex::encode(sha2::Sha256::digest(b"added by lifeboat 4")));
    assert_eq!(fs::read(dir.join("objects").join(&h[..2]).join(h)).unwrap(), b"added by lifeboat 4");
    assert!(added.get("z").is_none());
}

#[test]
fn runner_session_end_to_end() {
    let t = tempfile::tempdir().unwrap();
    let paths = Paths::at(t.path(), Scope::User);
    paths.ensure().unwrap();
    let src = t.path().join("src");
    make_tree(&src);
    fs::create_dir_all(t.path().join("usbdisk")).unwrap();
    let dest = Destination { id: "d1".into(), name: "Disk".into(), path: t.path().join("usbdisk").to_string_lossy().into(), ..Default::default() };
    let job = Job {
        id: "j1".into(),
        name: "Documents".into(),
        sources: vec![src.to_string_lossy().into()],
        destination: "d1".into(),
        encrypted: true,
        verify_after: VerifyMode::Full,
        retention: 2,
        created: Some(chrono::Local::now()),
        ..Default::default()
    };
    let cfg = Config { jobs: vec![job], destinations: vec![dest], ..Default::default() };
    store::save_config(&paths, &cfg).unwrap();
    let mut secrets = Secrets::default();
    let ctx = Ctx { paths: &paths, cfg: &cfg, secrets: &secrets, echo: false };
    // encrypted job without a password fails clearly
    let s = ctx.backup("j1", "manual", false).unwrap();
    assert_eq!(s.status, "Failed");
    assert!(s.message.contains("password"), "{}", s.message);

    secrets.set(&Secrets::job_key("j1"), "s3cret");
    store::save_secrets(&paths, &secrets).unwrap();
    let ctx = Ctx { paths: &paths, cfg: &cfg, secrets: &secrets, echo: false };
    for _ in 0..3 {
        let s = ctx.backup("j1", "schedule", false).unwrap();
        assert_eq!(s.status, "Success", "{} {:?}", s.message, s.log);
        std::thread::sleep(std::time::Duration::from_millis(1100));
    }
    let st = store::load_state(&paths).unwrap().jobs["j1"].clone();
    assert_eq!(st.points.len(), 2, "retention 2");
    assert_eq!(st.points[0].kind, "incremental");
    assert!(st.points.iter().all(|p| p.verified == "ok"));
    assert_eq!(st.last_status, "Success");
    assert!(st.last_success.is_some() && st.last_attempt.is_some());
    assert!(st.repo_bytes > 0 && st.dest_total > 0);
    let h = lifeboat_engine::health::evaluate(&cfg.jobs[0], &st, chrono::Local::now());
    assert!(h.issues.iter().all(|i| i.level != lifeboat_engine::health::HealthLevel::Critical), "{h:?}");

    let v = ctx.verify("j1", None, true, "manual").unwrap();
    assert_eq!(v.status, "Success", "{}", v.message);
    assert!(store::load_state(&paths).unwrap().jobs["j1"].last_health_check.is_some());

    let out = t.path().join("restored");
    let r = ctx
        .restore("j1", &st.points[1].id, &RestoreSpec { paths: vec![], target: Some(out.to_string_lossy().into()), conflict: Conflict::Skip })
        .unwrap();
    assert_eq!(r.status, "Success", "{}", r.message);
    assert_same_file(&src.join("data/big.bin"), &restored(&out, &src, "data/big.bin"));

    let sessions = store::list_sessions(&paths, 50, true);
    assert_eq!(sessions.len(), 6);
    assert!(sessions.iter().all(|s| s.status != "Running" && !s.log.is_empty()));

    // a cancel request stops a running backup
    let src2 = t.path().join("src");
    write(&src2.join("more.bin"), &vec![7u8; 8 << 20]);
    let paths2 = paths.clone();
    let h = std::thread::spawn(move || {
        for _ in 0..200 {
            std::thread::sleep(std::time::Duration::from_millis(5));
            for s in store::list_sessions(&paths2, 1, false) {
                if s.status == "Running" {
                    store::request_cancel(&paths2, &s.id).unwrap();
                    return;
                }
            }
        }
    });
    let s = ctx.backup("j1", "manual", true).unwrap();
    h.join().unwrap();
    assert!(s.status == "Stopped" || s.status == "Success", "{}", s.status);
}

#[test]
fn import_lifeboat3_state() {
    let json = br#"{
      "repos":[{"id":"r1","name":"NAS","kind":"smb","server":"//nas/backup","subpath":"pc","username":"alex","password":"pw","domain":"","smbVersion":"3.0","path":"","created":"2026-12-14T16:57:11+01:00"},
               {"id":"r2","name":"USB","kind":"removable","drives":[{"uuid":"AAAA-1111","label":"Blue","lastBackup":null}]}],
      "jobs":[{"id":"j1","name":"Home","sources":["/home/alex"],"excludes":["*.tmp"],"repoId":"r1",
               "schedule":{"mode":"weekly","time":"03:00","days":[1,3],"everyHours":0},"retention":7,"verify":"full","export":"",
               "enabled":true,"created":"2026-12-01T10:00:00+01:00","lastRun":"2026-12-14T03:00:00+01:00","lastStatus":"Error",
               "points":[{"id":"20261210-030000","created":"2026-12-10T03:00:00+01:00","files":10,"size":100,"written":100,"status":"Success","verified":"ok"}]}],
      "settings":{"passwordHash":"x","salt":"y","listen":":8080","maxConcurrent":2}}"#;
    let imp = lifeboat_engine::legacy::import_state(json).unwrap();
    assert_eq!(imp.destinations.len(), 2);
    let nas = &imp.destinations[0];
    assert_eq!((nas.kind, nas.folder.as_str(), nas.subpath.as_str()), (DestKind::Smb, "BackupMgr", "pc"));
    assert_eq!(imp.secrets.get("dest:r1"), Some("pw"));
    assert_eq!(imp.destinations[1].drives[0].label, "Blue");
    let j = &imp.jobs[0];
    assert!(j.legacy && j.scope == Scope::System);
    assert_eq!(j.schedule.mode, ScheduleMode::Weekly);
    assert_eq!(j.schedule.days, vec![1, 3]);
    assert_eq!(j.verify_after, VerifyMode::Full);
    assert_eq!(j.retention, 7);
    let st = &imp.states["j1"];
    assert_eq!(st.last_status, "Failed");
    assert_eq!(st.points.len(), 1);
}

// ------------------------------------------------------------------ Lifeboat 5

fn tick() {
    std::thread::sleep(std::time::Duration::from_millis(1100)); // point ids have seconds
}

#[test]
fn pins_survive_retention_and_stay_private() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    write(&src.join("a.txt"), b"one");
    let dir = t.path().join("repo");
    let repo = Repository::create(&dir, false, 3, Some("secret password")).unwrap();
    let first = ops::backup(&repo, &spec(&src, false), &rep()).unwrap().point_id;
    repo.set_pin(&first, Some("before the move")).unwrap();
    for i in 0..2 {
        tick();
        write(&src.join("a.txt"), format!("version {i}").as_bytes());
        ops::backup(&repo, &spec(&src, false), &rep()).unwrap();
    }
    let dropped = ops::apply_retention(&repo, 1, &rep()).unwrap();
    assert_eq!(dropped.len(), 1);
    assert_eq!(repo.point_ids().unwrap()[0], first);
    assert!(ops::verify(&repo, &repo.point_ids().unwrap(), true, &rep()).unwrap().ok(), "pinned data is still there");
    assert!(!fs::read(dir.join("pins")).unwrap().windows(6).any(|w| w == b"before"), "notes are encrypted");
    // unreadable pins: retention must not delete anything
    fs::write(dir.join("pins"), b"garbage").unwrap();
    assert!(ops::apply_retention(&repo, 1, &rep()).is_err());
    assert_eq!(repo.point_ids().unwrap().len(), 2);
}

#[test]
fn rehearsal_restores_and_notices_damage() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    make_tree(&src);
    let repo = Repository::create(&t.path().join("repo"), false, 3, None).unwrap();
    let id = ops::backup(&repo, &spec(&src, false), &rep()).unwrap().point_id;
    let o = ops::rehearse(&repo, &id, 25, 1 << 30, &rep()).unwrap();
    assert_eq!((o.files, o.compared, o.failed.len()), (5, 5, 0));
    let m = repo.load_manifest(&id).unwrap();
    let e = m.entries.iter().find(|e| e.path.ends_with("big.bin")).unwrap();
    fs::write(repo.obj_path(&e.hash), b"broken").unwrap();
    assert_eq!(ops::rehearse(&repo, &id, 25, 1 << 30, &rep()).unwrap().failed.len(), 1);
}

#[test]
fn estimate_matches_the_backup() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    make_tree(&src);
    let e = ops::estimate(&spec(&src, false), &|| false).unwrap();
    let repo = Repository::create(&t.path().join("repo"), false, 3, None).unwrap();
    let o = ops::backup(&repo, &spec(&src, false), &rep()).unwrap();
    assert_eq!((e.files, e.bytes), (o.stats.files, o.stats.total_bytes));
    assert!(e.largest[0].0.ends_with("/data"), "{:?}", e.largest);
}

struct Bench {
    t: tempfile::TempDir,
    paths: Paths,
    cfg: Config,
}

fn bench(edit: impl FnOnce(&mut Job, &Path)) -> Bench {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    for i in 0..60 {
        write(&src.join(format!("f{i}.txt")), format!("file {i}").as_bytes());
    }
    let paths = Paths::at(t.path(), Scope::User);
    paths.ensure().unwrap();
    fs::create_dir_all(t.path().join("disk")).unwrap();
    let mut job = Job { id: "j1".into(), name: "Notes".into(), sources: vec![src.to_string_lossy().into()], destination: "d1".into(), ..Default::default() };
    edit(&mut job, t.path());
    let d = Destination { id: "d1".into(), name: "Disk".into(), path: t.path().join("disk").to_string_lossy().into(), ..Default::default() };
    Bench { paths, cfg: Config { jobs: vec![job], destinations: vec![d], ..Default::default() }, t }
}

impl Bench {
    fn with<T>(&self, f: impl FnOnce(&Ctx) -> T) -> T {
        f(&Ctx { paths: &self.paths, cfg: &self.cfg, secrets: &Secrets::default(), echo: false })
    }
    fn state(&self) -> store::JobState {
        store::load_state(&self.paths).unwrap().jobs["j1"].clone()
    }
}

#[test]
fn unusual_change_pins_the_point_before() {
    let b = bench(|j, _| j.retention = 1);
    b.with(|c| c.backup("j1", "manual", false)).unwrap();
    for i in 0..60 {
        write(&b.t.path().join(format!("src/f{i}.txt")), b"ENCRYPTED BY SOMETHING NASTY");
    }
    tick();
    let s = b.with(|c| c.backup("j1", "manual", false)).unwrap();
    assert_eq!(s.status, store::ST_WARNING, "{}", s.message);
    let st = b.state();
    assert!(st.unusual.contains("60 of 60"), "{}", st.unusual);
    assert_eq!(st.points.len(), 2, "retention of 1 kept the pinned point");
    assert!(st.points[0].pinned);
    // the pin blocks deletion until it is removed
    let id = st.points[0].id.clone();
    assert!(b.with(|c| c.delete_point("j1", &id)).is_err());
    b.with(|c| c.pin("j1", &id, None)).unwrap();
    b.with(|c| c.delete_point("j1", &id)).unwrap();
    assert_eq!(b.state().points.len(), 1);
}

// The commands are written for sh.
#[cfg(unix)]
#[test]
fn hooks_run_and_after_always_runs() {
    let b = bench(|j, t| {
        j.run_before = format!("echo \"$LIFEBOAT_JOB\" > '{}/before'", t.display());
        j.run_after = format!("echo $LIFEBOAT_STATUS >> '{}/after'", t.display());
    });
    assert_eq!(b.with(|c| c.backup("j1", "manual", false)).unwrap().status, store::ST_SUCCESS);
    assert_eq!(fs::read_to_string(b.t.path().join("before")).unwrap(), "Notes\n");
    let mut b = b;
    b.cfg.jobs[0].run_before = "echo db is down; exit 3".into();
    let s = b.with(|c| c.backup("j1", "manual", false)).unwrap();
    assert_eq!(s.status, store::ST_FAILED);
    assert!(s.log.iter().any(|l| l.msg.contains("db is down")));
    assert_eq!(fs::read_to_string(b.t.path().join("after")).unwrap(), "success\nfailed\n");
}

#[test]
fn backups_of_a_lost_job_can_be_adopted() {
    let mut b = bench(|_, _| {});
    b.with(|c| c.backup("j1", "manual", false)).unwrap();
    b.cfg.jobs.clear();
    let found = lifeboat_engine::runner::find_repositories(&b.cfg.destinations[0], None, &[], None).unwrap();
    assert_eq!((found.len(), found[0].job_name.as_str(), found[0].points), (1, "Notes", 1));
    b.cfg.jobs.push(found[0].adopt("d1"));
    assert_eq!(b.cfg.jobs[0].schedule.mode, ScheduleMode::Manual);
    assert_eq!(b.with(|c| c.rescan("j1")).unwrap().len(), 1);
    let out = b.with(|c| c.extract("j1", &c.rescan("j1").unwrap()[0].id, &format!("{}/f7.txt", c.cfg.jobs[0].sources[0]), &b.t.path().join("look"))).unwrap();
    assert_eq!(fs::read(out).unwrap(), b"file 7");
    // a job that is still configured is not offered
    assert!(lifeboat_engine::runner::find_repositories(&b.cfg.destinations[0], None, &["j1".into()], None).unwrap().is_empty());
}

#[test]
fn lifeboat4_config_keeps_its_behaviour() {
    let j: Job = serde_json::from_str(r#"{"id":"x","name":"Old","retention":14,"health_check_days":30}"#).unwrap();
    assert!(j.thin.is_off() && j.run_before.is_empty() && j.limit_mbps == 0 && j.rehearse_days == 0 && !j.wait_for_power);
}

#[test]
fn second_copy_survives_the_loss_of_the_first() {
    let mut b = bench(|j, _| {
        j.copy_to = "d2".into();
        j.retention = 2;
        j.encrypted = true;
    });
    let second = b.t.path().join("disk2");
    fs::create_dir_all(&second).unwrap();
    b.cfg.destinations.push(Destination { id: "d2".into(), name: "Second".into(), path: second.to_string_lossy().into(), ..Default::default() });
    let mut secrets = Secrets::default();
    secrets.set("job:j1", "a long password");
    let ctx = Ctx { paths: &b.paths, cfg: &b.cfg, secrets: &secrets, echo: false };
    for i in 0..3 {
        write(&b.t.path().join("src/f1.txt"), format!("edit {i}").as_bytes());
        let s = ctx.backup("j1", "manual", false).unwrap();
        assert_eq!(s.status, store::ST_SUCCESS, "{} {:?}", s.message, s.log);
        tick();
    }
    assert!(b.state().last_copy.is_some());
    let copy = Repository::open(&second.join("Lifeboat/j1"), Some("a long password")).unwrap();
    let ids = copy.point_ids().unwrap();
    assert_eq!(ids.len(), 2, "retention reaches the copy");
    assert!(ops::verify(&copy, &ids, true, &rep()).unwrap().ok(), "the copy is complete");
    assert_eq!(copy.object_index().unwrap().len(), Repository::open(&b.t.path().join("disk/Lifeboat/j1"), Some("a long password")).unwrap().object_index().unwrap().len());

    // the first place is gone: browsing and restoring go on from the copy
    fs::rename(b.t.path().join("disk"), b.t.path().join("stolen")).unwrap();
    assert_eq!(ctx.manifest("j1", &ids[1]).unwrap().stats.files, 60);
    let out = b.t.path().join("back");
    let s = ctx.restore("j1", &ids[1], &RestoreSpec { paths: vec![], target: Some(out.to_string_lossy().into()), conflict: Conflict::Skip }).unwrap();
    assert_eq!(s.status, store::ST_SUCCESS, "{}", s.message);
    assert_eq!(fs::read(restored(&out, &b.t.path().join("src"), "f1.txt")).unwrap(), b"edit 2");
    // an empty replacement disk must not wipe the copy
    fs::create_dir_all(b.t.path().join("disk")).unwrap();
    let fresh = Repository::create(&b.t.path().join("disk/Lifeboat/j1"), false, 3, Some("a long password")).unwrap();
    assert!(ops::copy_repository(&fresh, &second.join("Lifeboat/j1"), &rep()).is_err());
    assert_eq!(copy.point_ids().unwrap().len(), 2);
}

/// Deletes some files as soon as the first one is being read.
struct Deleter(MemReporter, Vec<PathBuf>);

impl ops::Reporter for Deleter {
    fn log(&self, level: store::Level, msg: &str) {
        self.0.log(level, msg)
    }
    fn progress(&self, f: &mut dyn FnMut(&mut store::Progress, &mut store::Stats)) {
        self.0.progress(f);
        let reading = self.0.prog.lock().unwrap().0.current.ends_with("a.txt");
        if reading {
            self.1.iter().for_each(|p| drop(fs::remove_file(p)));
        }
    }
    fn cancelled(&self) -> bool {
        false
    }
}

#[test]
fn a_few_vanished_files_are_normal_many_are_not() {
    for (n, warnings) in [(3, 0), (30, 10)] {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src");
        write(&src.join("a.txt"), b"stays");
        let gone: Vec<PathBuf> = (0..n).map(|i| src.join(format!("b{i}.log"))).collect();
        gone.iter().for_each(|p| write(p, b"x"));
        let repo = Repository::create(&t.path().join("repo"), false, 1, None).unwrap();
        let o = ops::backup(&repo, &BackupSpec { workers: 1, ..spec(&src, false) }, &Deleter(MemReporter::default(), gone)).unwrap();
        assert_eq!(o.warnings, warnings, "{n} vanished");
        assert_eq!(repo.load_manifest(&o.point_id).unwrap().entries.iter().filter(|e| e.kind == "f").count(), 1);
    }
}

// ------------------------------------------------------------------ when things go wrong

/// Runs `then` once, when the file `at` is being worked on.
struct Midway<'a> {
    inner: MemReporter,
    at: &'a str,
    then: std::sync::Mutex<Option<Box<dyn FnOnce() + Send + 'a>>>,
}

impl ops::Reporter for Midway<'_> {
    fn log(&self, level: store::Level, msg: &str) {
        self.inner.log(level, msg)
    }
    fn progress(&self, f: &mut dyn FnMut(&mut store::Progress, &mut store::Stats)) {
        self.inner.progress(f);
        if self.inner.prog.lock().unwrap().0.current.ends_with(self.at) {
            if let Some(f) = self.then.lock().unwrap().take() {
                f();
            }
        }
    }
    fn cancelled(&self) -> bool {
        false
    }
}

fn midway<'a>(at: &'a str, then: impl FnOnce() + Send + 'a) -> Midway<'a> {
    Midway { inner: MemReporter::default(), at, then: std::sync::Mutex::new(Some(Box::new(then))) }
}

fn aside(repo: &Path) -> usize {
    walkdir::WalkDir::new(repo).into_iter().flatten().filter(|e| e.path().to_string_lossy().ends_with(".corrupt")).count()
}

#[test]
fn losing_the_place_stops_the_backup_and_keeps_what_is_there() {
    let t = tempfile::tempdir().unwrap();
    let (src, dir, away) = (t.path().join("src"), t.path().join("repo"), t.path().join("away"));
    (0..30).for_each(|i| write(&src.join(format!("f{i:02}")), format!("one {i}").as_bytes()));
    let repo = Repository::create(&dir, false, 1, None).unwrap();
    ops::backup(&repo, &spec(&src, false), &rep()).unwrap();
    (0..30).for_each(|i| write(&src.join(format!("f{i:02}")), format!("number two {i}").as_bytes()));
    let r = midway("f10", || fs::rename(&dir, &away).unwrap());
    let e = ops::backup(&repo, &BackupSpec { workers: 1, ..spec(&src, false) }, &r).map(|o| o.point_id).unwrap_err();
    let text = format!("{e:#}");
    assert!(text.contains("no restore point was made") && text.contains("not found, error"), "{text}");
    let _ = fs::remove_dir_all(&dir);
    fs::rename(&away, &dir).unwrap();
    assert_eq!(repo.point_ids().unwrap().len(), 1);
    assert!(ops::verify(&repo, &repo.point_ids().unwrap(), true, &rep()).unwrap().ok());
}

#[test]
fn losing_the_place_is_not_damage() {
    let t = tempfile::tempdir().unwrap();
    let (src, dir, away) = (t.path().join("src"), t.path().join("repo"), t.path().join("away"));
    (0..40).for_each(|i| write(&src.join(format!("f{i:02}")), format!("one {i}").as_bytes()));
    let repo = Repository::create(&dir, false, 1, None).unwrap();
    ops::backup(&repo, &spec(&src, false), &rep()).unwrap();
    let ids = repo.point_ids().unwrap();
    let r = midway("f20", || fs::rename(&dir, &away).unwrap());
    let e = ops::verify(&repo, &ids, true, &r).map(|_| ()).unwrap_err();
    assert!(format!("{e:#}").contains("Nothing was marked as damaged"), "{e:#}");
    fs::rename(&away, &dir).unwrap();
    assert_eq!(aside(&dir), 0);
    assert!(ops::verify(&repo, &ids, true, &rep()).unwrap().ok());
}

#[test]
fn another_compression_level_is_not_damage() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    let text: Vec<u8> = (0..40_000u32).flat_map(|i| format!("{} ", i * i % 977).into_bytes()).collect();
    write(&src.join("a"), &text);
    let mut repo = Repository::create(&t.path().join("repo"), false, 1, None).unwrap();
    ops::backup(&repo, &spec(&src, false), &rep()).unwrap();
    repo.set_level(19);
    let o = ops::backup(&repo, &spec(&src, true), &rep()).unwrap();
    assert_eq!(o.stats.bytes_written, 0, "the content is there already");
    for full in [false, true] {
        assert!(ops::verify(&repo, &repo.point_ids().unwrap(), full, &rep()).unwrap().ok());
    }
    // a file cut off by a crash is noticed and replaced by the next full read
    let id = repo.load_manifest(&o.point_id).unwrap().entries.iter().find(|e| e.kind == "f").unwrap().hash.clone();
    fs::OpenOptions::new().write(true).open(repo.obj_path(&id)).unwrap().set_len(50).unwrap();
    tick();
    ops::backup(&repo, &spec(&src, true), &rep()).unwrap();
    assert!(ops::verify(&repo, &repo.point_ids().unwrap(), false, &rep()).unwrap().ok());
}

#[test]
fn a_key_file_is_never_written_over() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("repo");
    Repository::create(&dir, false, 1, Some("first password")).unwrap();
    let before = fs::read(dir.join("repo.json")).unwrap();
    assert!(Repository::create(&dir, false, 1, Some("first password")).is_err());
    assert_eq!(fs::read(dir.join("repo.json")).unwrap(), before);
    #[cfg(unix)]
    if unsafe { libc::geteuid() } != 0 {
        // a folder that cannot be looked into is an error, not an empty folder
        fs::set_permissions(t.path(), fs::Permissions::from_mode(0o000)).unwrap();
        let r = Repository::find(&dir);
        fs::set_permissions(t.path(), fs::Permissions::from_mode(0o700)).unwrap();
        assert!(format!("{:#}", r.unwrap_err()).contains("permission denied"));
    }
}

#[test]
fn a_damaged_original_does_not_replace_the_good_copy() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    make_tree(&src);
    let repo = Repository::create(&t.path().join("repo"), false, 3, None).unwrap();
    let o = ops::backup(&repo, &spec(&src, false), &rep()).unwrap();
    let to = t.path().join("copy");
    ops::copy_repository(&repo, &to, &rep()).unwrap();
    let id = repo.load_manifest(&o.point_id).unwrap().entries.iter().find(|e| e.kind == "f" && e.size > 100).unwrap().hash.clone();
    fs::OpenOptions::new().write(true).open(repo.obj_path(&id)).unwrap().set_len(20).unwrap();
    let r = rep();
    ops::copy_repository(&repo, &to, &r).unwrap();
    assert!(r.warnings().iter().any(|w| w.contains("keeps its own version")), "{:?}", r.warnings());
    let copy = Repository::open(&to, None).unwrap();
    assert!(ops::verify(&copy, &copy.point_ids().unwrap(), true, &rep()).unwrap().ok());
}

#[test]
fn an_unmounted_disk_is_not_a_new_start() {
    let b = bench(|_, _| {});
    b.with(|c| c.backup("j1", "manual", false)).unwrap();
    let disk = b.t.path().join("disk");
    fs::rename(&disk, b.t.path().join("real")).unwrap();
    fs::create_dir(&disk).unwrap();
    tick();
    let s = b.with(|c| c.backup("j1", "manual", false)).unwrap();
    assert_eq!(s.status, store::ST_FAILED);
    assert!(s.message.contains("may not be mounted") && s.message.contains("1 restore point should"), "{}", s.message);
    assert_eq!(b.state().points.len(), 1, "what is known stays known");
    assert!(!disk.join("Lifeboat/j1").exists(), "nothing was written to the empty folder");
    // unless asked to
    assert_eq!(b.with(|c| c.backup("j1", "manual", true)).unwrap().status, store::ST_SUCCESS);
}

#[test]
fn a_missing_folder_stops_the_clean_up() {
    let b = bench(|j, t| {
        j.retention = 1;
        j.sources.push(t.join("extra").to_string_lossy().into());
    });
    write(&b.t.path().join("extra/x"), b"x");
    b.with(|c| c.backup("j1", "manual", false)).unwrap();
    fs::remove_dir_all(b.t.path().join("extra")).unwrap();
    tick();
    let s = b.with(|c| c.backup("j1", "manual", false)).unwrap();
    assert_eq!(s.status, store::ST_WARNING);
    assert_eq!(b.state().points.len(), 2, "the point with the folder stays");
}

// Creating links needs extra rights on Windows.
#[cfg(unix)]
#[test]
fn a_restore_never_follows_a_planted_link() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    write(&src.join("a"), b"mine");
    let repo = Repository::create(&t.path().join("repo"), false, 1, None).unwrap();
    let o = ops::backup(&repo, &spec(&src, false), &rep()).unwrap();
    write(&t.path().join("victim"), b"untouched");
    fs::remove_file(src.join("a")).unwrap();
    std::os::unix::fs::symlink(t.path().join("victim"), src.join("a.lifeboat-tmp")).unwrap();
    ops::restore(&repo, &o.point_id, &RestoreSpec::default(), &rep()).unwrap();
    assert_eq!(fs::read(t.path().join("victim")).unwrap(), b"untouched");
    assert_eq!(fs::read(src.join("a")).unwrap(), b"mine");
}

#[test]
fn many_at_once_gives_the_same_backup() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    for i in 0..400 {
        write(&src.join(format!("d{}/f{i}", i % 7)), format!("content {}", i % 150).repeat(i + 1).as_bytes());
    }
    let mut seen = Vec::new();
    for workers in [1, 16] {
        let repo = Repository::create(&t.path().join(format!("repo{workers}")), false, 1, None).unwrap();
        let o = ops::backup(&repo, &BackupSpec { workers, ..spec(&src, false) }, &rep()).unwrap();
        assert!(ops::verify(&repo, &repo.point_ids().unwrap(), true, &rep()).unwrap().ok());
        assert_eq!((o.stats.files, o.stats.new_files, o.warnings), (400, 400, 0));
        seen.push(repo.load_manifest(&o.point_id).unwrap().entries.into_iter().filter(|e| e.kind == "f").map(|e| (e.path, e.hash, e.size, e.mtime)).collect::<Vec<_>>());
    }
    assert_eq!(seen[0], seen[1]);
}
