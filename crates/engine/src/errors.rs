//! What went wrong, in words that are true and useful. Two questions matter to the code:
//! did a *file* fail (skip it and say so) or the *place* (stop, nothing more will work)?

use std::io;
use std::path::Path;

/// The place the backups live on failed. Whatever was running cannot go on.
#[derive(Debug)]
pub struct PlaceFailed(pub String);

impl std::fmt::Display for PlaceFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for PlaceFailed {}

/// True when the place itself failed (disk gone, share down), not one file.
pub fn is_place_failure(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.is::<PlaceFailed>())
}

/// The operating system's error behind `e`, if there is one. Damaged data has none.
pub fn os_error(e: &anyhow::Error) -> Option<&io::Error> {
    e.chain().filter_map(|c| c.downcast_ref::<io::Error>()).find(|e| e.raw_os_error().is_some())
}

/// Plain words for an operating system error, with its number so it can be looked up.
pub fn reason(e: &io::Error) -> String {
    // some errors are wrapped once more, with a path that means nothing to anyone
    let mut inner: Option<&(dyn std::error::Error + 'static)> = Some(e);
    let n = loop {
        let Some(i) = inner else { return e.to_string() };
        match i.downcast_ref::<io::Error>().and_then(|e| e.raw_os_error()) {
            Some(n) => break n,
            None => inner = i.source(),
        }
    };
    // The standard library already sorts the numbers of both Linux and Windows into
    // kinds; only "the disk itself failed" has no kind of its own.
    use io::ErrorKind as K;
    let t = match io::Error::from_raw_os_error(n).kind() {
        _ if crate::sys::is_io_failure(n) => "read or write error: the disk is failing or the connection dropped",
        K::StorageFull => "no space left",
        K::QuotaExceeded => "the storage quota is used up",
        K::PermissionDenied => "permission denied",
        K::ReadOnlyFilesystem => "it is read-only",
        K::NotFound => "not found",
        K::FileTooLarge => "the file is too big for this kind of disk",
        K::NotConnected | K::ConnectionReset | K::ConnectionAborted | K::StaleNetworkFileHandle | K::BrokenPipe => "the connection was lost",
        K::TimedOut | K::HostUnreachable | K::NetworkUnreachable | K::NetworkDown | K::ConnectionRefused => "the server does not answer",
        _ => return io::Error::from_raw_os_error(n).to_string(),
    };
    format!("{t}, error {n}")
}

/// The whole story as one sentence: what was tried, and why it did not work.
/// True when the disk the backups go to is full or will not take more.
pub fn is_full(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded | io::ErrorKind::ReadOnlyFilesystem)
}

/// True when the disk or the line to it failed while reading or writing.
pub fn is_io_failure(e: &io::Error) -> bool {
    e.raw_os_error().is_some_and(crate::sys::is_io_failure)
}

/// An error as one sentence for people: the outermost explanation plus the reason
/// the system gave, without repeating itself.
pub fn tell(e: &anyhow::Error) -> String {
    let mut parts: Vec<String> = Vec::new();
    for c in e.chain() {
        let t = c.downcast_ref::<io::Error>().map(reason).unwrap_or_else(|| c.to_string());
        // wrappers often repeat what they wrap
        if !t.is_empty() && !parts.last().is_some_and(|p| p.ends_with(&t)) {
            parts.push(t);
        }
    }
    let t = parts.join(": ");
    let mut c = t.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// `doing` is what could not be done, such as "Cannot save backup data".
pub fn place_failed(doing: &str, at: &Path, e: &io::Error) -> anyhow::Error {
    PlaceFailed(format!("{doing} in {}: {}", at.display(), reason(e))).into()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn says_what_happened() {
        let e = io::Error::from_raw_os_error(libc::ENOSPC);
        assert_eq!(reason(&e), "no space left, error 28");
        let e = place_failed("Cannot save backup data", Path::new("/mnt/x"), &e).context("backup");
        assert!(is_place_failure(&e));
        let e = anyhow::Error::from(io::Error::from_raw_os_error(libc::EACCES)).context("cannot read /x");
        assert_eq!(tell(&e), "Cannot read /x: permission denied, error 13");
        assert!(os_error(&io::Error::other("bad checksum").into()).is_none());
    }
}
