//! Repository format. One repository per job, inside the destination folder:
//!
//! ```text
//! <dest>/<Lifeboat|BackupMgr>/<job-id>/
//!     repo.json                 format 2 only: format, created, encryption key material
//!     objects/ab/<id>           file contents, deduplicated by content id
//!     points/<point>.json.gz    format 1 restore point manifest (gzip JSON)
//!     points/<point>.lbp        format 2 restore point manifest (object encoding)
//!     tmp/                      in-flight writes
//! ```
//!
//! Format 1 is the Lifeboat 3 / BackupMgr 2.x layout: objects are raw file contents
//! named by SHA-256, with no `repo.json`. Lifeboat 4 still reads and writes it for
//! imported jobs, so the old version keeps working on them.
//!
//! Format 2 objects start with `LBO2`, a flag byte (1 = zstd, 2 = encrypted) and, when
//! encrypted, a 19-byte stream nonce. Encrypted payloads are XChaCha20-Poly1305 STREAM
//! frames (`[last: u8][len: u32 LE][ciphertext]`) of 1 MiB plaintext each. Content ids
//! are SHA-256 of the plaintext, or HMAC-SHA-256 with a repository key when encrypted (so
//! ids reveal nothing about the contents). The data and id keys are random, wrapped with a
//! key derived from the password by Argon2id.

use crate::errors::{self, place_failed};
use crate::manifest::Manifest;
use anyhow::{anyhow, bail, Context, Result};
use chacha20poly1305::aead::stream::{DecryptorBE32, EncryptorBE32};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use chrono::{DateTime, Local};
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};

// Repository formats. Format 1 is what the Go version of Lifeboat wrote: gzip, one
// object per file, no encryption. Format 2 (Lifeboat 4 and later) adds zstd and
// optional encryption. Both stay readable forever; new repositories are always format 2.
pub const FORMAT_LEGACY: u32 = 1;
pub const FORMAT_V2: u32 = 2;
// Every format-2 object starts with these four bytes and one flag byte, so an object
// says by itself how it was stored. Data is encrypted in 1 MiB frames.
const MAGIC: &[u8; 4] = b"LBO2";
const FLAG_ZSTD: u8 = 1;
const FLAG_ENC: u8 = 2;
const FRAME: usize = 1 << 20;
const STREAM_NONCE: usize = 19;

/// How the password turns into a key: Argon2id with these settings and this salt.
/// Kept in repo.json next to the wrapped keys, never the password or the keys in clear.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EncMeta {
    pub kdf: String,
    pub m_kib: u32,
    pub t: u32,
    pub p: u32,
    pub salt: String,
    pub nonce: String,
    /// data key (32) + id key (32), encrypted with the password key
    pub wrapped: String,
}

/// The contents of repo.json: which format the repository has and, if it is
/// encrypted, how to unlock it. Lose this file and an encrypted repository is gone,
/// which is why it is written once and never replaced.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RepoMeta {
    pub format: u32,
    pub created: Option<DateTime<Local>>,
    pub encryption: Option<EncMeta>,
    pub app: String,
}

/// The two keys of an encrypted repository: one encrypts the data, the other names
/// the objects (so file names in the repository give nothing away about the content).
#[derive(Clone)]
struct Keys {
    data: [u8; 32],
    id: [u8; 32],
}

/// One job's backups on one place: the `objects` (file contents, stored once each),
/// the `points` (one manifest per restore point) and `repo.json`.
pub struct Repository {
    pub dir: PathBuf,
    pub meta: RepoMeta,
    keys: Option<Keys>,
    level: i32,
}

/// Error text used when a password is needed or wrong (the UI looks for it).
pub const ERR_PASSWORD: &str = "wrong or missing encryption password";

