//! Home: every job is a lane on one shared time axis. The past is solid, now is a
//! line, the future is hollow. Click a moment to see what is in it and what it can do.

use super::job_editor::Editor;
use super::theme::*;
use super::App;
use chrono::{DateTime, Datelike, Duration, Local, NaiveTime, TimeZone};
use eframe::egui::{self, pos2, vec2, Align2, CornerRadius, Margin, Rect, Sense, Stroke, StrokeKind, Ui};
use lifeboat_core::launch::Task;
use lifeboat_core::request::Request;
use lifeboat_core::snapshot::{when, JobView};
use lifeboat_core::timeline::{marks, Mark, What};
use lifeboat_engine::health::HealthLevel;
use lifeboat_engine::model::*;
use lifeboat_engine::store::{PointSummary, Session};

/// How much time the timeline shows.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Range {
    Day,
    #[default]
    Week,
    Month,
    Year,
}

impl Range {
    /// The range in days.
    fn days(self) -> f64 {
        match self {
            Range::Day => 1.5,
            Range::Week => 9.0,
            Range::Month => 36.0,
            Range::Year => 400.0,
        }
    }
}

/// What the lower half talks about.
#[derive(Clone, PartialEq, Debug)]
pub enum Pick {
    Point(String),
    Session(String),
    Missed,
    Upcoming(DateTime<Local>),
}

/// What Home remembers between frames.
#[derive(Default)]
pub struct State {
    pub range: Range,
    /// Days the view is moved into the past.
    pub back: f64,
    pub job: String,
    pub pick: Option<Pick>,
    /// The note being typed for a pin.
    pin_note: Option<String>,
}

// Width of the job names on the left, and height of one lane.
const LEFT: f32 = 232.0;
const LANE: f32 = 62.0;

/// When something happens, in a few words, starting with a capital letter.
pub fn when_cap(t: DateTime<Local>, now: DateTime<Local>) -> String {
    let s = when(t, now);
    s[..1].to_uppercase() + &s[1..]
}

/// Makes sure a job is chosen. False when there is none, and says what to do then.
pub fn choose_job(app: &mut App, ui: &mut Ui) -> bool {
    if app.snap.jobs.is_empty() {
        let text = "Lifeboat keeps dated copies of your folders on a drive or network share, so you can go back to any day. Choose what matters to you and where the copy should live.";
        if empty(ui, "Nothing is backed up yet", text, Some("Create a backup")) {
            app.editor = Some(Editor::new(&app.snap));
        }
        return false;
    }
    let snap = app.snap.clone();
    if snap.job(&app.timeline.job).is_none() {
        let first = snap.jobs.iter().max_by_key(|v| (v.health.level, std::cmp::Reverse(snap.jobs.iter().position(|x| x.job.id == v.job.id))));
        app.timeline.job = first.map(|v| v.job.id.clone()).unwrap_or_default();
        app.timeline.pick = None;
    }
    true
}

/// The Home page.
pub fn show(app: &mut App, ui: &mut Ui) {
    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        headline(app, ui);
        ui.add_space(8.0);
        axis(app, ui);
        ui.add_space(4.0);
        detail(app, ui);
        ui.add_space(24.0);
    });
}

/// The headline: how everything stands, in one sentence.
fn headline(app: &mut App, ui: &mut Ui) {
    let p = pal(ui);
    let h = app.snap.headline(app.now);
    ui.horizontal(|ui| {
        level_icon(ui, h.level, 40.0);
        ui.add_space(4.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(txt(&h.title, display(26.0), p.text));
            ui.label(txt(&h.detail, body(14.0), p.sub));
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if app.snap.settings.paused(app.now).is_some() && button(ui, "Resume", Kind::Normal).clicked() {
                app.save_settings(|s| s.paused_until = None);
            }
        });
    });
}

// ------------------------------------------------------------------ the axis

