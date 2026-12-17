//! One page for everything about a job. The bar at the bottom always says in one
//! sentence what will happen, so nobody has to add the fields up in their head.

use lifeboat_engine::errors::tell;
use super::places::{self, Form, Owner};
use super::theme::*;
use super::{App, Page};
use eframe::egui::{self, vec2, CornerRadius, Margin, Sense, Ui};
use lifeboat_core::edit::Edit;
use lifeboat_core::snapshot::{JobView, Snapshot};
use lifeboat_engine::health::HealthLevel;
use lifeboat_engine::model::*;
use lifeboat_engine::ops::{self, Estimate};
use lifeboat_engine::retention::Keep;
use lifeboat_engine::runner::Ctx;
use lifeboat_engine::store::{Paths, Secrets};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// A job being edited, and which sections are open.
pub struct Editor {
    job: Job,
    before: Job,
    new: bool,
    has_points: bool,
    pub new_place: Option<Form>,
    password: String,
    again: String,
    exclude: String,
    source: String,
    estimate: Option<Result<Estimate, String>>,
    /// The running estimate; set to true to stop it.
    measuring: Option<Arc<AtomicBool>>,
    advanced: bool,
    pub scroll_to_end: bool,
}

/// Retention choices with names people use.
const KEEP: [(&str, u32, Thin); 4] = [
    ("A month", 7, Thin { daily: 30, weekly: 0, monthly: 0, yearly: 0 }),
    ("A year", 7, Thin { daily: 14, weekly: 8, monthly: 12, yearly: 0 }),
    ("Many years", 7, Thin { daily: 30, weekly: 12, monthly: 24, yearly: 10 }),
    ("Only a few", 7, Thin { daily: 0, weekly: 0, monthly: 0, yearly: 0 }),
];

impl Editor {
    /// A new job with sensible choices made: Documents, Pictures and Desktop, the first
    /// place there is, and the default schedule. With no place yet, the place form opens too.
    pub fn new(snap: &Snapshot) -> Editor {
        let home = lifeboat_engine::sys::slash(&lifeboat_engine::sys::home_dir());
        let (_, retention, thin) = KEEP[1];
        let first = snap.places.iter().find(|p| p.place.scope == Scope::User);
        let job = Job {
            id: new_id(),
            name: if snap.jobs.iter().any(|v| v.job.name == "My files") { String::new() } else { "My files".into() },
            sources: ["Documents", "Pictures", "Desktop"].iter().map(|d| format!("{home}/{d}")).filter(|d| std::path::Path::new(d).is_dir()).collect(),
            destination: first.map(|p| p.place.id.clone()).unwrap_or_default(),
            created: Some(chrono::Local::now()),
            rehearse_days: 30,
            retention,
            thin,
            ..Default::default()
        };
        let mut e = Editor::with(job, true, false);
        if first.is_none() {
            e.new_place = Some(Form::new());
        }
        e
    }

    /// Opens an existing job.
    pub fn open(_: &Snapshot, v: &JobView) -> Editor {
        Editor::with(v.job.clone(), false, !v.state.points.is_empty())
    }

    /// An editor for `job`.
    fn with(job: Job, new: bool, has_points: bool) -> Editor {
        Editor {
            before: job.clone(),
            job,
            new,
            has_points,
            new_place: None,
            password: String::new(),
            again: String::new(),
            exclude: String::new(),
            source: String::new(),
            estimate: None,
            measuring: None,
            advanced: false,
            scroll_to_end: false,
        }
    }

    /// Every section unfolded.
    pub fn all_open(mut self) -> Editor {
        self.advanced = true;
        self
    }

    /// True when there is something to save.
    pub fn changed(&self) -> bool {
        self.job != self.before || !self.password.is_empty()
    }