/// Turns the password into the key that unlocks the stored keys. Deliberately slow
/// (Argon2id), so guessing passwords against a stolen disk takes years, not hours.
fn derive_kek(pw: &str, e: &EncMeta) -> Result<[u8; 32]> {
    let salt = hex::decode(&e.salt)?;
    let params = argon2::Params::new(e.m_kib, e.t, e.p, Some(32)).map_err(|e| anyhow!("argon2: {e}"))?;
    let a = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut out = [0u8; 32];
    a.hash_password_into(pw.as_bytes(), &salt, &mut out).map_err(|e| anyhow!("argon2: {e}"))?;
    Ok(out)
}

impl Repository {
    /// Where repo.json lives inside a repository folder.
    pub fn meta_path(dir: &Path) -> PathBuf {
        dir.join("repo.json")
    }

    /// True if `dir` already holds a repository (either format).
    pub fn exists(dir: &Path) -> bool {
        Self::meta_path(dir).exists() || dir.join("points").is_dir()
    }

    /// The same, but a place that cannot be read is an error and not "there is none".
    pub fn find(dir: &Path) -> Result<bool> {
        let look = |p: PathBuf| p.try_exists().map_err(|e| place_failed("Cannot look for backups", dir, &e));
        Ok(look(Self::meta_path(dir))? || look(dir.join("points"))?)
    }

    /// Creates a repository. `legacy` makes a format-1 repository (no compression or encryption).
    pub fn create(dir: &Path, legacy: bool, level: i32, password: Option<&str>) -> Result<Repository> {
        // writing a new key file over an old one would lose every backup made with it
        if Self::find(dir)? {
            bail!("there are backups in {} already: nothing was changed", dir.display());
        }
        let folders = || ["objects", "points", "tmp"].iter().try_for_each(|d| mkdir_private(&dir.join(d))).map_err(|e| place_failed("Cannot create the backup folder", dir, &e));
        if legacy {
            if password.is_some() {
                bail!("the Lifeboat 3 repository format cannot be encrypted");
            }
            folders()?;
            return Ok(Repository {
                dir: dir.into(),
                meta: RepoMeta { format: FORMAT_LEGACY, ..Default::default() },
                keys: None,
                level: 0,
            });
        }
        let mut meta = RepoMeta { format: FORMAT_V2, created: Some(Local::now()), encryption: None, app: format!("lifeboat {}", crate::VERSION) };
        let mut keys = None;
        if let Some(pw) = password {
            if pw.is_empty() {
                bail!("encryption needs a password");
            }
            let mut salt = [0u8; 16];
            let mut nonce = [0u8; 24];
            let mut k = Keys { data: [0; 32], id: [0; 32] };
            rand::thread_rng().fill_bytes(&mut salt);
            rand::thread_rng().fill_bytes(&mut nonce);
            rand::thread_rng().fill_bytes(&mut k.data);
            rand::thread_rng().fill_bytes(&mut k.id);
            let mut e = EncMeta {
                kdf: "argon2id".into(),
                m_kib: if cfg!(test) { 1024 } else { 65536 },
                t: if cfg!(test) { 1 } else { 3 },
                p: 1,
                salt: hex::encode(salt),
                nonce: hex::encode(nonce),
                wrapped: String::new(),
            };
            let kek = derive_kek(pw, &e)?;
            let mut plain = Vec::with_capacity(64);
            plain.extend_from_slice(&k.data);
            plain.extend_from_slice(&k.id);
            let ct = XChaCha20Poly1305::new(&kek.into())
                .encrypt(XNonce::from_slice(&nonce), plain.as_slice())
                .map_err(|_| anyhow!("key wrap failed"))?;
            e.wrapped = hex::encode(ct);
            meta.encryption = Some(e);
            keys = Some(k);
        }
        let b = serde_json::to_vec_pretty(&meta)?;
        // first of all: a folder without it would be taken for the old, unencrypted format
        mkdir_private(dir).and_then(|_| crate::store::write_atomic(&Self::meta_path(dir), &b, 0o600)).map_err(|e| place_failed("Cannot create the backup folder", dir, &e))?;
        folders()?;
        Ok(Repository { dir: dir.into(), meta, keys, level })
    }