/// Labelled ticks and unlabelled ones for a span of time.
fn ticks(from: DateTime<Local>, until: DateTime<Local>, r: Range, now: DateTime<Local>) -> Vec<(DateTime<Local>, String)> {
    let midnight = |d: chrono::NaiveDate| Local.from_local_datetime(&d.and_time(NaiveTime::MIN)).earliest();
    let mut out = Vec::new();
    let mut d = from.date_naive();
    while d <= until.date_naive() {
        let Some(t) = midnight(d) else { break };
        let away = (d - now.date_naive()).num_days();
        match r {
            Range::Day => {
                for h in (0..24).step_by(6) {
                    let at = t + Duration::hours(h);
                    let name = if h > 0 { format!("{h:02}:00") } else if away == 0 { "Today".into() } else if away == 1 { "Tomorrow".into() } else { d.format("%a %-d").to_string() };
                    out.push((at, name));
                }
            }
            Range::Week => out.push((t, if away == 0 { "Today".into() } else { d.format("%a %-d").to_string() })),
            Range::Month if d.weekday().num_days_from_monday() == 0 => out.push((t, d.format("%-d %b").to_string())),
            Range::Year if d.day() == 1 => out.push((t, if d.month() == 1 { d.format("%Y").to_string() } else { d.format("%b").to_string() })),
            _ => {}
        }
        d += Duration::days(1);
    }
    out.retain(|(t, _)| *t >= from && *t <= until);
    out
}

/// The short status next to a job's name.
pub fn lane_status(v: &JobView, now: DateTime<Local>) -> (String, HealthLevel) {
    if let Some(s) = &v.running {
        let pct = (s.progress.fraction() * 100.0) as u32;
        let what = match s.kind.as_str() {
            "verify" => "Checking",
            "restore" => "Restoring",
            "rehearse" => "Rehearsing",
            "copy" => "Copying to the second place",
            _ => "Backing up",
        };
        return (if pct > 0 { format!("{what}, {pct}%") } else { format!("{what}…") }, HealthLevel::Ok);
    }
    if let Some(i) = v.health.issues.iter().filter(|i| i.level >= HealthLevel::Warning).max_by_key(|i| i.level) {
        // the whole story is in the card below
        let short = if i.text.starts_with("Missed") { "Missed its last run".into() } else { i.text.clone() };
        return (short, i.level);
    }
    if let Some(w) = v.waiting.as_ref().filter(|_| v.health.next_run.is_some()) {
        return (w[..1].to_uppercase() + &w[1..], HealthLevel::Unknown);
    }
    if !v.job.enabled {
        return ("Switched off".into(), HealthLevel::Unknown);
    }
    match v.health.next_run {
        Some(t) => (format!("Next {}", when(t, now)), HealthLevel::Unknown),
        None => ("Runs when you start it".into(), HealthLevel::Unknown),
    }
}

/// Bar height for an amount of new data, against what is a lot for this job. The first
/// backup holds everything, so "a lot" is the 90th percentile rather than the maximum.
fn height(written: i64, v: &JobView) -> f32 {
    let mut all: Vec<i64> = v.state.points.iter().map(|p| p.written).collect();
    all.sort_unstable();
    let much = all.get(all.len() * 9 / 10).copied().unwrap_or(0).max(1);
    egui::lerp(10.0..=36.0, (written.max(0) as f32 / much as f32).sqrt().min(1.0))
}