    /// What stops this job from being saved.
    fn missing(&self) -> Option<&'static str> {
        let j = &self.job;
        if j.name.trim().is_empty() {
            return Some("Give the backup a name");
        }
        if j.kind != JobKind::EntireComputer && j.sources.is_empty() {
            return Some("Choose at least one folder");
        }
        match &self.new_place {
            Some(f) => {
                if let Err(e) = f.finish() {
                    return Some(e);
                }
            }
            None if j.destination.is_empty() => return Some("Choose where the backup should go"),
            _ => {}
        }
        if j.schedule.mode == ScheduleMode::Weekly && j.schedule.days.is_empty() {
            return Some("Choose at least one day");
        }
        if j.encrypted && !self.before.encrypted && self.password.is_empty() {
            return Some("Choose an encryption password");
        }
        (!self.password.is_empty() && self.password != self.again).then_some("The two passwords are different")
    }

    /// The job in one sentence, for the bar at the bottom.
    fn sentence(&self, snap: &Snapshot) -> String {
        let j = &self.job;
        let place = |id: &str| snap.places.iter().find(|p| p.place.id == id).map(|p| p.place.name.clone());
        let what = match (j.kind, j.sources.len()) {
            (JobKind::EntireComputer, _) => "the whole computer".into(),
            (_, 1) => j.sources[0].rsplit('/').next().unwrap_or_default().to_string(),
            (_, n) => plural(n as i64, "folder"),
        };
        let to = match &self.new_place {
            Some(f) => f.finish().map(|d| d.name).unwrap_or_else(|_| "a new place".into()),
            None => place(&j.destination).unwrap_or_else(|| "a place you choose".into()),
        };
        let when = match j.schedule.mode {
            ScheduleMode::Manual => "when you start it".into(),
            ScheduleMode::Daily => format!("every day at {}", j.schedule.time),
            ScheduleMode::Interval => format!("every {} hours", j.schedule.every_hours),
            ScheduleMode::Weekly => j.schedule.describe(),
        };
        let second = place(&j.copy_to).map(|p| format!(", then copies it to {p}")).unwrap_or_default();
        format!("Saves {what} to {to} {when}{second}. Keeps {}.", Keep::from(j).describe())
    }
}

/// One section of the editor: a title, a line saying what it is for, then its controls.
fn section(ui: &mut Ui, title: &str, text: &str, add: impl FnOnce(&mut Ui)) {
    let w = ui.available_width();
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(vec2(220.0, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.set_width(210.0);
            ui.add_space(14.0);
            heading(ui, title);
            note(ui, text);
        });
        ui.allocate_ui_with_layout(vec2(w - 236.0, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| group(ui, add));
    });
    ui.add_space(8.0);
}

/// The job editor.
pub fn show(app: &mut App, ui: &mut Ui) {
    let Some(mut e) = app.editor.take() else { return };
    let snap = app.snap.clone();
    let p = pal(ui);
    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        let side = ((ui.available_width() - 1000.0) / 2.0).max(0.0);
        ui.horizontal_top(|ui| {
            ui.add_space(side);
            ui.vertical(|ui| {
                ui.set_width(1000.0_f32.min(ui.available_width()));
                ui.label(txt(if e.new { "New backup".to_string() } else { format!("Edit {}", e.before.name) }, display(24.0), p.text));
                ui.add_space(6.0);
                what(app, ui, &mut e);
                place(app, ui, &mut e, &snap);
                schedule(ui, &mut e);
                keep(ui, &mut e);
                protect(ui, &mut e);
                advanced(app, ui, &mut e);
                if !e.new {
                    danger(app, ui, &e);
                }
                ui.add_space(20.0);
                if e.scroll_to_end {
                    ui.scroll_to_cursor(Some(egui::Align::BOTTOM));
                }
            });
        });
    });
    if app.editor.is_none() {
        app.editor = Some(e);
    }
}

