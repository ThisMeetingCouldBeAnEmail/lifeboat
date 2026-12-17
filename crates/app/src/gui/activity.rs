//! Activity: every run, newest first, with its log beside it.

use super::theme::*;
use super::{App, Page};
use eframe::egui::{self, pos2, vec2, Align2, CornerRadius, Rect, Sense, Ui};
use lifeboat_core::snapshot::when;
use lifeboat_engine::health::HealthLevel;
use lifeboat_engine::model::*;
use lifeboat_engine::store::{self, Level, Paths, Session};

/// Which runs to list.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum Show {
    #[default]
    All,
    Running,
    Fine,
    Warnings,
    Failed,
}

impl Show {
    /// The filter's name on its button.
    pub fn name(self) -> &'static str {
        match self {
            Show::All => "All",
            Show::Running => "Running",
            Show::Fine => "Finished",
            Show::Warnings => "Warnings",
            Show::Failed => "Failed",
        }
    }
    /// True when a run belongs in this filter.
    pub fn fits(self, s: &Session) -> bool {
        let st = s.display_status();
        match self {
            Show::All => true,
            Show::Running => st == store::ST_RUNNING,
            Show::Fine => status_level(st) == HealthLevel::Ok,
            Show::Warnings => status_level(st) == HealthLevel::Warning,
            Show::Failed => status_level(st) == HealthLevel::Critical,
        }
    }
}

/// Started after `since`, or still going.
pub fn recent(s: &Session, since: chrono::DateTime<chrono::Local>) -> bool {
    s.start.is_some_and(|t| t >= since) || s.display_status() == store::ST_RUNNING
}

impl State {
    /// Shows every run again.
    pub fn clear_filter(&mut self) {
        self.job.clear();
        self.show = Show::All;
        self.day = false;
    }
}

/// What Activity remembers between frames: the filter, the open run and its log.
#[derive(Default)]
pub struct State {
    /// Only this job; empty = all.
    pub job: String,
    pub show: Show,
    /// Only the last 24 hours.
    pub day: bool,
    pub open: String,
    log: Option<Session>,
    /// Session id and end state the log was read for.
    read_for: String,
}

/// Opens Activity at one run.
pub fn open(app: &mut App, id: &str) {
    app.activity.clear_filter();
    app.activity.open = id.into();
    app.go(Page::Activity);
}

/// A running session's log grows: read it again.
pub fn snapshot_changed(app: &mut App) {
    if app.snap.running().any(|s| s.id == app.activity.open) {
        app.activity.read_for.clear();
    }
}

/// The kind of run in words: "Backup", "Check", "Restore"…
pub fn title(kind: &str) -> &'static str {
    match kind {
        "backup" => "Backup",
        "verify" => "Check",
        "restore" => "Restore",
        "rehearse" => "Rehearsal",
        "copy" => "Second copy",
        _ => "Run",
    }
}

/// Loads a run's whole log in the background.
fn read_log(app: &mut App, s: &Session) {
    let key = format!("{} {}", s.id, s.status);
    if app.activity.read_for == key {
        return;
    }
    app.activity.read_for = key;
    let (id, scope) = (s.id.clone(), s.scope);
    app.background("", move || store::load_session(&Paths::for_scope(scope), &id), |app, r| {
        if let Ok(s) = r {
            if s.id == app.activity.open {
                app.activity.log = Some(s);
            }
        }
    });
}

/// The Activity page.
pub fn show(app: &mut App, ui: &mut Ui) {
    let snap = app.snap.clone();
    if snap.sessions.is_empty() {
        empty(ui, "Nothing has run yet", "Backups, checks, restores and rehearsals all leave a log here.", None);
        return;
    }
    ui.horizontal_wrapped(|ui| {
        segments(ui, &mut app.activity.show, &[Show::All, Show::Running, Show::Fine, Show::Warnings, Show::Failed].map(|w| (w, w.name())));
        segments(ui, &mut app.activity.day, &[(false, "Any time"), (true, "Last 24 hours")]);
        let name = snap.job(&app.activity.job).map(|v| v.label()).unwrap_or_else(|| "All jobs".into());
        egui::ComboBox::from_id_salt("activity-job").selected_text(name).width(220.0).show_ui(ui, |ui| {
            ui.selectable_value(&mut app.activity.job, String::new(), "All jobs");
            for v in &snap.jobs {
                ui.selectable_value(&mut app.activity.job, v.job.id.clone(), v.label());
            }
        });
    });
    let since = app.now - chrono::Duration::hours(24);
    let list: Vec<&Session> = snap
        .sessions
        .iter()
        .filter(|s| app.activity.job.is_empty() || s.job_id == app.activity.job)
        .filter(|s| app.activity.show.fits(s) && (!app.activity.day || recent(s, since)))
        .collect();
    if !list.iter().any(|s| s.id == app.activity.open) {
        app.activity.open = list.first().map(|s| s.id.clone()).unwrap_or_default();
    }
    if list.is_empty() {
        let title = match app.activity.show {
            Show::Running => "Nothing is running",
            Show::Warnings => "No warnings",
            Show::Failed => "Nothing failed",
            _ => "No runs here",
        };
        if empty(ui, title, if app.activity.day { "In the last 24 hours." } else { "With this filter." }, Some("Show all runs")) {
            app.activity.clear_filter();
        }
        return;
    }
    let p = pal(ui);
    let (w, h) = (ui.available_width(), ui.available_height() - 16.0);
    let left = (w * 0.4).clamp(360.0, 480.0);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 14.0;
        ui.allocate_ui_with_layout(vec2(left, h), egui::Layout::top_down(egui::Align::Min), |ui| {
            egui::Frame::new().fill(p.surface).corner_radius(CornerRadius::same(RADIUS)).inner_margin(6).show(ui, |ui| {
                ui.set_height(h - 12.0);
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 0.0;
                egui::ScrollArea::vertical().id_salt("runs").auto_shrink(false).show_rows(ui, 56.0, list.len(), |ui, range| {
                    for s in &list[range] {
                        row_(app, ui, s);
                    }
                });
            });
        });
        ui.allocate_ui_with_layout(vec2(w - left - 14.0, h), egui::Layout::top_down(egui::Align::Min), |ui| {
            if let Some(s) = list.iter().find(|s| s.id == app.activity.open) {
                read_log(app, s);
                ui.spacing_mut().item_spacing.x = 8.0;
                log(app, ui, s, h);
            }
        });
    });
}

