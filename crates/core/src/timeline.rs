//! Everything that happened and will happen to a job, on one time axis.

use crate::snapshot::JobView;
use chrono::{DateTime, Local};
use lifeboat_engine::schedule;
use lifeboat_engine::store::{self, Session};

/// What a mark on the timeline stands for.
#[derive(Clone, Debug, PartialEq)]
pub enum What {
    /// Index into the job's restore points.
    Point(usize),
    /// A backup that did not produce a restore point: session id.
    Failed(String),
    Stopped(String),
    Missed,
    Running,
    Upcoming,
}

/// One mark on a job's timeline.
#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub at: DateTime<Local>,
    pub what: What,
}

/// The marks of a job between `from` and `until`, in time order.
pub fn marks(v: &JobView, sessions: &[Session], from: DateTime<Local>, until: DateTime<Local>, now: DateTime<Local>) -> Vec<Mark> {
    let mut out: Vec<Mark> = Vec::new();
    for (i, p) in v.state.points.iter().enumerate() {
        out.extend(p.created.map(|at| Mark { at, what: What::Point(i) }));
    }
    for s in sessions.iter().filter(|s| s.job_id == v.job.id && s.kind == "backup") {
        let Some(at) = s.start else { continue };
        let what = match s.display_status() {
            store::ST_FAILED => What::Failed(s.id.clone()),
            store::ST_STOPPED | "Interrupted" => What::Stopped(s.id.clone()),
            _ => continue,
        };
        out.push(Mark { at, what });
    }
    if v.running.as_ref().is_some_and(|s| s.kind == "backup") {
        out.push(Mark { at: now, what: What::Running });
    } else if let Some(at) = schedule::missed_since(&v.job, &v.state, now) {
        out.push(Mark { at, what: What::Missed });
    }
    out.extend(schedule::upcoming(&v.job, &v.state, now, until, 400).into_iter().map(|at| Mark { at, what: What::Upcoming }));
    out.retain(|m| m.at >= from && m.at <= until);
    out.sort_by_key(|m| m.at);
    out
}