/// What to back up: folders, or the whole computer.
fn what(app: &mut App, ui: &mut Ui, e: &mut Editor) {
    section(ui, "What", "The folders to protect, with everything inside them.", |ui| {
        let p = pal(ui);
        row(ui, "Name", "", |ui| drop(field(ui, &mut e.job.name, "My files", 330.0)));
        hairline(ui);
        if segments(ui, &mut e.job.kind, &[(JobKind::Files, "Folders"), (JobKind::Volumes, "Whole drives"), (JobKind::EntireComputer, "This computer")]) {
            e.estimate = None;
            if e.job.kind.needs_admin() {
                e.job.scope = Scope::System;
            }
            if e.job.kind == JobKind::Volumes && e.job.sources.iter().all(|s| !lifeboat_engine::util::local_volumes().iter().any(|m| &m.target == s)) {
                e.job.sources.clear();
            }
        }
        match e.job.kind {
            JobKind::EntireComputer => {
                note(ui, "All drives of this PC, without temporary and system-generated files.");
            }
            JobKind::Volumes => {
                for m in lifeboat_engine::util::local_volumes() {
                    let mut on = e.job.sources.contains(&m.target);
                    if switch_row(ui, &m.target, &format!("{}, {}", m.device, m.fstype), &mut on) {
                        e.job.sources.retain(|s| s != &m.target);
                        if on {
                            e.job.sources.push(m.target.clone());
                        }
                        e.estimate = None;
                    }
                }
            }
            JobKind::Files => {
                let mut drop_at = None;
                for (i, s) in e.job.sources.iter().enumerate() {
                    ui.horizontal(|ui| {
                        tile(ui, Glyph::Folder, p.hues[0], 24.0);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if button(ui, "Remove", Kind::Quiet).clicked() {
                                drop_at = Some(i);
                            }
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                ui.add(egui::Label::new(txt(s, body(14.0), p.text)).truncate());
                            });
                        });
                    });
                }
                if let Some(i) = drop_at {
                    e.job.sources.remove(i);
                    e.estimate = None;
                }
                ui.horizontal(|ui| {
                    if button(ui, "Add a folder", Kind::Normal).clicked() {
                        app.pick_folder("", |app, d| {
                            if let Some(e) = &mut app.editor {
                                e.add_source(&d);
                            }
                        });
                    }
                    let r = field(ui, &mut e.source, "or type a path and press Enter", 300.0);
                    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && lifeboat_engine::sys::is_absolute(e.source.trim()) {
                        let s = std::mem::take(&mut e.source);
                        e.add_source(&s);
                    }
                });
            }
        }
        hairline(ui);
        strong(ui, "Leave out");
        ui.horizontal_wrapped(|ui| {
            let mut gone = None;
            for (i, x) in e.job.excludes.iter().enumerate() {
                if chip(ui, x) {
                    gone = Some(i);
                }
            }
            if let Some(i) = gone {
                e.job.excludes.remove(i);
                e.estimate = None;
            }
            let r = field(ui, &mut e.exclude, "*.iso or a folder name/", 190.0);
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !e.exclude.trim().is_empty() {
                let x = std::mem::take(&mut e.exclude).trim().to_string();
                if !e.job.excludes.contains(&x) {
                    e.job.excludes.push(x);
                }
                e.estimate = None;
            }
        });
        hairline(ui);
        size(app, ui, e);
    });
}

impl Editor {
    /// Adds a folder, once.
    fn add_source(&mut self, s: &str) {
        let s = lifeboat_engine::util::clean(s.trim());
        if !self.job.sources.contains(&s) {
            self.job.sources.push(s);
        }
        self.estimate = None;
    }
}

/// A removable word.
fn chip(ui: &mut Ui, s: &str) -> bool {
    let p = pal(ui);
    let g = ui.painter().layout_no_wrap(s.to_string(), body(13.0), p.text);
    let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 40.0, 28.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("Remove {s}")));
    ui.painter().rect_filled(r, CornerRadius::same(14), if resp.hovered() { p.lifted } else { p.raised });
    ui.painter().galley(egui::pos2(r.left() + 12.0, r.center().y - g.size().y / 2.0), g, p.text);
    cross(ui.painter(), egui::pos2(r.right() - 15.0, r.center().y), 8.0, p.sub);
    resp.on_hover_text("Remove").on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// How big the backup will be, and what is left out.