    /// Opens an existing repository. A missing repo.json next to existing backups is an
    /// error, not an invitation to start over: that is how an unplugged disk looks.
    pub fn open(dir: &Path, password: Option<&str>) -> Result<Repository> {
        let mp = Self::meta_path(dir);
        if !mp.try_exists().map_err(|e| place_failed("Cannot open the backups", dir, &e))? {
            if !Self::find(dir)? {
                bail!("there are no backups in {}", dir.display());
            }
            return Ok(Repository { dir: dir.into(), meta: RepoMeta { format: FORMAT_LEGACY, ..Default::default() }, keys: None, level: 0 });
        }
        let meta: RepoMeta = serde_json::from_slice(&fs::read(&mp).map_err(|e| place_failed("Cannot open the backups", dir, &e))?).with_context(|| format!("{} is damaged", mp.display()))?;
        if meta.format != FORMAT_V2 {
            bail!("these backups use format {}, which needs a newer Lifeboat", meta.format);
        }
        let mut keys = None;
        if let Some(e) = &meta.encryption {
            let pw = password.filter(|p| !p.is_empty()).ok_or_else(|| anyhow!("{ERR_PASSWORD}: this repository is encrypted"))?;
            let kek = derive_kek(pw, e)?;
            let plain = XChaCha20Poly1305::new(&kek.into())
                .decrypt(XNonce::from_slice(&hex::decode(&e.nonce)?), hex::decode(&e.wrapped)?.as_slice())
                .map_err(|_| anyhow!("{ERR_PASSWORD}"))?;
            if plain.len() != 64 {
                bail!("damaged key material in repo.json");
            }
            let mut k = Keys { data: [0; 32], id: [0; 32] };
            k.data.copy_from_slice(&plain[..32]);
            k.id.copy_from_slice(&plain[32..]);
            keys = Some(k);
        }
        for d in ["objects", "points", "tmp"] {
            let _ = fs::create_dir_all(dir.join(d));
        }
        Ok(Repository { dir: dir.into(), meta, keys, level: 3 })
    }

    /// True for a repository the Go version wrote (format 1).
    pub fn is_legacy(&self) -> bool {
        self.meta.format == FORMAT_LEGACY
    }
    /// True when the data can only be read with the job's password.
    pub fn is_encrypted(&self) -> bool {
        self.keys.is_some()
    }
    /// Compression for new objects (format 2 only).
    pub fn set_level(&mut self, level: i32) {
        if !self.is_legacy() {
            self.level = level.clamp(0, 19);
        }
    }

    /// Where an object lives: objects/ab/abcdef…, so no folder ends up with millions of files.
    pub fn obj_path(&self, id: &str) -> PathBuf {
        let pre = if id.len() >= 2 { &id[..2] } else { "00" };
        self.dir.join("objects").join(pre).join(id)
    }

    /// Starts the hash that names a new object. Encrypted repositories use a keyed hash,
    /// so the same file gets a different name in every repository.
    pub fn new_hasher(&self) -> IdHasher {
        match &self.keys {
            Some(k) => IdHasher::Hmac(Box::new(<Hmac<Sha256> as Mac>::new_from_slice(&k.id).expect("hmac key"))),
            None => IdHasher::Sha(Sha256::new()),
        }
    }

    // -------------------------------------------------------------- points