/// One run in the list.
fn row_(app: &mut App, ui: &mut Ui, s: &Session) {
    let p = pal(ui);
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 56.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{} {}", s.job_name, title(&s.kind))));
    let on = app.activity.open == s.id;
    if on || resp.hovered() || resp.has_focus() {
        ui.painter().rect_filled(r.shrink(1.0), CornerRadius::same(9), if on { p.raised } else { fade(p.raised, 0.5) });
    }
    let c = pos2(r.left() + 24.0, r.center().y);
    let st = s.display_status();
    if st == store::ST_RUNNING {
        egui::Spinner::new().color(p.accent).paint_at(ui, Rect::from_center_size(c, vec2(20.0, 20.0)));
    } else {
        level_mark(ui.painter(), c, 20.0, status_level(st), &p);
    }
    let x = r.left() + 48.0;
    let time = s.start.map(|t| when(t, app.now)).unwrap_or_default();
    clipped(ui.painter(), pos2(x, c.y - 9.5), &if s.scope == Scope::System { format!("{} (admin)", s.job_name) } else { s.job_name.clone() }, semi(14.0), p.text, r.width() - 210.0);
    let line = format!("{}{}", title(&s.kind), if s.stats.bytes_written > 0 && s.kind == "backup" { format!(", {} new", human_bytes(s.stats.bytes_written)) } else { String::new() });
    clipped(ui.painter(), pos2(x, c.y + 10.0), &line, body(12.5), p.sub, r.width() - 210.0);
    text_at(ui.painter(), pos2(r.right() - 12.0, c.y - 9.5), Align2::RIGHT_CENTER, time, body(12.5), p.sub);
    text_at(ui.painter(), pos2(r.right() - 12.0, c.y + 10.0), Align2::RIGHT_CENTER, human_duration(s.duration_secs()), body(12.5), p.faint);
    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
        app.activity.open = s.id.clone();
    }
}

/// The log of the open run.
fn log(app: &mut App, ui: &mut Ui, s: &Session, h: f32) {
    let p = pal(ui);
    egui::Frame::new().fill(p.surface).corner_radius(CornerRadius::same(RADIUS)).inner_margin(18).show(ui, |ui| {
        ui.set_height(h - 36.0);
        ui.set_width(ui.available_width());
        let st = s.display_status();
        let running = st == store::ST_RUNNING;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let state = match st {
                    "Running" => "running",
                    "Success" => "finished",
                    "Warning" => "finished with warnings",
                    "Failed" => "failed",
                    "Interrupted" => "was interrupted",
                    _ => "was stopped",
                };
                ui.label(txt(format!("{} {state}", title(&s.kind)), display(19.0), p.text));
                let who = if s.trigger == "schedule" { "by the schedule" } else { "by you" };
                note(ui, format!("{}, {}, started {who}", s.job_name, s.start.map(|t| when(t, app.now)).unwrap_or_default()));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                if running && button(ui, "Stop", Kind::Normal).clicked() {
                    app.stop(s);
                }
                if let Some(l) = app.activity.log.as_ref().filter(|l| !running && l.id == s.id) {
                    if button(ui, "Copy log", Kind::Normal).clicked() {
                        let t: String = l.log.iter().map(|l| format!("{} {:?} {}\n", l.t.format("%Y-%m-%d %H:%M:%S"), l.level, l.msg)).collect();
                        ui.ctx().copy_text(t);
                        app.ok("Log copied");
                    }
                }
            });
        });
        if running {
            super::timeline::progress(ui, s);
        } else if !s.message.is_empty() {
            ui.add(egui::Label::new(txt(&s.message, body(14.0), if st == store::ST_FAILED { p.bad } else { p.text })).wrap().selectable(true));
        }
        hairline(ui);
        let Some(l) = app.activity.log.as_ref().filter(|l| l.id == s.id) else {
            ui.add(egui::Spinner::new().color(p.accent));
            return;
        };
        egui::ScrollArea::vertical().id_salt(&s.id).auto_shrink(false).stick_to_bottom(running).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 5.0;
            for line in &l.log {
                ui.horizontal_top(|ui| {
                    ui.add(egui::Label::new(txt(line.t.format("%H:%M:%S").to_string(), egui::FontId::monospace(12.0), p.faint)));
                    let c = match line.level {
                        Level::Error => p.bad,
                        Level::Warn => p.warn,
                        _ => p.text,
                    };
                    ui.add(egui::Label::new(txt(&line.msg, body(13.5), c)).wrap().selectable(true));
                });
            }
        });
    });
}