fn size(app: &mut App, ui: &mut Ui, e: &mut Editor) {
    let p = pal(ui);
    ui.horizontal(|ui| {
        if let Some(stop) = &e.measuring {
            ui.add(egui::Spinner::new().size(16.0).color(p.accent));
            note(ui, "Measuring…");
            if button(ui, "Stop", Kind::Quiet).clicked() {
                stop.store(true, Ordering::Relaxed);
            }
            return;
        }
        if button(ui, if e.estimate.is_some() { "Measure again" } else { "How big is this?" }, Kind::Normal).clicked() {
            let stop = Arc::new(AtomicBool::new(false));
            e.measuring = Some(stop.clone());
            let (job, id) = (e.job.clone(), e.job.id.clone());
            app.background(
                "",
                move || {
                    let spec = Ctx { paths: &Paths::user(), cfg: &Config::default(), secrets: &Secrets::default(), echo: false }.backup_spec(&job, None, false);
                    ops::estimate(&spec, &|| stop.load(Ordering::Relaxed)).map_err(|e| tell(&e))
                },
                move |app, r| {
                    if let Some(e) = app.editor.as_mut().filter(|e| e.job.id == id) {
                        e.measuring = None;
                        e.estimate = Some(r);
                    }
                },
            );
        }
        match &e.estimate {
            Some(Ok(s)) => {
                ui.label(txt(format!("{} in {}", human_bytes(s.bytes), plural(s.files, "file")), semi(14.0), p.text));
                if s.unreadable > 0 {
                    ui.label(txt(format!("{} cannot be read by you", plural(s.unreadable, "item")), body(13.0), p.warn));
                }
            }
            Some(Err(s)) => drop(note(ui, s)),
            None => {}
        }
    });
    if let Some(Ok(s)) = &e.estimate {
        for m in &s.missing {
            ui.horizontal(|ui| {
                level_icon(ui, HealthLevel::Warning, 16.0);
                note(ui, format!("{m} does not exist"));
            });
        }
        let most = s.largest.first().map(|l| l.1).unwrap_or(1).max(1);
        let mut out = None;
        for (dir, bytes) in s.largest.iter().take(5) {
            ui.horizontal(|ui| {
                bar(ui, *bytes as f32 / most as f32, p.hues[0], 90.0);
                ui.label(txt(human_bytes(*bytes), body(13.0), p.text));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if !e.job.sources.contains(dir) && button(ui, "Leave out", Kind::Quiet).clicked() {
                        out = Some(dir.clone());
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| ui.add(egui::Label::new(txt(dir, body(13.0), p.sub)).truncate()));
                });
            });
        }
        if let Some(d) = out {
            e.job.excludes.push(d);
            e.estimate = None;
        }
    }
}