/// The lanes on their shared time axis.
fn axis(app: &mut App, ui: &mut Ui) {
    let p = pal(ui);
    let snap = app.snap.clone();
    let now = app.now;
    egui::Frame::new().fill(p.surface).corner_radius(CornerRadius::same(RADIUS)).inner_margin(Margin { left: 0, right: 0, top: 12, bottom: 8 }).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.add_space(18.0);
            if segments(ui, &mut app.timeline.range, &[(Range::Day, "Day"), (Range::Week, "Week"), (Range::Month, "Month"), (Range::Year, "Year")]) {
                app.timeline.back = 0.0;
            }
            if app.timeline.back > 0.01 && button(ui, "Back to now", Kind::Quiet).clicked() {
                app.timeline.back = 0.0;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(18.0);
                legend(ui);
            });
        });

        let w = ui.available_width();
        let (area, bg) = ui.allocate_exact_size(vec2(w, 30.0 + LANE * snap.jobs.len() as f32), Sense::click_and_drag());
        let plot = Rect::from_min_max(pos2(area.left() + LEFT, area.top() + 28.0), pos2(area.right() - 18.0, area.bottom()));
        let range = app.timeline.range;
        let mut span = range.days();
        if range == Range::Year {
            // do not show months before the first backup
            let oldest = snap.jobs.iter().filter_map(|v| v.state.points.first()?.created).min().unwrap_or(now);
            span = span.min((now - oldest).num_days() as f64 * 1.45).max(60.0);
        }
        // now sits at 78 % so most of the width is for what exists already
        if bg.dragged() {
            app.timeline.back += bg.drag_delta().x as f64 / plot.width() as f64 * span;
        }
        if bg.hovered() {
            let d = ui.input(|i| i.smooth_scroll_delta);
            if d.x != 0.0 {
                app.timeline.back += d.x as f64 / plot.width() as f64 * span;
            }
            if d.x != 0.0 || bg.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            }
        }
        app.timeline.back = app.timeline.back.clamp(0.0, 3650.0);
        let secs = |days: f64| Duration::seconds((days * 86400.0) as i64);
        let until = now + secs(span * 0.22 - app.timeline.back);
        let from = until - secs(span);
        let x = |t: DateTime<Local>| plot.left() + ((t - from).num_seconds() as f64 / (span * 86400.0)) as f32 * plot.width();

        let paint = ui.painter().clone();
        let clip = paint.with_clip_rect(Rect::from_min_max(pos2(plot.left() - 8.0, area.top()), pos2(area.right(), area.bottom())));
        let ticks = ticks(from, until, range, now);
        let mut last_x = f32::MIN;
        for (t, name) in &ticks {
            let tx = x(*t);
            clip.vline(tx, plot.y_range(), Stroke::new(1.0_f32, p.line));
            let covered = (tx + 5.0 - x(now)).abs() < 30.0 || (tx < x(now) && tx + 44.0 > x(now) - 24.0);
            if tx - last_x > 44.0 && tx < plot.right() - 24.0 && !covered {
                text_at(&clip, pos2(tx + 5.0, area.top() + 14.0), Align2::LEFT_CENTER, name, if name == "Today" { semi(12.0) } else { body(12.0) }, if name == "Today" { p.text } else { p.sub });
                last_x = tx;
            }
        }

        let mut hovering = false;
        for (i, v) in snap.jobs.iter().enumerate() {
            let y = plot.top() + LANE * i as f32;
            let lane = Rect::from_min_size(pos2(area.left(), y), vec2(w, LANE));
            let hue = p.hue(&v.job.id);
            let chosen = app.timeline.job == v.job.id;
            // the name plate
            let plate = Rect::from_min_max(lane.min + vec2(8.0, 3.0), pos2(plot.left() - 12.0, lane.bottom() - 3.0));
            let resp = ui.interact(plate, ui.id().with(("lane", &v.job.id)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, v.label()));
            if chosen || resp.hovered() || resp.has_focus() {
                paint.rect_filled(plate, CornerRadius::same(10), fade(p.raised, if chosen { 1.0 } else { 0.5 }));
            }
            if resp.clicked() || resp.secondary_clicked() {
                app.timeline.job = v.job.id.clone();
                app.timeline.pick = None;
            }
            let icon = Rect::from_center_size(pos2(plate.left() + 26.0, plate.center().y), vec2(34.0, 34.0));
            paint_tile(&paint, icon, job_glyph(&v.job), hue, p.bg);
            let tx = icon.right() + 11.0;
            let (status, level) = lane_status(v, now);
            clipped(&paint, pos2(tx, plate.center().y - 9.0), &v.label(), semi(14.0), p.text, plate.right() - tx - 6.0);
            let sc = if level >= HealthLevel::Warning { p.level(level) } else { p.sub };
            clipped(&paint, pos2(tx, plate.center().y + 9.5), &status, body(12.5), sc, plate.right() - tx - 6.0);
            resp.context_menu(|ui| super::menu::job_menu(app, ui, v));
            if resp.hovered() && level >= HealthLevel::Warning {
                resp.on_hover_text(status);
            }

            // the lane itself
            let base = lane.center().y;
            clip.hline(plot.left()..=x(now).clamp(plot.left(), plot.right()), base, Stroke::new(2.0_f32, fade(hue, 0.28)));
            let ms = marks(v, &snap.sessions, from, until, now);
            let buckets = bucket(&ms, v, &x);
            for b in &buckets {
                let m = &ms[b.show];
                let mx = b.x;
                let hit = Rect::from_center_size(pos2(mx, base), vec2(b.gap.clamp(10.0, 22.0), LANE - 8.0)).intersect(clip.clip_rect());
                if hit.width() < 2.0 {
                    continue;
                }
                let id = ui.id().with(("mark", &v.job.id, m.at.timestamp(), b.show));
                let r = ui.interact(hit, id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                hovering |= r.hovered();
                let to = match &m.what {
                    What::Point(k) => Some(Pick::Point(v.state.points[*k].id.clone())),
                    What::Failed(s) | What::Stopped(s) => Some(Pick::Session(s.clone())),
                    What::Missed => Some(Pick::Missed),
                    What::Upcoming => Some(Pick::Upcoming(m.at)),
                    What::Running => v.running.as_ref().map(|s| Pick::Session(s.id.clone())),
                };
                let picked = chosen && to.is_some() && current_pick(app, v) == to;
                draw_mark(&clip, pos2(mx, base), m, v, b, hue, picked, r.hovered(), &p);
                let r = r.on_hover_ui(|ui| tip(ui, m, v, b, now));
                if r.clicked() {
                    app.timeline.job = v.job.id.clone();
                    app.timeline.pick = to;
                    app.timeline.pin_note = None;
                }
            }
        }
        // now
        let nx = x(now);
        if nx > plot.left() - 4.0 && nx < plot.right() + 4.0 {
            clip.vline(nx, plot.top() - 2.0..=plot.bottom() - 4.0, Stroke::new(2.0_f32, p.accent));
            let tag = Rect::from_center_size(pos2(nx, area.top() + 14.0), vec2(48.0, 20.0));
            clip.rect_filled(tag, CornerRadius::same(10), p.accent);
            text_at(&clip, tag.center(), Align2::CENTER_CENTER, now.format("%H:%M"), semi(12.0), p.on_accent);
        }
        if !hovering && bg.clicked() {
            app.timeline.pick = None;
        }
    });
}