    /// The restore points in this repository, oldest first. A folder that cannot be listed
    /// is an error: an empty answer would look like "all backups are gone".
    pub fn point_ids(&self) -> Result<Vec<String>> {
        let rd = match fs::read_dir(self.dir.join("points")) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(place_failed("Cannot list the restore points", &self.dir, &e)),
        };
        let mut ids: Vec<String> = Vec::new();
        for e in rd {
            // a list that breaks off halfway must not pass for the whole list
            let e = e.map_err(|e| place_failed("Cannot list the restore points", &self.dir, &e))?;
            let n = e.file_name();
            if let Some(id) = n.to_str().and_then(|n| n.strip_suffix(".json.gz").or_else(|| n.strip_suffix(".lbp"))) {
                ids.push(id.to_string());
            }
        }
        ids.sort();
        ids.dedup();
        Ok(ids)
    }

    /// The manifest file of a restore point, whichever format it was written in.
    fn point_file(&self, id: &str) -> PathBuf {
        let v2 = self.dir.join("points").join(format!("{id}.lbp"));
        if !self.is_legacy() && v2.exists() {
            return v2;
        }
        let v1 = self.dir.join("points").join(format!("{id}.json.gz"));
        if v1.exists() || self.is_legacy() {
            v1
        } else {
            v2
        }
    }

    /// Reads the list of files of one restore point.
    pub fn load_manifest(&self, id: &str) -> Result<Manifest> {
        let p = self.point_file(id);
        let f = fs::File::open(&p).map_err(|e| anyhow::Error::from(e).context(format!("restore point {id} cannot be opened")))?;
        let mut s = Vec::new();
        if p.extension().map(|e| e == "gz").unwrap_or(false) {
            flate2::read::GzDecoder::new(BufReader::new(f)).read_to_end(&mut s).with_context(|| format!("restore point {id} cannot be read"))?;
        } else {
            decode_reader(BufReader::new(f), self.keys.as_ref())?
                .read_to_end(&mut s)
                .with_context(|| format!("restore point {id} cannot be read"))?;
        }
        serde_json::from_slice(&s).map_err(|e| anyhow!("restore point {id} is damaged: {e}"))
    }

    /// Writes the list of files of a new restore point. This is the very last step of a
    /// backup: until it is there, the restore point does not exist.
    pub fn save_manifest(&self, id: &str, m: &Manifest) -> Result<()> {
        let dir = self.dir.join("points");
        subfolder(&dir).map_err(|e| place_failed("Cannot save the restore point", &self.dir, &e))?;
        let json = serde_json::to_vec(m)?;
        let (name, data) = if self.is_legacy() {
            let mut zw = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            zw.write_all(&json)?;
            zw.write_all(b"\n")?;
            (format!("{id}.json.gz"), zw.finish()?)
        } else {
            let mut out = Vec::new();
            encode_stream(&mut json.as_slice(), &mut out, 3, self.keys.as_ref(), &mut |_| {})?;
            (format!("{id}.lbp"), out)
        };
        crate::store::write_atomic(&dir.join(name), &data, 0o600).map_err(|e| place_failed("Cannot save the restore point", &self.dir, &e))?;
        Ok(())
    }

    /// Forgets one restore point. Its objects stay until clean-up finds nobody uses them.
    pub fn delete_point(&self, id: &str) -> Result<()> {
        for n in [format!("{id}.json.gz"), format!("{id}.lbp")] {
            match fs::remove_file(self.dir.join("points").join(n)) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    // -------------------------------------------------------------- pins

    /// Pinned points and their notes. Kept in the repository, so they travel with it;
    /// encrypted like everything else when the repository is.
    pub fn pins(&self) -> Result<BTreeMap<String, String>> {
        let p = self.dir.join("pins");
        let f = match fs::File::open(&p) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(e) => return Err(e).context("pinned restore points unreadable"),
        };
        let mut s = Vec::new();
        decode_reader(BufReader::new(f), self.keys.as_ref())?.read_to_end(&mut s).map_err(|e| anyhow!("pinned restore points unreadable: {e}"))?;
        serde_json::from_slice(&s).context("pinned restore points unreadable")
    }

    /// Pins (`Some(note)`) or unpins (`None`) a restore point.
    pub fn set_pin(&self, id: &str, note: Option<&str>) -> Result<()> {
        let mut pins = self.pins()?;
        match note {
            Some(n) => {
                pins.insert(id.into(), n.trim().into());
            }
            None => {
                pins.remove(id);
            }
        }
        let json = serde_json::to_vec(&pins)?;
        let mut out = Vec::new();
        encode_stream(&mut json.as_slice(), &mut out, 3, self.keys.as_ref(), &mut |_| {})?;
        crate::store::write_atomic(&self.dir.join("pins"), &out, 0o600).context("cannot save the pin")?;
        Ok(())
    }

    // -------------------------------------------------------------- objects

    /// All object ids present, with their stored size.
    pub fn object_index(&self) -> Result<HashMap<String, u64>> {
        Self::index_of(&self.dir)
    }

    /// [`Self::object_index`] of a repository folder, without opening it.
    /// An error if any part cannot be listed: an incomplete index would look like missing data.
    pub fn index_of(dir: &Path) -> Result<HashMap<String, u64>> {
        let objects = dir.join("objects");
        let fail = |e: io::Error| place_failed("Cannot list the backup data", dir, &e);
        let mut folders = Vec::new();
        match fs::read_dir(&objects) {
            Ok(rd) => {
                for e in rd {
                    let e = e.map_err(fail)?;
                    if e.file_type().map_err(fail)?.is_dir() {
                        folders.push(e.path());
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(HashMap::new()),
            Err(e) => return Err(fail(e)),
        }
        let list = |d: &PathBuf| -> io::Result<Vec<(String, u64)>> {
            let mut out = Vec::new();
            for e in fs::read_dir(d)? {
                let e = e?;
                let n = e.file_name();
                let Some(n) = n.to_str().filter(|n| n.len() == 64 && n.bytes().all(|b| b.is_ascii_hexdigit())) else { continue };
                match e.metadata() {
                    Ok(m) if m.is_file() => out.push((n.to_string(), m.len())),
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(out)
        };
        let mut out = HashMap::new();
        crate::util::parallel(8, &folders, list, |_, r| {
            out.extend(r.map_err(fail)?);
            Ok(())
        })?;
        Ok(out)
    }

    /// True if the repository can be read right now.
    pub fn reachable(&self) -> bool {
        if fs::read_dir(self.dir.join("points")).is_err() {
            return false;
        }
        let Ok(ids) = self.point_ids() else { return false };
        match ids.last() {
            Some(id) => fs::File::open(self.point_file(id)).and_then(|mut f| f.read_exact(&mut [0u8; 1])).is_ok(),
            None => true,
        }
    }

    /// How many files to work on at once. Mounted network shares spend most of the time
    /// waiting for answers, so more at once helps. Shares opened by the desktop (gvfs)
    /// answer one at a time whatever is asked; there it does neither good nor harm.
    pub fn workers(&self) -> usize {
        if let Some(n) = std::env::var("LIFEBOAT_WORKERS").ok().and_then(|v| v.parse().ok()) {
            return std::cmp::Ord::clamp(n, 1, 32);
        }
        if crate::util::is_network(&self.dir) { 8 } else { 3 }
    }

    /// Streams `src` into the repository. `on_plain` sees every plaintext chunk (progress).
    /// Returns (id, plaintext bytes, stored bytes, newly written?).
    pub fn put(&self, src: &mut dyn Read, on_plain: &mut dyn FnMut(&[u8])) -> Result<(String, i64, i64, bool)> {
        let lost = |e: &io::Error| place_failed("Cannot save backup data", &self.dir, e);
        let tmpdir = self.dir.join("tmp");
        subfolder(&tmpdir).map_err(|e| lost(&e))?;
        let mut tmp = tempfile::Builder::new().prefix("up-").tempfile_in(&tmpdir).map_err(|e| lost(&e))?;
        let mut hasher = self.new_hasher();
        let mut plain = 0i64;
        let mut src = Source { r: src, failed: false };
        let wrote = {
            let mut cb = |b: &[u8]| {
                hasher.update(b);
                plain += b.len() as i64;
                on_plain(b);
            };
            let mut w = io::BufWriter::with_capacity(1 << 20, tmp.as_file_mut());
            let n = if self.is_legacy() {
                pump(&mut src, &mut w, &mut cb)
            } else {
                encode_stream(&mut src, &mut w, self.level, self.keys.as_ref(), &mut cb)
            };
            n.and_then(|n| w.flush().map(|_| n).map_err(Into::into))
        };
        let stored = match wrote {
            Ok(n) => n,
            // one file that does not fit this kind of disk is not the end of the backup
            Err(e) if errors::os_error(&e).is_some_and(|e| e.kind() == io::ErrorKind::FileTooLarge) => bail!("too big for the disk the backups are on"),
            Err(e) if !src.failed => return Err(errors::os_error(&e).map(lost).unwrap_or(e)),
            Err(e) => return Err(e),
        };
        let id = hasher.finish();
        let dst = self.obj_path(&id);
        match fs::metadata(&dst) {
            Ok(md) if md.len() == stored => return Ok((id, plain, stored as i64, false)),
            // the same content compressed differently is fine; a cut-off file is replaced
            Ok(md) if !self.is_legacy() && self.check_object(&id, &mut |_| {}, &|| false)? => return Ok((id, plain, md.len() as i64, false)),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(lost(&e)),
        }
        sync(tmp.as_file()).map_err(|e| lost(&e))?;
        subfolder(dst.parent().unwrap()).map_err(|e| lost(&e))?;
        if let Err(e) = tmp.persist(&dst) {
            // Two files with the same content, saved at the same moment by different
            // workers, race for the same object. Linux lets the second replace the first;
            // Windows refuses while the first is still being moved. Either way the object
            // is there now, so use it, provided it really is complete.
            match fs::metadata(&dst) {
                Ok(md) if md.len() == stored => return Ok((id, plain, stored as i64, false)),
                Ok(md) if !self.is_legacy() && self.check_object(&id, &mut |_| {}, &|| false)? => return Ok((id, plain, md.len() as i64, false)),
                _ => return Err(lost(&e.error)),
            }
        }
        Ok((id, plain, stored as i64, true))
    }

    /// The content of one object, decompressed and decrypted as it is read.
    pub fn get(&self, id: &str) -> Result<Box<dyn Read>> {
        let f = fs::File::open(self.obj_path(id)).context("the backup data of this file cannot be opened")?;
        let r = BufReader::with_capacity(1 << 20, f);
        if self.is_legacy() {
            Ok(Box::new(r))
        } else {
            decode_reader(r, self.keys.as_ref())
        }
    }

    /// Reads an object back completely and checks its content id. Ok(false) = damaged;
    /// an error means it could not be read, which says nothing about the data.
    pub fn check_object(&self, id: &str, on_read: &mut dyn FnMut(usize), cancel: &dyn Fn() -> bool) -> Result<bool> {
        let judge = |e: anyhow::Error| if errors::os_error(&e).is_some() { Err(e) } else { Ok(false) };
        let mut r = match self.get(id) {
            Ok(r) => r,
            Err(e) => return judge(e),
        };
        let mut h = self.new_hasher();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            if cancel() {
                bail!(crate::Cancelled);
            }
            let n = match r.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return judge(e.into()),
            };
            h.update(&buf[..n]);
            on_read(n);
        }
        Ok(h.finish() == id)
    }

    /// Moves a damaged object aside so the next backup stores it again.
    pub fn quarantine(&self, id: &str) {
        let p = self.obj_path(id);
        let _ = fs::rename(&p, format!("{}.corrupt", p.display()));
    }

    /// Throws away half-written objects from a run that was cut short.
    pub fn clean_tmp(&self) {
        if let Ok(rd) = fs::read_dir(self.dir.join("tmp")) {
            for e in rd.flatten() {
                let _ = fs::remove_file(e.path());
            }
        }
    }

    /// Bytes used on the destination.
    pub fn usage(&self) -> Result<i64> {
        let objects: u64 = self.object_index()?.values().sum();
        let points: u64 = fs::read_dir(self.dir.join("points"))?.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum();
        Ok((objects + points) as i64)
    }
}

/// Remembers whether it was the source that failed and not the place.
struct Source<'a> {
    r: &'a mut dyn Read,
    failed: bool,
}

impl Read for Source<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let r = self.r.read(buf);
        self.failed |= r.as_ref().is_err_and(|e| e.kind() != io::ErrorKind::Interrupted);
        r
    }
}