/// Where the backups go.
fn place(app: &mut App, ui: &mut Ui, e: &mut Editor, snap: &Snapshot) {
    section(ui, "Where", "A second place keeps the backup safe even if the first one breaks.", |ui| {
        let p = pal(ui);
        let name = |id: &str| snap.places.iter().find(|x| x.place.id == id).map(|x| x.place.name.clone());
        row(ui, "Save to", "", |ui| {
            let shown = if e.new_place.is_some() { "A new place".into() } else { name(&e.job.destination).unwrap_or_else(|| "Choose".into()) };
            egui::ComboBox::from_id_salt("dest").selected_text(shown).width(300.0).show_ui(ui, |ui| {
                for x in &snap.places {
                    if ui.selectable_label(e.new_place.is_none() && e.job.destination == x.place.id, &x.place.name).clicked() {
                        e.job.destination = x.place.id.clone();
                        e.new_place = None;
                        if e.job.copy_to == e.job.destination {
                            e.job.copy_to.clear();
                        }
                    }
                }
                if ui.selectable_label(e.new_place.is_some(), "Add a new place…").clicked() && e.new_place.is_none() {
                    e.new_place = Some(Form::new());
                }
            });
        });
        if !e.new && e.has_points && (e.job.destination != e.before.destination || e.new_place.is_some()) {
            ui.horizontal_top(|ui| {
                level_icon(ui, HealthLevel::Warning, 18.0);
                note(ui, "The next backup starts from scratch in the new place. Existing restore points stay in the old one.");
            });
        }
        if let Some(mut f) = e.new_place.take() {
            egui::Frame::new().fill(p.bg).corner_radius(CornerRadius::same(12)).inner_margin(Margin::same(14)).show(ui, |ui| places::form_ui(app, ui, &mut f, Owner::Editor));
            e.new_place = Some(f);
        }
        hairline(ui);
        row(ui, "Second copy", "Copied after every backup, and used by itself if the first place is out of reach", |ui| {
            egui::ComboBox::from_id_salt("copy").selected_text(name(&e.job.copy_to).unwrap_or_else(|| "None".into())).width(300.0).show_ui(ui, |ui| {
                ui.selectable_value(&mut e.job.copy_to, String::new(), "None");
                for x in snap.places.iter().filter(|x| e.new_place.is_some() || x.place.id != e.job.destination) {
                    ui.selectable_value(&mut e.job.copy_to, x.place.id.clone(), &x.place.name);
                }
                if snap.places.len() < 2 && e.new_place.is_none() {
                    ui.label(txt("Add another place on the Places page first", body(13.0), p.sub));
                }
            });
        });
    });
}

/// When the job runs by itself.
fn schedule(ui: &mut Ui, e: &mut Editor) {
    section(ui, "When", "Only changes are copied, so running often costs little.", |ui| {
        let p = pal(ui);
        let s = &mut e.job.schedule;
        segments(ui, &mut s.mode, &[(ScheduleMode::Daily, "Every day"), (ScheduleMode::Weekly, "Some days"), (ScheduleMode::Interval, "Every few hours"), (ScheduleMode::Manual, "By hand")]);
        if s.mode == ScheduleMode::Weekly {
            ui.horizontal(|ui| {
                for (d, name) in [(1u8, "Mon"), (2, "Tue"), (3, "Wed"), (4, "Thu"), (5, "Fri"), (6, "Sat"), (0, "Sun")] {
                    let on = s.days.contains(&d);
                    let (r, resp) = ui.allocate_exact_size(vec2(46.0, 34.0), Sense::click());
                    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, on, name));
                    ui.painter().rect_filled(r, CornerRadius::same(10), if on { p.accent } else if resp.hovered() { p.lifted } else { p.raised });
                    text_at(ui.painter(), r.center(), egui::Align2::CENTER_CENTER, name, semi(13.0), if on { p.on_accent } else { p.sub });
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        if on {
                            s.days.retain(|x| *x != d);
                        } else {
                            s.days.push(d);
                        }
                    }
                }
            });
        }
        if matches!(s.mode, ScheduleMode::Daily | ScheduleMode::Weekly) {
            let (mut h, mut m) = lifeboat_engine::schedule::parse_hm(&s.time);
            row(ui, "At", "", |ui| {
                // right to left
                let b = ui.add(egui::DragValue::new(&mut m).range(0..=59).speed(0.2).custom_formatter(|v, _| format!("{:02}", v as u32))).changed();
                ui.label(":");
                let a = ui.add(egui::DragValue::new(&mut h).range(0..=23).speed(0.1).custom_formatter(|v, _| format!("{:02}", v as u32))).changed();
                if a || b {
                    s.time = format!("{h:02}:{m:02}");
                }
            });
        }
        if s.mode == ScheduleMode::Interval {
            row(ui, "Every", "", |ui| drop(number(ui, &mut s.every_hours, 1..=168, "hours", "")));
        }
        if s.mode != ScheduleMode::Manual {
            hairline(ui);
            switch_row(ui, "Catch up", "Runs a missed backup as soon as the PC is on again", &mut s.run_missed);
            switch_row(ui, "Wait for the charger", "Not while running on battery", &mut e.job.wait_for_power);
            switch_row(ui, "Wait for a free connection", "Not on a phone hotspot or another metered network", &mut e.job.wait_for_unmetered);
        }
    });
}