/// Restore points close together on screen, drawn as one mark.
struct Bucket {
    /// Index of the mark that stands for the bucket: the worst, else the newest.
    show: usize,
    n: usize,
    x: f32,
    gap: f32,
}

/// Marks closer than a finger are drawn as one.
fn bucket(ms: &[Mark], v: &JobView, x: &impl Fn(DateTime<Local>) -> f32) -> Vec<Bucket> {
    let rank = |m: &Mark| match &m.what {
        What::Failed(_) => 4,
        What::Missed | What::Running => 3,
        What::Point(i) if v.state.points[*i].pinned => 2,
        What::Stopped(_) | What::Point(_) => 1,
        What::Upcoming => 0,
    };
    let mut out: Vec<Bucket> = Vec::new();
    for (i, m) in ms.iter().enumerate() {
        let mx = x(m.at);
        match out.last_mut() {
            Some(b) if mx - b.x < if rank(m) == 0 { 15.0 } else { 11.0 } && (rank(m) == 0) == (rank(&ms[b.show]) == 0) => {
                b.n += 1;
                if rank(m) >= rank(&ms[b.show]) {
                    b.show = i;
                }
            }
            last => {
                let gap = last.map(|b| mx - b.x).unwrap_or(22.0);
                out.push(Bucket { show: i, n: 1, x: mx, gap });
            }
        }
    }
    out
}

