//! Times listing and checking a repository. Only reads: `readspeed REPO_FOLDER [full]`.
use lifeboat_engine::{ops, repo::Repository};
use std::time::Instant;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let dir = std::path::PathBuf::from(args.next().expect("repository folder"));
    let repo = Repository::open(&dir, None)?;
    let t = Instant::now();
    let n = repo.object_index()?.len();
    println!("list {n} objects: {:.1?}, {} at once", t.elapsed(), repo.workers());
    let ids = repo.point_ids()?;
    for full in [false, true].into_iter().take(if args.next().is_some() { 2 } else { 1 }) {
        let t = Instant::now();
        let v = ops::verify(&repo, &ids, full, &ops::MemReporter::default())?;
        println!("{} check: {:.1?}, {} objects, ok {}", if full { "full" } else { "quick" }, t.elapsed(), v.objects, v.ok());
    }
    Ok(())
}