/// Makes sure the data is on the disk. Filesystems that cannot do that say so, which is fine.
pub(crate) fn sync(f: &fs::File) -> io::Result<()> {
    match f.sync_data() {
        Err(e) if crate::sys::is_unsupported(&e) => Ok(()),
        r => r,
    }
}

/// A read that ended early: damaged data, unless the system reports a real error.
fn cut(e: io::Error) -> io::Error {
    if e.raw_os_error().is_some() { e } else { io::Error::new(io::ErrorKind::InvalidData, "the backup data is cut off") }
}

/// Names objects by their content: plain SHA-256, or HMAC-SHA-256 when encrypted.
pub enum IdHasher {
    Sha(Sha256),
    Hmac(Box<Hmac<Sha256>>),
}

impl IdHasher {
    /// Feeds more content into the hash.
    pub fn update(&mut self, b: &[u8]) {
        match self {
            IdHasher::Sha(h) => h.update(b),
            IdHasher::Hmac(h) => h.update(b),
        }
    }
    /// The object's name, as 64 hex digits.
    pub fn finish(self) -> String {
        match self {
            IdHasher::Sha(h) => hex::encode(h.finalize()),
            IdHasher::Hmac(h) => hex::encode(h.finalize().into_bytes()),
        }
    }
}

/// Makes one folder, but never the ones above it: when a disk goes away, its empty mount
/// point must not be filled with a new repository.
fn subfolder(p: &Path) -> io::Result<()> {
    match fs::create_dir(p) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(_) if p.is_dir() => Ok(()),
        r => r,
    }
}