/// Draws one mark. Its shape and colour say what it is: a cross on red for a failure,
/// an amber ring for a warning, a pulsing dot for a run going on now.
#[allow(clippy::too_many_arguments)]
fn draw_mark(p: &egui::Painter, c: egui::Pos2, m: &Mark, v: &JobView, b: &Bucket, hue: egui::Color32, picked: bool, hot: bool, pal: &Palette) {
    let w = 9.0;
    match &m.what {
        What::Point(i) => {
            let pt = &v.state.points[*i];
            let h = height(pt.written, v);
            let r = Rect::from_center_size(c, vec2(w, h));
            if picked || hot {
                p.rect_filled(r.expand(5.0), CornerRadius::same(10), fade(if picked { pal.text } else { hue }, 0.2));
            }
            let damaged = pt.verified == "failed";
            p.rect_filled(r, CornerRadius::same(5), if damaged { pal.bad } else if picked { pal.text } else { hue });
            if b.n > 1 {
                p.rect_filled(r.translate(vec2(-3.0, 0.0)).shrink2(vec2(3.0, 3.0)), CornerRadius::same(3), fade(hue, 0.6));
            }
            if pt.pinned {
                let t = c - vec2(0.0, h / 2.0 + 7.0);
                p.circle_filled(t, 3.2, pal.text);
            }
        }
        What::Failed(_) => {
            p.circle_filled(c, if hot || picked { 12.0 } else { 10.0 }, pal.bad);
            cross(p, c, 10.0, pal.bg);
        }
        What::Stopped(_) => {
            p.circle_filled(c, if hot || picked { 9.0 } else { 7.0 }, pal.surface);
            p.circle_stroke(c, if hot || picked { 9.0 } else { 7.0 }, Stroke::new(2.0_f32, pal.warn));
            p.hline(c.x - 3.0..=c.x + 3.0, c.y, Stroke::new(2.0_f32, pal.warn));
        }
        What::Missed => {
            p.circle_filled(c, 12.0, pal.surface);
            triangle(p, c, if hot || picked { 21.0 } else { 18.0 }, pal.warn);
        }
        What::Running => {
            let t = p.ctx().input(|i| i.time);
            let pulse = (t * 2.4).sin() as f32 * 0.5 + 0.5;
            p.circle_filled(c, 12.0 + 5.0 * pulse, fade(pal.accent, 0.22));
            p.circle_filled(c, 8.0, pal.accent);
            p.ctx().request_repaint_after(std::time::Duration::from_millis(50));
        }
        What::Upcoming => {
            let r = Rect::from_center_size(c, vec2(w, 16.0));
            p.rect_stroke(r, CornerRadius::same(5), Stroke::new(1.5_f32, if hot || picked { pal.text } else { pal.faint }), StrokeKind::Inside);
        }
    }
}

/// What the marks mean.
fn legend(ui: &mut Ui) {
    let p = pal(ui);
    // right to left
    for (name, kind) in [("Planned", 0), ("Failed", 1), ("Restore point, taller is more new data", 2)] {
        ui.label(txt(name, body(12.0), p.sub));
        let (r, _) = ui.allocate_exact_size(vec2(13.0, 18.0), Sense::hover());
        let c = r.center();
        match kind {
            0 => drop(ui.painter().rect_stroke(Rect::from_center_size(c, vec2(7.0, 13.0)), CornerRadius::same(4), Stroke::new(1.5_f32, p.faint), StrokeKind::Inside)),
            1 => {
                ui.painter().circle_filled(c, 6.0, p.bad);
                cross(ui.painter(), c, 6.5, p.surface);
            }
            _ => drop(ui.painter().rect_filled(Rect::from_center_size(c, vec2(7.0, 15.0)), CornerRadius::same(4), p.sub)),
        }
        ui.add_space(6.0);
    }
}

/// The tooltip of a mark.
fn tip(ui: &mut Ui, m: &Mark, v: &JobView, b: &Bucket, now: DateTime<Local>) {
    let p = pal(ui);
    ui.spacing_mut().item_spacing.y = 2.0;
    let line = match &m.what {
        What::Point(i) => {
            let pt = &v.state.points[*i];
            format!("{} new data, {}{}", human_bytes(pt.written), plural(pt.files, "file"), if pt.note.is_empty() { String::new() } else { format!("\n{}", pt.note) })
        }
        What::Failed(_) => "This backup failed. Click for the reason".into(),
        What::Stopped(_) => "Stopped before it finished".into(),
        What::Missed => "Should have run, but did not".into(),
        What::Running => "Running now".into(),
        What::Upcoming => "Planned".into(),
    };
    ui.label(txt(when_cap(m.at, now), semi(13.0), p.text));
    ui.label(txt(line, body(13.0), p.sub));
    if b.n > 1 {
        ui.label(txt(format!("and {} more here: zoom in to see them", b.n - 1), body(12.0), p.faint));
    }
}

/// The icon for a job, from what it backs up.
pub fn job_glyph(j: &Job) -> Glyph {
    match j.kind {
        JobKind::EntireComputer => Glyph::Computer,
        JobKind::Volumes => Glyph::Disk,
        JobKind::Files => Glyph::Folder,
    }
}

// ------------------------------------------------------------------ the lower half

/// The chosen moment, or the newest restore point.
fn current_pick(app: &App, v: &JobView) -> Option<Pick> {
    app.timeline.pick.clone().or_else(|| v.state.points.last().map(|p| Pick::Point(p.id.clone())))
}

