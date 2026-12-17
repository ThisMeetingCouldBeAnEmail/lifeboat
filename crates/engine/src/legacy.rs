//! Import of Lifeboat 3 / BackupMgr 2.x settings (`/var/lib/backupmgr/state.json`).
//!
//! Jobs keep their ids, so they keep writing to their existing repositories
//! (`<destination>/BackupMgr/<job-id>`), in the old format so a rollback still works.
//! The old service ran everything as root and its repositories are root-only, so
//! imported jobs and destinations get the administrator (system) scope.

use crate::model::*;
use crate::store::{JobState, PointSummary, Secrets};
use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use serde_json::Value;
use std::collections::BTreeMap;

/// What could be taken over from Lifeboat 3.
pub struct Imported {
    pub jobs: Vec<Job>,
    pub destinations: Vec<Destination>,
    pub secrets: Secrets,
    pub states: BTreeMap<String, JobState>,
}

/// A text field, or empty.
fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or("").to_string()
}

/// A time field, if there is a real one.
fn t(v: &Value, k: &str) -> Option<DateTime<Local>> {
    let s = v[k].as_str()?;
    if s.starts_with("0001-01-01") {
        return None;
    }
    DateTime::parse_from_rfc3339(s).ok().map(|t| t.with_timezone(&Local))
}

/// Reads Lifeboat 3's state file, so jobs and their history carry over on upgrade.
pub fn import_state(json: &[u8]) -> Result<Imported> {
    let v: Value = serde_json::from_slice(json).context("not a Lifeboat 3 state file")?;
    let mut out = Imported { jobs: Vec::new(), destinations: Vec::new(), secrets: Secrets::default(), states: BTreeMap::new() };
    for r in v["repos"].as_array().into_iter().flatten() {
        let kind = match r["kind"].as_str().unwrap_or("") {
            "smb" => DestKind::Smb,
            "removable" => DestKind::Removable,
            _ => DestKind::Local,
        };
        let id = s(r, "id");
        let d = Destination {
            id: id.clone(),
            name: s(r, "name"),
            kind,
            path: s(r, "path"),
            drives: r["drives"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|x| Drive { uuid: s(x, "uuid"), label: s(x, "label") })
                .collect(),
            server: s(r, "server"),
            subpath: s(r, "subpath"),
            username: s(r, "username"),
            domain: s(r, "domain"),
            smb_version: s(r, "smbVersion"),
            folder: "BackupMgr".into(),
            scope: Scope::System,
        };
        let pw = s(r, "password");
        if !pw.is_empty() {
            out.secrets.set(&Secrets::dest_key(&id), &pw);
        }
        out.destinations.push(d);
    }
    for j in v["jobs"].as_array().into_iter().flatten() {
        let sc = &j["schedule"];
        let mode = match sc["mode"].as_str().unwrap_or("") {
            "daily" => ScheduleMode::Daily,
            "weekly" => ScheduleMode::Weekly,
            "interval" => ScheduleMode::Interval,
            _ => ScheduleMode::Manual,
        };
        let id = s(j, "id");
        let job = Job {
            id: id.clone(),
            name: s(j, "name"),
            description: s(j, "description"),
            kind: JobKind::Files,
            sources: j["sources"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect(),
            excludes: j["excludes"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect(),
            destination: s(j, "repoId"),
            schedule: Schedule {
                mode,
                time: sc["time"].as_str().filter(|x| !x.is_empty()).unwrap_or("20:00").to_string(),
                days: sc["days"].as_array().into_iter().flatten().filter_map(|x| x.as_u64()).map(|x| x as u8).collect(),
                every_hours: sc["everyHours"].as_u64().unwrap_or(0).max(1) as u32,
                run_missed: true,
            },
            retention: j["retention"].as_u64().unwrap_or(14).max(1) as u32,
            compression: Compression::None,
            encrypted: false,
            password_hint: String::new(),
            verify_after: match j["verify"].as_str().unwrap_or("") {
                "full" => VerifyMode::Full,
                "quick" => VerifyMode::Quick,
                _ => VerifyMode::None,
            },
            full_every_days: 0,
            health_check_days: 30,
            scope: Scope::System,
            enabled: j["enabled"].as_bool().unwrap_or(true),
            created: t(j, "created"),
            legacy: true,
            ..Default::default()
        };
        let status = match s(j, "lastStatus").as_str() {
            "Success" => "Success",
            "Warning" => "Warning",
            "Error" => "Failed",
            _ => "",
        }
        .to_string();
        let points: Vec<PointSummary> = j["points"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(i, p)| PointSummary {
                id: s(p, "id"),
                created: t(p, "created"),
                kind: if i == 0 { "full".into() } else { "incremental".into() },
                files: p["files"].as_i64().unwrap_or(0),
                size: p["size"].as_i64().unwrap_or(0),
                written: p["written"].as_i64().unwrap_or(0),
                verified: s(p, "verified"),
                drive: s(p, "drive"),
                ..Default::default()
            })
            .collect();
        let last_ok = points.iter().rev().find_map(|p| p.created);
        out.states.insert(
            id,
            JobState {
                last_run: t(j, "lastRun"),
                last_end: t(j, "lastRun"),
                last_status: status,
                last_session: String::new(),
                last_success: last_ok,
                last_attempt: t(j, "lastRun"),
                last_full: points.first().and_then(|p| p.created),
                points,
                ..Default::default()
            },
        );
        out.jobs.push(job);
    }
    Ok(out)
}

/// Merges an import into an existing config; existing ids are replaced.
pub fn merge(cfg: &mut Config, imp: &Imported) {
    for d in &imp.destinations {
        cfg.destinations.retain(|x| x.id != d.id);
        cfg.destinations.push(d.clone());
    }
    for j in &imp.jobs {
        cfg.jobs.retain(|x| x.id != j.id);
        cfg.jobs.push(j.clone());
    }
}