/// Creates a folder only its owner can open.
pub(crate) fn mkdir_private(p: &Path) -> io::Result<()> {
    crate::sys::mkdir_private(p)
}

// ------------------------------------------------------------------ codec

/// Counts the bytes that pass through, to report how much a backup really wrote.
struct Counting<'a, W: Write> {
    w: &'a mut W,
    n: u64,
}
impl<W: Write> Write for Counting<'_, W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let k = self.w.write(b)?;
        self.n += k as u64;
        Ok(k)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }
}

/// Copies everything from `src` to `dst` in 1 MiB steps and shows each step to
/// `on_plain` (which hashes it) on the way. Returns how many bytes were read.
fn pump(src: &mut dyn Read, dst: &mut dyn Write, on_plain: &mut dyn FnMut(&[u8])) -> Result<u64> {
    let mut buf = vec![0u8; 1 << 20];
    let mut n = 0u64;
    loop {
        let k = match src.read(&mut buf) {
            Ok(0) => break,
            Ok(k) => k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        on_plain(&buf[..k]);
        dst.write_all(&buf[..k])?;
        n += k as u64;
    }
    Ok(n)
}

/// Encrypts a stream in 1 MiB frames. Each frame is authenticated, and the last one is
/// marked as last, so a cut-off file is noticed instead of silently restored short.
struct EncWriter<W: Write> {
    w: W,
    enc: Option<EncryptorBE32<XChaCha20Poly1305>>,
    buf: Vec<u8>,
}

impl<W: Write> EncWriter<W> {
    /// Encrypts and writes one frame.
    fn emit(&mut self, last: bool) -> io::Result<()> {
        let chunk: Vec<u8> = if last { std::mem::take(&mut self.buf) } else { self.buf.drain(..FRAME).collect() };
        let ct = if last {
            self.enc.take().expect("encryptor").encrypt_last(chunk.as_slice())
        } else {
            self.enc.as_mut().expect("encryptor").encrypt_next(chunk.as_slice())
        }
        .map_err(|_| io::Error::other("encryption failed"))?;
        self.w.write_all(&[last as u8])?;
        self.w.write_all(&(ct.len() as u32).to_le_bytes())?;
        self.w.write_all(&ct)
    }
    /// Writes the last, marked frame. Without it the object counts as damaged.
    fn finish(mut self) -> io::Result<W> {
        self.emit(true)?;
        Ok(self.w)
    }
}

impl<W: Write> Write for EncWriter<W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(b);
        while self.buf.len() > FRAME {
            self.emit(false)?;
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Writes the format-2 encoding of `src` to `out`; returns the bytes written.
fn encode_stream<W: Write>(src: &mut dyn Read, out: &mut W, level: i32, keys: Option<&Keys>, on_plain: &mut dyn FnMut(&[u8])) -> Result<u64> {
    let mut c = Counting { w: out, n: 0 };
    let mut flags = 0u8;
    if level > 0 {
        flags |= FLAG_ZSTD;
    }
    if keys.is_some() {
        flags |= FLAG_ENC;
    }
    c.write_all(MAGIC)?;
    c.write_all(&[flags])?;
    match keys {
        Some(k) => {
            let mut nonce = [0u8; STREAM_NONCE];
            rand::thread_rng().fill_bytes(&mut nonce);
            c.write_all(&nonce)?;
            let enc = EncryptorBE32::from_aead(XChaCha20Poly1305::new(&k.data.into()), nonce.as_slice().into());
            let mut ew = EncWriter { w: &mut c, enc: Some(enc), buf: Vec::with_capacity(FRAME + 1024) };
            if level > 0 {
                let mut z = zstd::stream::write::Encoder::new(&mut ew, level)?;
                pump(src, &mut z, on_plain)?;
                z.finish()?;
            } else {
                pump(src, &mut ew, on_plain)?;
            }
            ew.finish()?;
        }
        None => {
            if level > 0 {
                let mut z = zstd::stream::write::Encoder::new(&mut c, level)?;
                pump(src, &mut z, on_plain)?;
                z.finish()?;
            } else {
                pump(src, &mut c, on_plain)?;
            }
        }
    }
    c.flush()?;
    Ok(c.n)
}

/// The other side of [`EncWriter`]: decrypts frame by frame and refuses data that was
/// changed or cut off.
struct DecReader<R: Read> {
    r: R,
    dec: Option<DecryptorBE32<XChaCha20Poly1305>>,
    buf: Vec<u8>,
    pos: usize,
    done: bool,
}

impl<R: Read> Read for DecReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.pos >= self.buf.len() {
            if self.done {
                return Ok(0);
            }
            let mut hdr = [0u8; 5];
            self.r.read_exact(&mut hdr).map_err(cut)?;
            let last = hdr[0] == 1;
            let len = u32::from_le_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
            if len > FRAME + 64 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "the backup data is damaged"));
            }
            let mut ct = vec![0u8; len];
            self.r.read_exact(&mut ct).map_err(cut)?;
            let pt = if last {
                self.done = true;
                self.dec.take().ok_or_else(|| io::Error::other("decryptor gone"))?.decrypt_last(ct.as_slice())
            } else {
                self.dec.as_mut().ok_or_else(|| io::Error::other("decryptor gone"))?.decrypt_next(ct.as_slice())
            }
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "the backup data is damaged (it does not decrypt)"))?;
            self.buf = pt;
            self.pos = 0;
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// Reads an object's header and puts the right decryption and decompression in front of it.
fn decode_reader<R: Read + 'static>(mut r: R, keys: Option<&Keys>) -> Result<Box<dyn Read>> {
    let mut hdr = [0u8; 5];
    r.read_exact(&mut hdr).map_err(cut)?;
    if &hdr[..4] != MAGIC {
        bail!("the backup data is damaged (wrong header)");
    }
    let flags = hdr[4];
    let inner: Box<dyn Read> = if flags & FLAG_ENC != 0 {
        let k = keys.ok_or_else(|| anyhow!("{ERR_PASSWORD}"))?;
        let mut nonce = [0u8; STREAM_NONCE];
        r.read_exact(&mut nonce).map_err(cut)?;
        let dec = DecryptorBE32::from_aead(XChaCha20Poly1305::new(&k.data.into()), nonce.as_slice().into());
        Box::new(DecReader { r, dec: Some(dec), buf: Vec::new(), pos: 0, done: false })
    } else {
        Box::new(r)
    };
    if flags & FLAG_ZSTD != 0 {
        Ok(Box::new(zstd::stream::read::Decoder::new(inner)?))
    } else {
        Ok(inner)
    }
}