/// The panel below the timeline for the chosen job or mark.
fn detail(app: &mut App, ui: &mut Ui) {
    let snap = app.snap.clone();
    let Some(v) = snap.job(&app.timeline.job) else { return };
    let gap = 14.0;
    let w = ui.available_width();
    let right = (w * 0.4).clamp(330.0, 460.0);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        ui.allocate_ui_with_layout(vec2(w - right - gap, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            group(ui, |ui| match current_pick(app, v) {
                Some(Pick::Point(id)) => match v.state.points.iter().position(|p| p.id == id) {
                    Some(i) => point(app, ui, v, i),
                    None => note(ui, "This restore point no longer exists. Click another one above.").ctx.request_repaint(),
                },
                Some(Pick::Session(id)) => match snap.sessions.iter().find(|s| s.id == id) {
                    Some(s) => session(app, ui, v, s),
                    None => drop(note(ui, "The log of this run was cleaned up.")),
                },
                Some(Pick::Missed) => {
                    heading(ui, "A backup did not run");
                    note(ui, "The PC was off or asleep, or the place was out of reach. Run it now to close the gap.");
                    ui.add_space(6.0);
                    if button(ui, "Back up now", Kind::Primary).clicked() {
                        app.start(v, Task::Backup { full: false });
                    }
                }
                Some(Pick::Upcoming(t)) => {
                    heading(ui, format!("Planned for {}", when(t, app.now)));
                    let place = v.place.as_ref().map(|p| p.name.as_str()).unwrap_or("its place");
                    note(ui, format!("{} goes to {place}. Only what changed since the last backup is copied.", v.job.name));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if button(ui, "Run it now", Kind::Normal).clicked() {
                            app.start(v, Task::Backup { full: false });
                        }
                        if button(ui, "Change the schedule", Kind::Quiet).clicked() {
                            app.editor = Some(Editor::open(&app.snap, v));
                        }
                    });
                }
                None => {
                    heading(ui, "No restore points yet");
                    note(ui, "The first backup copies everything, so it takes the longest. After that only changes are copied.");
                    ui.add_space(6.0);
                    if v.running.is_none() && button(ui, "Make the first backup", Kind::Normal).clicked() {
                        app.start(v, Task::Backup { full: false });
                    }
                }
            });
        });
        ui.allocate_ui_with_layout(vec2(right, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            job_card(app, ui, v)
        });
    });
}

/// "label  value" pairs laid out in columns.
fn facts(ui: &mut Ui, items: &[(&str, String)]) {
    let p = pal(ui);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(26.0, 10.0);
        for (k, v) in items {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.label(txt(v, semi(15.0), p.text));
                ui.label(txt(*k, body(12.5), p.sub));
            });
        }
    });
}