/// How many restore points to keep.
fn keep(ui: &mut Ui, e: &mut Editor) {
    section(ui, "How long", "Old moments thin out over time instead of vanishing all at once.", |ui| {
        let j = &mut e.job;
        let mut at = KEEP.iter().position(|(_, n, t)| *n == j.retention && *t == j.thin).unwrap_or(KEEP.len());
        let items: Vec<(usize, &str)> = KEEP.iter().enumerate().map(|(i, k)| (i, k.0)).chain([(KEEP.len(), "My own")]).collect();
        if segments(ui, &mut at, &items) {
            if let Some((_, n, t)) = KEEP.get(at) {
                (j.retention, j.thin) = (*n, *t);
            }
        }
        for (name, n, max, unit, zero) in [
            ("Always keep the newest", &mut j.retention, 999, "backups", ""),
            ("Then one a day for", &mut j.thin.daily, 365, "days", "Off"),
            ("One a week for", &mut j.thin.weekly, 260, "weeks", "Off"),
            ("One a month for", &mut j.thin.monthly, 120, "months", "Off"),
            ("One a year for", &mut j.thin.yearly, 50, "years", "Off"),
        ] {
            row(ui, name, "", |ui| drop(number(ui, n, if zero.is_empty() { 1 } else { 0 }..=max, unit, zero)));
        }
        note(ui, "Pinned moments always stay.");
    });
}

/// Password, checks and the second copy.
fn protect(ui: &mut Ui, e: &mut Editor) {
    section(ui, "Trust", "A backup only counts if it comes back.", |ui| {
        let first = !e.before.encrypted;
        ui.add_enabled_ui(first && !e.has_points, |ui| {
            switch_row(ui, "Encrypt", if e.has_points { "Can only be chosen before the first backup" } else { "Nobody can read the backup without the password, not even you" }, &mut e.job.encrypted);
        });
        if e.job.encrypted && first {
            row(ui, "Password", "Write it down. There is no way to recover it", |ui| drop(password(ui, &mut e.password, "", 300.0)));
            row(ui, "Again", "", |ui| drop(password(ui, &mut e.again, "", 300.0)));
        }
        if e.job.encrypted {
            row(ui, "Hint", "Shown on the recovery sheet", |ui| drop(field(ui, &mut e.job.password_hint, "", 300.0)));
        }
        hairline(ui);
        row(ui, "Rehearse a restore every", "Brings random files back to a temporary folder and compares them with the originals", |ui| drop(number(ui, &mut e.job.rehearse_days, 0..=365, "days", "Off")));
        row(ui, "Read all stored data every", "Finds failing disks before you need the backup", |ui| drop(number(ui, &mut e.job.health_check_days, 0..=365, "days", "Off")));
        row(ui, "Check after each backup", "", |ui| {
            segments(ui, &mut e.job.verify_after, &[(VerifyMode::None, "Off"), (VerifyMode::Quick, "Quick"), (VerifyMode::Full, "Full")]);
        });
        switch_row(ui, "Watch for unusual changes", "If half of at least 40 files change or vanish at once, like with ransomware, the last good backup is pinned and you get a warning", &mut e.job.guard);
    });
}