/// One restore point: what it holds and what can be done with it.
fn point(app: &mut App, ui: &mut Ui, v: &JobView, i: usize) {
    let p = pal(ui);
    let pt: &PointSummary = &v.state.points[i];
    let Some(at) = pt.created else { return };
    ui.horizontal(|ui| {
        ui.label(txt(when_cap(at, app.now), display(19.0), p.text));
        ui.label(txt(human_age(at, app.now), body(13.0), p.sub));
        if pt.pinned {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(txt(if pt.note.is_empty() { "Pinned" } else { &pt.note }, semi(13.0), p.text));
                let (r, _) = ui.allocate_exact_size(vec2(8.0, 18.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 3.5, p.text);
            });
        }
    });
    ui.add_space(4.0);
    let mut f = vec![("in this backup", human_bytes(pt.size)), ("files", group_digits(pt.files)), ("new data stored", human_bytes(pt.written))];
    if pt.new_files + pt.changed_files + pt.removed_files > 0 {
        f.push(("new", group_digits(pt.new_files)));
        f.push(("changed", group_digits(pt.changed_files)));
        f.push(("deleted", group_digits(pt.removed_files)));
    } else if i > 0 && pt.written == 0 {
        f.push(("since the one before", "No changes".into()));
    }
    facts(ui, &f);
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let (l, t) = match pt.verified.as_str() {
            "ok" => (HealthLevel::Ok, "Checked: all of its data is there"),
            "failed" => (HealthLevel::Critical, "Damaged: some stored data did not match. Run a new backup, it replaces broken data"),
            _ => (HealthLevel::Unknown, "Not checked yet"),
        };
        level_icon(ui, l, 18.0);
        note(ui, t);
    });
    ui.add_space(8.0);
    let (id, scope, job) = (pt.id.clone(), v.job.scope, v.job.id.clone());
    ui.horizontal_wrapped(|ui| {
        if button(ui, "Browse and restore", Kind::Normal).clicked() {
            super::files::open(app, &job, &id);
        }
        if i > 0 && button(ui, "What changed", Kind::Normal).on_hover_text("Compare with the restore point before this one").clicked() {
            super::files::compare(app, &job, &v.state.points[i - 1].id, &id);
        }
        if pt.pinned {
            if button(ui, "Unpin", Kind::Normal).clicked() {
                app.tell("Unpinning", scope, Request::Pin { job: job.clone(), point: id.clone(), note: None }, "Unpinned. The usual clean-up applies to it again");
            }
        } else if button(ui, "Pin", Kind::Normal).on_hover_text("Keep this moment whatever the clean-up rules say").clicked() {
            app.timeline.pin_note = Some(String::new());
        }
        more(ui, |ui| {
            if ui.button("Check this restore point").clicked() {
                app.start(v, Task::Verify { point: Some(id.clone()), full: true });
                ui.close_menu();
            }
            if ui.button("Rehearse a restore from it").clicked() {
                app.start(v, Task::Rehearse { point: Some(id.clone()) });
                ui.close_menu();
            }
            ui.separator();
            ui.add_enabled_ui(!pt.pinned && v.state.points.len() > 1, |ui| {
                if ui.button(txt("Delete this restore point", body(14.0), p.bad)).clicked() {
                    let text = format!("The backup of \"{}\" from {} is removed for good. Other restore points keep everything they need.", v.job.name, when(at, app.now));
                    let req = Request::DeletePoint { job: job.clone(), point: id.clone() };
                    app.confirm("Delete this restore point?", text, "Delete", move |app| {
                        app.timeline.pick = None;
                        app.tell("Deleting", scope, req, "Restore point deleted");
                    });
                    ui.close_menu();
                }
            });
        });
    });
    if let Some(mut n) = app.timeline.pin_note.take() {
        ui.add_space(4.0);
        let mut keep = true;
        ui.horizontal(|ui| {
            let r = field(ui, &mut n, "Why keep it? For example: before the upgrade", 330.0);
            if n.is_empty() && !r.has_focus() && !r.lost_focus() {
                r.request_focus();
            }
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if button(ui, "Pin it", Kind::Normal).clicked() || enter {
                app.tell("Pinning", scope, Request::Pin { job: job.clone(), point: id.clone(), note: Some(n.trim().to_string()) }, "Pinned. It stays until you unpin it");
                keep = false;
            }
            if button(ui, "Cancel", Kind::Quiet).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                keep = false;
            }
        });
        if keep {
            app.timeline.pin_note = Some(n);
        }
    }
}

/// A running run's progress bar and numbers.
pub fn progress(ui: &mut Ui, s: &Session) {
    let p = pal(ui);
    let pr = &s.progress;
    let w = ui.available_width();
    bar(ui, pr.fraction(), p.accent, w);
    let mut t = pr.phase.clone();
    if pr.bytes_total > 0 {
        t += &format!("  {} of {}", human_bytes(pr.bytes_done), human_bytes(pr.bytes_total));
    } else if pr.files_done > 0 {
        t += &format!("  {}", plural(pr.files_done, "file"));
    }
    if pr.rate > 0 {
        t += &format!("  {}/s", human_bytes(pr.rate));
        if pr.bytes_total > pr.bytes_done {
            t += &format!("  about {} left", human_duration((pr.bytes_total - pr.bytes_done) / pr.rate));
        }
    }
    ui.label(txt(t, body(13.0), p.sub));
}

/// One run, with its result.
fn session(app: &mut App, ui: &mut Ui, v: &JobView, s: &Session) {
    let running = v.running.as_ref().is_some_and(|r| r.id == s.id);
    let title = match s.display_status() {
        _ if running => "Backing up now",
        "Failed" => "This backup failed",
        "Success" | "Warning" => "This backup finished",
        _ => "This backup was stopped",
    };
    heading(ui, title);
    if let Some(t) = s.start {
        note(ui, format!("Started {}, {}", when(t, app.now), human_duration(s.duration_secs())));
    }
    if running {
        progress(ui, s);
    } else if !s.message.is_empty() {
        strong(ui, &s.message);
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if running {
            if button(ui, "Stop", Kind::Normal).clicked() {
                app.stop(s);
            }
        } else if v.running.is_none() && button(ui, "Try again now", Kind::Normal).clicked() {
            app.start(v, Task::Backup { full: false });
        }
        if button(ui, "Open the log", Kind::Quiet).clicked() {
            super::activity::open(app, &s.id);
        }
    });
}

/// A "More" menu for the less common actions.
fn more(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let p = pal(ui);
    ui.menu_button(txt("More", body(14.0), p.text), |ui| {
        ui.set_min_width(220.0);
        ui.style_mut().visuals.widgets.inactive.weak_bg_fill = egui::Color32::TRANSPARENT;
        ui.style_mut().visuals.widgets.inactive.bg_stroke = Stroke::NONE;
        add(ui)
    });
}

/// A job's card: health, last and next run, and its main actions.
pub fn job_card(app: &mut App, ui: &mut Ui, v: &JobView) {
    let p = pal(ui);
    group(ui, |ui| {
        ui.horizontal(|ui| {
            tile(ui, job_glyph(&v.job), p.hue(&v.job.id), 34.0);
            ui.add_space(3.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.add(egui::Label::new(txt(v.label(), semi(15.0), p.text)).truncate());
                let place = v.place.as_ref().map(|d| d.name.clone()).unwrap_or_else(|| "no place".into());
                let second = v.copy.as_ref().map(|d| format!(" and {}", d.name)).unwrap_or_default();
                ui.add(egui::Label::new(txt(format!("{}, to {place}{second}", v.job.schedule.describe()), body(12.5), p.sub)).truncate());
            });
        });
        if let Some(s) = &v.running {
            ui.add_space(4.0);
            progress(ui, s);
        }
        let problems: Vec<_> = v.health.issues.iter().filter(|i| i.level >= HealthLevel::Warning).collect();
        if !problems.is_empty() {
            ui.add_space(2.0);
            for i in problems {
                ui.horizontal_top(|ui| {
                    level_icon(ui, i.level, 18.0);
                    ui.add(egui::Label::new(txt(&i.text, body(13.5), p.text)).wrap());
                });
            }
            // not just that there was a problem, but which
            let last = app.snap.sessions.iter().find(|s| s.id == v.state.last_session && s.status != "Success" && !s.log.is_empty()).cloned();
            if let Some(s) = last.filter(|_| v.running.is_none()) {
                for l in s.log.iter().filter(|l| !v.state.last_message.contains(&l.msg)) {
                    ui.add(egui::Label::new(txt(&l.msg, body(12.5), p.sub)).wrap().selectable(true));
                }
                if button(ui, "Open the log", Kind::Quiet).clicked() {
                    super::activity::open(app, &s.id);
                }
            }
            if !v.state.unusual.is_empty() && button(ui, "That was me, all good", Kind::Normal).clicked() {
                app.tell("Saving", v.job.scope, Request::Acknowledge { job: v.job.id.clone() }, "Noted. Lifeboat stops warning about it");
            }
        }
        hairline(ui);
        let checks = v.checks();
        let good = checks.iter().filter(|c| c.ok).count();
        ui.horizontal(|ui| {
            strong(ui, "How safe is it?");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(txt(format!("{good} of {}", checks.len()), semi(13.0), if good == checks.len() { p.accent } else { p.sub }));
            });
        });
        for c in checks {
            ui.horizontal_top(|ui| {
                level_icon(ui, if c.ok { HealthLevel::Ok } else { HealthLevel::Unknown }, 18.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.label(txt(c.title, body(13.5), p.text));
                    ui.add(egui::Label::new(txt(&c.text, body(12.5), p.sub)).wrap());
                });
            });
        }
    });
}

/// "1 234 567" with thin spaces: big counts are easier to read in groups.
pub fn group_digits(n: i64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 && c != '-' {
            out.push('\u{2009}');
        }
        out.push(c);
    }
    out
}