/// Compression, speed limit, commands to run before and after.
fn advanced(app: &mut App, ui: &mut Ui, e: &mut Editor) {
    if !e.advanced {
        ui.horizontal(|ui| {
            ui.add_space(236.0);
            if button(ui, "Show advanced options", Kind::Quiet).clicked() {
                e.advanced = true;
            }
        });
        return;
    }
    let helper = app.snap.facts.admin_helper;
    section(ui, "Advanced", "The defaults suit most people.", |ui| {
        row(ui, "Compression", "", |ui| {
            segments(ui, &mut e.job.compression, &Compression::ALL.map(|c| (c, c.label())));
        });
        row(ui, "Speed limit", "Leaves room on the network for others", |ui| drop(number(ui, &mut e.job.limit_mbps, 0..=10_000, "MB/s", "None")));
        row(ui, "Read every file again after", "Instead of trusting dates and sizes", |ui| drop(number(ui, &mut e.job.full_every_days, 0..=365, "days", "Never")));
        hairline(ui);
        row(ui, "Command before", "If it fails, the backup does not run. For example a database dump", |ui| drop(field(ui, &mut e.job.run_before, "", 330.0)));
        row(ui, "Command after", "Always runs. LIFEBOAT_STATUS says how it went", |ui| drop(field(ui, &mut e.job.run_after, "", 330.0)));
        hairline(ui);
        let mut admin = e.job.scope == Scope::System;
        let text = if helper { "Reads files of every user. Changes ask for your administrator password" } else { "Needs the administrator part: run the installer with --system first" };
        ui.add_enabled_ui(!e.job.kind.needs_admin(), |ui| {
            if switch_row(ui, "Administrator rights", text, &mut admin) {
                e.job.scope = if admin { Scope::System } else { Scope::User };
            }
        });
    });
}

/// Deleting the job.
fn danger(app: &mut App, ui: &mut Ui, e: &Editor) {
    ui.horizontal(|ui| {
        ui.add_space(236.0);
        if button(ui, "Delete this job", Kind::Danger).clicked() {
            let (id, name) = (e.job.id.clone(), e.before.name.clone());
            let text = "It stops running. Its restore points stay where they are, and \"Find backups here\" on the Places page brings them back.";
            app.confirm(format!("Delete \"{name}\"?"), text, "Delete job", move |app| {
                app.edit(Edit::DeleteJob(id), |app| {
                    app.editor = None;
                    app.page = Page::Timeline;
                })
            });
        }
    });
}

/// The bar at the bottom: the job in one sentence, and Save.
pub fn footer(app: &mut App, ui: &mut Ui) {
    let Some(e) = app.editor.take() else { return };
    let p = pal(ui);
    let missing = e.missing();
    let mut close = false;
    ui.horizontal(|ui| {
        let w = ui.available_width() - 250.0;
        ui.allocate_ui_with_layout(vec2(w, 40.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_width(w);
            let s = e.sentence(&app.snap);
            ui.add(egui::Label::new(txt(s, body(14.0), p.text)).wrap());
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let go = ui.add_enabled_ui(missing.is_none() && (e.new || e.changed() || e.new_place.is_some()), |ui| button(ui, if e.new { "Create" } else { "Save" }, Kind::Primary)).inner;
            let go = go.on_disabled_hover_text(missing.unwrap_or("Nothing has changed"));
            if go.clicked() {
                let mut job = e.job.clone();
                job.name = job.name.trim().to_string();
                let new_place = e.new_place.as_ref().and_then(|f| Some((f.finish().ok()?, f.secret.clone())));
                if let Some((d, _)) = &new_place {
                    job.destination = d.id.clone();
                }
                let id = job.id.clone();
                let password = (!e.password.is_empty()).then(|| e.password.clone());
                app.edit(Edit::SaveJob { job, password, new_place }, move |app| {
                    app.editor = None;
                    app.timeline.job = id;
                    app.timeline.pick = None;
                    app.page = Page::Timeline;
                });
            }
            if button(ui, "Cancel", Kind::Normal).clicked() {
                close = true;
            }
        });
    });
    if let Some(m) = missing.filter(|_| e.new) {
        ui.label(txt(m, body(12.5), p.sub));
    }
    let changed = e.changed();
    app.editor = Some(e);
    if close {
        if changed {
            let page = app.page;
            app.go(page);
        } else {
            app.editor = None;
        }
    }
}
