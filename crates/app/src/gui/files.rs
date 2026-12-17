//! Files: pick a job, slide to a moment, and look at the disk as it was then.
//! Search looks through every restore point at once, so deleted files turn up too.

use lifeboat_engine::errors::tell;
use super::theme::*;
use super::timeline::{job_glyph, when_cap};
use super::{modal, App, Page};
use anyhow::Result;
use chrono::{DateTime, Local, TimeZone};
use eframe::egui::{self, pos2, vec2, Align2, CornerRadius, Key, Rect, Sense, Stroke, Ui};
use lifeboat_core::launch::Task;
use lifeboat_core::request::{self, Request, Response};
use lifeboat_core::snapshot::JobView;
use lifeboat_engine::health::HealthLevel;
use lifeboat_engine::history::{Change, ChangeKind, Diff, Found, Version};
use lifeboat_engine::manifest::{Entry, Manifest};
use lifeboat_engine::model::*;
use lifeboat_engine::ops::Conflict;
use lifeboat_engine::retention::point_time;
use lifeboat_engine::util;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// A manifest arranged for browsing.
pub struct Index {
    entries: Vec<Entry>,
    /// Folder path ("" for the top) to the entries in it.
    inside: HashMap<String, Vec<u32>>,
    /// Bytes below each folder.
    below: HashMap<String, i64>,
}

impl Index {
    /// Indexes a restore point once, so opening a folder of a million files stays instant.
    pub fn new(m: Manifest) -> Index {
        let known: std::collections::HashSet<&str> = m.entries.iter().map(|e| e.path.as_str()).collect();
        let mut inside: HashMap<String, Vec<u32>> = HashMap::new();
        let mut below: HashMap<String, i64> = HashMap::new();
        for (i, e) in m.entries.iter().enumerate() {
            let up = util::parent(&e.path);
            let top = up == e.path || !known.contains(up.as_str());
            inside.entry(if top { String::new() } else { up.clone() }).or_default().push(i as u32);
            let mut at = if top { None } else { Some(up) };
            while let Some(dir) = at.filter(|_| e.size > 0) {
                let next = util::parent(&dir);
                at = (next != dir && known.contains(next.as_str())).then_some(next);
                *below.entry(dir).or_default() += e.size;
            }
        }
        drop(known);
        let mut ix = Index { entries: m.entries, inside, below };
        let mut inside = std::mem::take(&mut ix.inside);
        for v in inside.values_mut() {
            v.sort_by_cached_key(|i| ix.sort_key(*i));
        }
        ix.inside = inside;
        ix
    }
    /// Folders first, then names without regard to case, as file managers do.
    fn sort_key(&self, i: u32) -> (bool, String) {
        let e = &self.entries[i as usize];
        (e.kind != "d", e.path.to_lowercase())
    }
    /// A file's size, or everything inside a folder.
    fn size(&self, e: &Entry) -> i64 {
        if e.kind == "d" {
            self.below.get(&e.path).copied().unwrap_or(0)
        } else {
            e.size
        }
    }
    /// Where browsing starts: inside the only source, or a list of all sources.
    fn start(&self) -> String {
        let mut at = String::new();
        // skip /home and /home/you when they lead to just one folder
        while let Some([one]) = self.inside.get(&at).map(|v| v.as_slice()) {
            let e = &self.entries[*one as usize];
            if e.kind != "d" {
                break;
            }
            at = e.path.clone();
        }
        at
    }
}

/// Something loading in the background: not yet, done, or failed.
#[derive(Clone)]
enum Load<T> {
    Busy,
    Ready(T),
    Failed(String),
}

/// Two restore points side by side.
struct Compare {
    old: String,
    new: String,
    diff: Load<Arc<Diff>>,
    only: Option<ChangeKind>,
}

/// The restore dialog: what, where to, and what to do with files already there.
struct Restore {
    point: String,
    paths: Vec<String>,
    what: String,
    original: bool,
    folder: String,
    conflict: Conflict,
}

/// The column the file list is sorted by.
#[derive(Default, Clone, Copy, PartialEq)]
enum Sort {
    #[default]
    Name,
    Size,
    Modified,
}

/// What the Files page remembers between frames.
#[derive(Default)]
pub struct State {
    pub job: String,
    pub point: String,
    /// The point under the finger while sliding.
    sliding: Option<usize>,
    index: Option<(String, Load<Arc<Index>>)>,
    dir: String,
    sort: Sort,
    /// Ticked paths with their size.
    ticked: BTreeMap<String, i64>,
    /// The file the side panel is about.
    open: Option<String>,
    versions: Option<(String, Load<Vec<Version>>)>,
    pub search: String,
    pub focus_search: bool,
    found: Option<(String, Load<Arc<Vec<Found>>>)>,
    compare: Option<Compare>,
    restore: Option<Restore>,
}

impl State {
    /// Moves to another moment, keeping the open folder when it still exists there.
    fn at(&mut self, job: &str, point: &str) {
        if self.job != job {
            *self = State { job: job.into(), sort: self.sort, ..Default::default() };
        }
        self.point = point.into();
        self.sliding = None;
        self.compare = None;
        self.found = None;
        self.search.clear();
    }
}

/// Opens a restore point.
pub fn open(app: &mut App, job: &str, point: &str) {
    app.files.at(job, point);
    app.files.ticked.clear();
    app.go(Page::Files);
    load(app);
}

/// Shows what changed between two moments.
pub fn compare(app: &mut App, job: &str, old: &str, new: &str) {
    app.files.at(job, new);
    app.go(Page::Files);
    let Some(scope) = app.snap.job(job).map(|v| v.job.scope) else { return };
    app.files.compare = Some(Compare { old: old.into(), new: new.into(), diff: Load::Busy, only: None });
    let (o, n) = (old.to_string(), new.to_string());
    app.ask("Comparing", scope, Request::Diff { job: job.into(), old: o.clone(), new: n.clone() }, move |app, r| {
        if let Some(c) = app.files.compare.as_mut().filter(|c| c.old == o && c.new == n) {
            c.diff = match r {
                Ok(Response::Diff(d)) => Load::Ready(Arc::new(d)),
                Ok(_) => Load::Failed(super::ODD_ANSWER.into()),
                Err(e) => Load::Failed(tell(&e)),
            };
        }
    });
}

/// Searches every restore point of a job for a file name.
pub fn search(app: &mut App, job: &str, q: &str) {
    if app.files.job != job {
        let newest = app.snap.job(job).and_then(|v| v.state.points.last()).map(|p| p.id.clone()).unwrap_or_default();
        app.files.at(job, &newest);
    }
    app.page = Page::Files;
    app.files.search = q.into();
    app.files.compare = None;
    let Some(scope) = app.snap.job(job).map(|v| v.job.scope) else { return };
    let (job, q) = (job.to_string(), q.to_string());
    app.files.found = Some((q.clone(), Load::Busy));
    app.ask("Searching", scope, Request::Find { job, query: q.clone() }, move |app, r| {
        if let Some(f) = app.files.found.as_mut().filter(|f| f.0 == q) {
            f.1 = match r {
                Ok(Response::Found(v)) => Load::Ready(Arc::new(v)),
                Ok(_) => Load::Failed(super::ODD_ANSWER.into()),
                Err(e) => Load::Failed(tell(&e)),
            };
        }
    });
}

/// Reads the chosen restore point in the background.
fn load(app: &mut App) {
    let Some(v) = app.snap.job(&app.files.job) else { return };
    let (scope, job, point) = (v.job.scope, v.job.id.clone(), app.files.point.clone());
    if point.is_empty() || app.files.index.as_ref().is_some_and(|i| i.0 == point) {
        return;
    }
    app.files.index = Some((point.clone(), Load::Busy));
    let req = Request::Manifest { job, point: point.clone() };
    app.background(
        "Opening",
        move || match request::call(scope, &req)? {
            Response::Manifest(m) => Ok(Arc::new(Index::new(m))),
            _ => anyhow::bail!(super::ODD_ANSWER),
        },
        move |app, r: Result<Arc<Index>>| {
            let Some(slot) = app.files.index.as_mut().filter(|i| i.0 == point) else { return };
            slot.1 = match r {
                Ok(ix) => {
                    if app.files.dir.is_empty() || !ix.inside.contains_key(&app.files.dir) {
                        app.files.dir = ix.start();
                    }
                    Load::Ready(ix)
                }
                Err(e) => Load::Failed(tell(&e)),
            };
        },
    );
}

/// Opens the folder a file is in and selects the file.
fn look_at(app: &mut App, path: &str) {
    if app.files.open.as_deref() == Some(path) {
        return;
    }
    app.files.open = Some(path.into());
    let Some(v) = app.snap.job(&app.files.job) else { return };
    let scope = v.job.scope;
    app.files.versions = None;
    if scope == Scope::User {
        load_versions(app, scope, path);
    }
}

/// Finds every version of one file across all restore points.
fn load_versions(app: &mut App, scope: Scope, path: &str) {
    let path = path.to_string();
    app.files.versions = Some((path.clone(), Load::Busy));
    app.ask("", scope, Request::Versions { job: app.files.job.clone(), path: path.clone() }, move |app, r| {
        if let Some(v) = app.files.versions.as_mut().filter(|v| v.0 == path) {
            v.1 = match r {
                Ok(Response::Versions(x)) => Load::Ready(x),
                Ok(_) => Load::Failed(super::ODD_ANSWER.into()),
                Err(e) => Load::Failed(tell(&e)),
            };
        }
    });
}

/// Opens a file from the backup in its usual app, from a read-only copy.
fn preview(app: &mut App, v: &JobView, point: &str, path: &str) {
    let (job, point, path) = (v.job.clone(), point.to_string(), path.to_string());
    app.background("Opening the file", move || request::preview(&job, &point, &path), |app, r| match r {
        Ok(f) => super::open_with_desktop(&f),
        Err(e) => app.err(tell(&e)),
    });
}

/// Opens the restore dialog for some files.
fn ask_restore(app: &mut App, point: &str, paths: Vec<String>, what: String) {
    app.files.restore = Some(Restore { point: point.into(), paths, what, original: true, folder: String::new(), conflict: Conflict::KeepBoth });
}

/// The last part of a path.
fn name_of(p: &str) -> &str {
    p.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or(p)
}
/// When a restore point was made.
pub fn time_of(id: &str) -> Option<DateTime<Local>> {
    point_time(id).and_then(|t| Local.from_local_datetime(&t).earliest())
}
/// A file's date as the list shows it.
fn modified(ns: i64) -> String {
    Local.timestamp_opt(ns.div_euclid(1_000_000_000), 0).single().map(|t| t.format("%-d %b %Y, %H:%M").to_string()).unwrap_or_default()
}

// ------------------------------------------------------------------ page

/// The Files page.
pub fn show(app: &mut App, ui: &mut Ui) {
    let snap = app.snap.clone();
    if snap.jobs.iter().all(|v| v.state.points.is_empty()) {
        if empty(ui, "No files to show yet", "After the first backup you can browse every saved moment here, and take back a file, a folder or everything.", Some("Go to the timeline")) {
            app.go(Page::Timeline);
        }
        return;
    }
    if snap.job(&app.files.job).is_none_or(|v| v.state.points.is_empty() && app.files.point.is_empty()) {
        let v = snap.job(&app.timeline.job).filter(|v| !v.state.points.is_empty()).or_else(|| snap.jobs.iter().find(|v| !v.state.points.is_empty())).unwrap();
        let newest = v.state.points.last().unwrap().id.clone();
        app.files.at(&v.job.id, &newest);
    }
    let v = snap.job(&app.files.job).unwrap();
    if !v.state.points.iter().any(|p| p.id == app.files.point) {
        // cleaned up meanwhile
        app.files.point = v.state.points.last().map(|p| p.id.clone()).unwrap_or_default();
    }
    if v.job.scope == Scope::User {
        load(app);
    }

    toolbar(app, ui, v);
    ui.add_space(2.0);
    if app.files.compare.is_some() {
        return compare_view(app, ui, v);
    }
    if app.files.found.is_none() {
        slider(app, ui, v);
        ui.add_space(4.0);
    }

    let side = app.files.open.is_some();
    let (w, h) = (ui.available_width(), ui.available_height());
    let side_w = if side { 330.0 } else { 0.0 };
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 14.0;
        ui.allocate_ui_with_layout(vec2(w - side_w - if side { 14.0 } else { 0.0 }, h), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if app.files.found.is_some() {
                found_view(app, ui, v);
            } else {
                browser(app, ui, v);
            }
        });
        if side {
            ui.allocate_ui_with_layout(vec2(side_w, h), egui::Layout::top_down(egui::Align::Min), |ui| {
                egui::ScrollArea::vertical().id_salt("side").show(ui, |ui| {
                    side_panel(app, ui, v);
                    ui.add_space(20.0);
                });
            });
        }
    });
}

/// The moment picker, the search box and the path.
fn toolbar(app: &mut App, ui: &mut Ui, v: &JobView) {
    let p = pal(ui);
    let snap = app.snap.clone();
    ui.horizontal(|ui| {
        tile(ui, job_glyph(&v.job), p.hue(&v.job.id), 28.0);
        let mut to = None;
        egui::ComboBox::from_id_salt("files-job").selected_text(txt(v.label(), semi(14.0), p.text)).width(220.0).show_ui(ui, |ui| {
            for x in snap.jobs.iter().filter(|x| !x.state.points.is_empty()) {
                if ui.selectable_label(x.job.id == v.job.id, x.label()).clicked() {
                    to = Some(x.clone());
                }
            }
        });
        if let Some(x) = to.filter(|x| x.job.id != v.job.id) {
            app.files.at(&x.job.id, &x.state.points.last().unwrap().id);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if (app.files.found.is_some() || app.files.compare.is_some()) && button(ui, "Back to browsing", Kind::Normal).clicked() {
                app.files.found = None;
                app.files.compare = None;
                app.files.search.clear();
            }
            let r = field(ui, &mut app.files.search, "Find a file in every backup, deleted ones too", 340.0);
            if std::mem::take(&mut app.files.focus_search) {
                r.request_focus();
            }
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                let q = app.files.search.trim().to_string();
                if q.is_empty() {
                    app.files.found = None;
                } else {
                    search(app, &v.job.id, &q);
                }
            }
        });
    });
}

/// Every restore point side by side; drag through them like scrubbing a video.
fn slider(app: &mut App, ui: &mut Ui, v: &JobView) {
    let p = pal(ui);
    let pts = &v.state.points;
    let cur = app.files.sliding.unwrap_or_else(|| pts.iter().position(|x| x.id == app.files.point).unwrap_or(0));
    group(ui, |ui| {
        ui.horizontal(|ui| {
            let at = pts[cur].created.unwrap_or(app.now);
            let (label, _) = ui.allocate_exact_size(vec2(236.0, 40.0), Sense::hover());
            clipped(ui.painter(), label.left_center() - vec2(0.0, 9.0), &when_cap(at, app.now), semi(16.0), p.text, 230.0);
            let sub = format!("{}, moment {} of {}", human_age(at, app.now), cur + 1, pts.len());
            clipped(ui.painter(), label.left_center() + vec2(0.0, 11.0), &sub, body(12.5), p.sub, 230.0);
            let mut go = None;
            if ui.add_enabled_ui(cur > 0, |ui| button(ui, "Earlier", Kind::Normal)).inner.clicked() {
                go = Some(cur - 1);
            }
            let w = ui.available_width() - 74.0;
            let (r, resp) = ui.allocate_exact_size(vec2(w, 40.0), Sense::click_and_drag());
            let inner = r.shrink2(vec2(10.0, 0.0));
            let step = if pts.len() > 1 { (inner.width() / (pts.len() - 1) as f32).min(26.0) } else { 0.0 };
            let x0 = inner.right() - step * (pts.len() - 1) as f32;
            let hue = p.hue(&v.job.id);
            ui.painter().hline(inner.x_range(), r.center().y, Stroke::new(2.0_f32, p.raised));
            for (i, pt) in pts.iter().enumerate() {
                let c = pos2(x0 + step * i as f32, r.center().y);
                let on = i == cur;
                let w = (step * 0.45).clamp(2.0, 8.0);
                let size = if on { vec2(9.0, 32.0) } else { vec2(w, 16.0) };
                ui.painter().rect_filled(Rect::from_center_size(c, size), CornerRadius::same((size.x / 2.0) as u8), if on { p.accent } else { fade(hue, 0.75) });
                if pt.pinned {
                    ui.painter().circle_filled(c - vec2(0.0, 17.0), 2.5, p.text);
                }
            }
            if let Some(x) = resp.interact_pointer_pos().map(|q| q.x) {
                let i = if step > 0.0 { ((x - x0) / step).round().clamp(0.0, (pts.len() - 1) as f32) as usize } else { 0 };
                if resp.dragged() {
                    app.files.sliding = Some(i);
                } else if resp.clicked() || resp.drag_stopped() {
                    go = Some(i);
                }
            }
            if resp.drag_stopped() && go.is_none() {
                go = app.files.sliding;
            }
            resp.on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
            if ui.add_enabled_ui(cur + 1 < pts.len(), |ui| button(ui, "Later", Kind::Normal)).inner.clicked() {
                go = Some(cur + 1);
            }
            if let Some(i) = go {
                app.files.sliding = None;
                app.files.point = pts[i].id.clone();
            }
        });
    });
}

// Height of one line in the file list.
const ROW: f32 = 36.0;

/// A list row: background, tick box, icon and name. Returns (row clicked, tick clicked).
#[allow(clippy::too_many_arguments)]
fn list_row(ui: &mut Ui, r: Rect, id: &str, kind: &str, name: &str, dim: bool, open: bool, ticked: Option<bool>) -> (egui::Response, bool) {
    let p = pal(ui);
    let resp = ui.interact(r, ui.id().with(("row", id)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name));
    if open || resp.hovered() || resp.has_focus() {
        ui.painter().rect_filled(r, CornerRadius::same(9), if open { p.raised } else { fade(p.raised, 0.5) });
    }
    let mut x = r.left() + 12.0;
    let mut hit = false;
    if let Some(on) = ticked {
        let b = Rect::from_center_size(pos2(x + 9.0, r.center().y), vec2(18.0, 18.0));
        hit = tick(ui, b, ui.id().with(("tick", id)), on).clicked();
        x += 32.0;
    }
    let icon = Rect::from_center_size(pos2(x + 9.0, r.center().y), vec2(18.0, 18.0));
    let (g, col) = match kind {
        "d" => (Glyph::Folder, p.hues[0]),
        "l" => (Glyph::Link, p.faint),
        _ => (Glyph::File, p.sub),
    };
    glyph(ui.painter(), icon, g, if dim { fade(col, 0.6) } else { col });
    (resp, hit)
}

/// The file list. Only the lines on screen are drawn, however big the folder.
fn browser(app: &mut App, ui: &mut Ui, v: &JobView) {
    let p = pal(ui);
    let state = app.files.index.as_ref().filter(|i| i.0 == app.files.point).map(|i| i.1.clone());
    let ix = match state {
        Some(Load::Ready(ix)) => ix,
        Some(Load::Failed(e)) => {
            group(ui, |ui| {
                ui.horizontal(|ui| {
                    level_icon(ui, HealthLevel::Critical, 20.0);
                    strong(ui, "This restore point cannot be opened");
                });
                note(ui, e);
                if button(ui, "Try again", Kind::Normal).clicked() {
                    app.files.index = None;
                    load(app);
                }
            });
            return;
        }
        None if v.job.scope == Scope::System => {
            group(ui, |ui| {
                strong(ui, "This is an administrator backup");
                note(ui, "It can hold files of every user, so opening it asks for your administrator password.");
                if button(ui, "Open it", Kind::Primary).clicked() {
                    load(app);
                }
            });
            return;
        }
        _ => {
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                ui.add(egui::Spinner::new().size(18.0).color(p.accent));
                note(ui, "Opening this moment…");
            });
            return;
        }
    };
    if !ix.inside.contains_key(&app.files.dir) && !ix.entries.iter().any(|e| e.path == app.files.dir) {
        app.files.dir = ix.start(); // this folder did not exist yet
    }

    // where we are
    let mut go: Option<String> = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let many = ix.inside.get("").is_some_and(|v| v.len() > 1);
        let dir = app.files.dir.clone();
        let mut chain = Vec::new();
        let mut at = dir.clone();
        while !at.is_empty() {
            chain.push(at.clone());
            let up = util::parent(&at);
            if up == at || !ix.inside.contains_key(&up) || !ix.below.contains_key(&up) {
                break;
            }
            at = up;
        }
        chain.reverse();
        if many && crumb(ui, "All folders", dir.is_empty()) {
            go = Some(String::new());
        }
        for (i, c) in chain.iter().enumerate() {
            if i > 0 || many {
                ui.label(txt("/", body(14.0), p.faint));
            }
            if crumb(ui, if i == 0 { c } else { name_of(c) }, *c == dir) {
                go = Some(c.clone());
            }
        }
    });

    let foot = 58.0;
    let list_h = ui.available_height() - foot;
    let rows: &[u32] = ix.inside.get(&app.files.dir).map(|v| v.as_slice()).unwrap_or(&[]);
    let mut order: Vec<u32> = rows.to_vec();
    match app.files.sort {
        Sort::Name => {}
        Sort::Size => order.sort_by_key(|i| std::cmp::Reverse(ix.size(&ix.entries[*i as usize]))),
        Sort::Modified => order.sort_by_key(|i| std::cmp::Reverse(ix.entries[*i as usize].mtime)),
    }
    egui::Frame::new().fill(p.surface).corner_radius(CornerRadius::same(RADIUS)).inner_margin(6).show(ui, |ui| {
        ui.set_height(list_h - 12.0);
        ui.set_width(ui.available_width());
        // column titles sort
        let (h, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
        let (sx, mx) = (h.right() - 190.0, h.right() - 12.0);
        for (s, name, at, al) in [(Sort::Name, "Name", h.left() + 44.0, Align2::LEFT_CENTER), (Sort::Size, "Size", sx, Align2::RIGHT_CENTER), (Sort::Modified, "Modified", mx, Align2::RIGHT_CENTER)] {
            let on = app.files.sort == s;
            let g = ui.painter().layout_no_wrap(name.into(), if on { semi(12.5) } else { body(12.5) }, if on { p.text } else { p.sub });
            let r = al.anchor_size(pos2(at, h.center().y), g.size());
            ui.painter().galley(r.min, g, p.text);
            let resp = ui.interact(r.expand2(vec2(8.0, 6.0)), ui.id().with(("sort", name)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("Sort by {name}")));
            if resp.clicked() {
                app.files.sort = s;
            }
        }
        if order.is_empty() {
            ui.add_space(30.0);
            ui.vertical_centered(|ui| note(ui, "This folder was empty"));
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, ROW, order.len(), |ui, range| {
            for i in range {
                let e = &ix.entries[order[i] as usize];
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
                let inherited = app.files.ticked.keys().any(|t| e.path.starts_with(t.as_str()) && e.path.as_bytes().get(t.len()) == Some(&b'/'));
                let on = inherited || app.files.ticked.contains_key(&e.path);
                let name = if app.files.dir.is_empty() { e.path.as_str() } else { name_of(&e.path) };
                let (resp, tick) = list_row(ui, r, &e.path, &e.kind, name, false, app.files.open.as_deref() == Some(&e.path), Some(on));
                let size = ix.size(e);
                if tick && !inherited && app.files.ticked.remove(&e.path).is_none() {
                    let under = format!("{}/", e.path);
                    app.files.ticked.retain(|k, _| !k.starts_with(&under));
                    app.files.ticked.insert(e.path.clone(), size);
                }
                clipped(ui.painter(), pos2(r.left() + 72.0, r.center().y), name, body(14.0), p.text, sx - r.left() - 160.0);
                if e.kind != "l" {
                    text_at(ui.painter(), pos2(sx, r.center().y), Align2::RIGHT_CENTER, human_bytes(size), body(13.0), p.sub);
                }
                text_at(ui.painter(), pos2(mx, r.center().y), Align2::RIGHT_CENTER, modified(e.mtime), body(13.0), p.sub);
                if resp.clicked() && !tick {
                    if e.kind == "d" {
                        go = Some(e.path.clone());
                    } else {
                        look_at(app, &e.path);
                    }
                }
            }
        });
    });
    if let Some(d) = go {
        app.files.dir = d;
        app.files.open = None;
    }

    ui.horizontal(|ui| {
        ui.set_min_height(foot - 12.0);
        let n = app.files.ticked.len();
        let bytes: i64 = app.files.ticked.values().sum();
        let point = app.files.point.clone();
        if n == 0 {
            note(ui, "Tick what you want back, or click a file to see its history.");
        } else {
            ui.label(txt(format!("{} selected, {}", plural(n as i64, "item"), human_bytes(bytes)), semi(14.0), p.text));
            if button(ui, "Clear", Kind::Quiet).clicked() {
                app.files.ticked.clear();
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if n > 0 {
                if button(ui, "Restore selected", Kind::Primary).clicked() {
                    let what = format!("{}, {}", plural(n as i64, "item"), human_bytes(bytes));
                    ask_restore(app, &point, app.files.ticked.keys().cloned().collect(), what);
                }
            } else if button(ui, "Restore everything", Kind::Normal).clicked() {
                ask_restore(app, &point, vec![], "Everything in this backup".into());
            }
        });
    });
}

/// One part of the path above the list; click to go there.
fn crumb(ui: &mut Ui, s: &str, here: bool) -> bool {
    let p = pal(ui);
    let t = txt(s, if here { semi(14.0) } else { body(14.0) }, if here { p.text } else { p.sub });
    ui.add(egui::Label::new(t).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !here
}

/// The details of the selected file and its other versions.
fn side_panel(app: &mut App, ui: &mut Ui, v: &JobView) {
    let p = pal(ui);
    let Some(path) = app.files.open.clone() else { return };
    let admin = v.job.scope == Scope::System;
    group(ui, |ui| {
        ui.horizontal(|ui| {
            ui.add(egui::Label::new(txt(name_of(&path), semi(16.0), p.text)).truncate());
        });
        ui.add(egui::Label::new(txt(util::parent(&path), body(12.5), p.sub)).wrap());
        ui.add_space(6.0);
        strong(ui, "Versions");
        let state = app.files.versions.as_ref().filter(|x| x.0 == path).map(|x| x.1.clone());
        match state {
            None => {
                note(ui, "Reading the history of an administrator backup asks for your password.");
                if button(ui, "Show versions", Kind::Normal).clicked() {
                    load_versions(app, v.job.scope, &path);
                }
            }
            Some(Load::Busy) => {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(16.0).color(p.accent));
                    note(ui, "Looking through every backup…");
                });
            }
            Some(Load::Failed(e)) => drop(note(ui, e)),
            Some(Load::Ready(list)) => {
                if list.is_empty() {
                    note(ui, "No backup holds this file any more.");
                }
                for (i, x) in list.iter().enumerate() {
                    if i > 0 {
                        hairline(ui);
                    }
                    let here = x.since.as_str() <= app.files.point.as_str() && app.files.point.as_str() <= x.point.as_str();
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.label(txt(modified(x.mtime), semi(13.5), if here { p.accent } else { p.text }));
                            let in_ = if x.then_deleted { format!("{}, deleted after {}", human_bytes(x.size), time_of(&x.point).map(|t| t.format("%-d %b").to_string()).unwrap_or_default()) } else { format!("{}, in {}", human_bytes(x.size), plural(x.points as i64, "backup")) };
                            ui.label(txt(in_, body(12.5), p.sub));
                            if here {
                                ui.label(txt("The one you are looking at", body(12.5), p.sub));
                            }
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if button(ui, "Restore", Kind::Quiet).clicked() {
                                ask_restore(app, &x.point, vec![path.clone()], format!("{}, {}", name_of(&path), human_bytes(x.size)));
                            }
                            if !admin && button(ui, "Open", Kind::Quiet).on_hover_text("Opens a read-only copy").clicked() {
                                preview(app, v, &x.point, &path);
                            }
                        });
                    });
                }
            }
        }
        ui.add_space(4.0);
        if button(ui, "Close", Kind::Normal).clicked() {
            app.files.open = None;
        }
    });
}

/// Search results.
fn found_view(app: &mut App, ui: &mut Ui, v: &JobView) {
    let p = pal(ui);
    let Some((q, state)) = app.files.found.clone() else { return };
    let list = match state {
        Load::Busy => {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(18.0).color(p.accent));
                note(ui, format!("Looking for \"{q}\" in {}…", plural(v.state.points.len() as i64, "backup")));
            });
            return;
        }
        Load::Failed(e) => return drop(note(ui, e)),
        Load::Ready(l) => l,
    };
    let gone = list.iter().filter(|f| !f.in_latest).count();
    let mut title = if list.is_empty() { format!("Nothing called \"{q}\" in any backup") } else { format!("{} for \"{q}\"", plural(list.len() as i64, "result")) };
    if gone > 0 {
        title += &format!(", {gone} no longer on this PC");
    }
    heading(ui, title);
    egui::Frame::new().fill(p.surface).corner_radius(CornerRadius::same(RADIUS)).inner_margin(6).show(ui, |ui| {
        ui.set_height(ui.available_height() - 26.0);
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, 48.0, list.len(), |ui, range| {
            for f in &list[range] {
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
                let (resp, _) = list_row(ui, r, &f.path, &f.kind, name_of(&f.path), !f.in_latest, app.files.open.as_deref() == Some(&f.path), None);
                clipped(ui.painter(), pos2(r.left() + 44.0, r.center().y - 9.0), name_of(&f.path), body(14.0), p.text, r.width() - 250.0);
                clipped(ui.painter(), pos2(r.left() + 44.0, r.center().y + 10.0), &util::parent(&f.path), body(12.5), p.sub, r.width() - 250.0);
                let right = r.right() - 12.0;
                let (a, c) = if f.in_latest {
                    (if f.kind == "d" { "Folder".into() } else { human_bytes(f.size) }, p.sub)
                } else {
                    (format!("Deleted, last seen {}", time_of(&f.point).map(|t| t.format("%-d %b").to_string()).unwrap_or_default()), p.warn)
                };
                text_at(ui.painter(), pos2(right, r.center().y), Align2::RIGHT_CENTER, a, body(13.0), c);
                if resp.clicked() {
                    if f.kind == "d" {
                        app.files.point = f.point.clone();
                        app.files.dir = f.path.clone();
                        app.files.found = None;
                        app.files.search.clear();
                        load(app);
                    } else {
                        look_at(app, &f.path);
                    }
                }
            }
        });
    });
}

/// What changed between two moments.
fn compare_view(app: &mut App, ui: &mut Ui, v: &JobView) {
    let p = pal(ui);
    let now = app.now;
    let Some(c) = &mut app.files.compare else { return };
    let name = |id: &str| v.state.points.iter().find(|x| x.id == id).and_then(|x| x.created).or_else(|| time_of(id)).map(|t| lifeboat_core::snapshot::when(t, now)).unwrap_or_default();
    heading(ui, format!("What changed between {} and {}", name(&c.old), name(&c.new)));
    let d = match &c.diff {
        Load::Busy => {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(18.0).color(p.accent));
                note(ui, "Comparing…");
            });
            return;
        }
        Load::Failed(e) => return drop(note(ui, e)),
        Load::Ready(d) => d.clone(),
    };
    let names = [format!("All {}", d.added + d.changed + d.removed), format!("New {}", d.added), format!("Changed {}", d.changed), format!("Deleted {}", d.removed)];
    let items: Vec<(Option<ChangeKind>, &str)> = [None, Some(ChangeKind::Added), Some(ChangeKind::Changed), Some(ChangeKind::Removed)].into_iter().zip(names.iter().map(|s| s.as_str())).collect();
    segments(ui, &mut c.only, &items);
    let only = c.only;
    let rows: Vec<&Change> = d.changes.iter().filter(|x| only.is_none_or(|k| k == x.kind)).collect();
    if d.changes.len() < d.added + d.changed + d.removed {
        note(ui, format!("Showing the {} largest changes.", d.changes.len()));
    }
    let mut look = None;
    egui::Frame::new().fill(p.surface).corner_radius(CornerRadius::same(RADIUS)).inner_margin(6).show(ui, |ui| {
        ui.set_height(ui.available_height() - 26.0);
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        if rows.is_empty() {
            ui.add_space(30.0);
            ui.vertical_centered(|ui| note(ui, "Nothing here"));
        }
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, ROW, rows.len(), |ui, range| {
            for x in &rows[range] {
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(r, CornerRadius::same(9), fade(p.raised, 0.5));
                }
                let (word, col, size) = match x.kind {
                    ChangeKind::Added => ("New", p.accent, format!("+{}", human_bytes(x.size))),
                    ChangeKind::Changed => ("Changed", p.hues[0], format!("{} to {}", human_bytes(x.old_size), human_bytes(x.size))),
                    ChangeKind::Removed => ("Deleted", p.bad, format!("-{}", human_bytes(x.old_size.max(x.size)))),
                };
                let tag = Rect::from_min_size(pos2(r.left() + 10.0, r.center().y - 11.0), vec2(70.0, 22.0));
                ui.painter().rect_filled(tag, CornerRadius::same(7), fade(col, 0.18));
                text_at(ui.painter(), tag.center(), Align2::CENTER_CENTER, word, semi(12.0), col);
                clipped(ui.painter(), pos2(tag.right() + 12.0, r.center().y), &x.path, body(13.5), p.text, r.width() - 280.0);
                text_at(ui.painter(), pos2(r.right() - 12.0, r.center().y), Align2::RIGHT_CENTER, size, body(13.0), p.sub);
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    look = Some(x.path.clone());
                }
            }
        });
    });
    if let Some(path) = look {
        app.files.compare = None;
        app.files.dir = util::parent(&path);
        look_at(app, &path);
        load(app);
    }
}

// ------------------------------------------------------------------ restore

/// The restore dialog.
pub fn dialogs(app: &mut App, ctx: &egui::Context) {
    let Some(mut d) = app.files.restore.take() else { return };
    let snap = app.snap.clone();
    let Some(v) = snap.job(&app.files.job) else { return };
    let mut keep = true;
    let outside = modal(ctx, "restore", 500.0, |ui| {
        let p = pal(ui);
        ui.label(txt("Restore", display(20.0), p.text));
        let at = time_of(&d.point).map(|t| lifeboat_core::snapshot::when(t, app.now)).unwrap_or_default();
        note(ui, format!("{}, from {at}", d.what));
        ui.add_space(8.0);
        strong(ui, "Where to?");
        segments(ui, &mut d.original, &[(true, "Where it was"), (false, "Another folder")]);
        if !d.original {
            ui.horizontal(|ui| {
                field(ui, &mut d.folder, "/home/you/Restored", 380.0);
                if button(ui, "Choose", Kind::Normal).clicked() {
                    app.pick_folder(&d.folder, |app, f| {
                        if let Some(r) = &mut app.files.restore {
                            r.folder = f;
                        }
                    });
                }
            });
        }
        ui.add_space(6.0);
        strong(ui, "If a file is already there");
        segments(ui, &mut d.conflict, &[(Conflict::KeepBoth, "Keep both"), (Conflict::Skip, "Leave it alone"), (Conflict::Overwrite, "Replace it")]);
        note(
            ui,
            match d.conflict {
                Conflict::KeepBoth => "The restored file gets the date in its name. Nothing is lost.",
                Conflict::Skip => "Only missing files come back.",
                Conflict::Overwrite => "The file on this PC is replaced by the one from the backup. This cannot be undone.",
            },
        );
        ui.add_space(12.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let ready = d.original || lifeboat_engine::sys::is_absolute(&d.folder);
            let danger = d.conflict == Conflict::Overwrite;
            let go = ui.add_enabled_ui(ready, |ui| button(ui, if danger { "Restore and replace" } else { "Restore" }, if danger { Kind::Danger } else { Kind::Primary })).inner;
            if go.clicked() {
                let to = (!d.original).then(|| d.folder.clone());
                app.start(v, Task::Restore { point: d.point.clone(), paths: d.paths.clone(), to, conflict: d.conflict });
                app.files.ticked.clear();
                keep = false;
            }
            if button(ui, "Cancel", Kind::Normal).clicked() {
                keep = false;
            }
        });
    });
    if outside || ctx.input(|i| i.key_pressed(Key::Escape)) {
        keep = false;
    }
    if keep {
        app.files.restore = Some(d);
    }
}

/// For the screenshot tour: opens the restore dialog.
pub fn shot_restore(app: &mut App) {
    let point = app.files.point.clone();
    ask_restore(app, &point, vec!["/x".into()], "3 items, 12.4 MB".into());
}
/// For the screenshot tour: selects the first file.
pub fn shot_pick_first_file(app: &mut App) {
    let Some((_, Load::Ready(ix))) = app.files.index.clone() else { return };
    let Some(e) = ix.inside.get(&app.files.dir).and_then(|v| v.iter().map(|i| &ix.entries[*i as usize]).find(|e| e.kind == "f")).cloned() else { return };
    app.files.ticked.insert(e.path.clone(), e.size);
    look_at(app, &e.path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_finds_tops_and_adds_up_folders() {
        let e = |p: &str, k: &str, s| Entry { path: p.into(), kind: k.into(), size: s, ..Default::default() };
        let m = Manifest {
            entries: vec![e("/home/a", "d", 0), e("/home/a/z.txt", "f", 5), e("/home/a/Sub", "d", 0), e("/home/a/Sub/x", "f", 7), e("/etc/hosts", "f", 1)],
            ..Default::default()
        };
        let ix = Index::new(m);
        let names = |d: &str| ix.inside[d].iter().map(|i| ix.entries[*i as usize].path.as_str()).collect::<Vec<_>>();
        assert_eq!(names(""), ["/home/a", "/etc/hosts"]);
        assert_eq!(names("/home/a"), ["/home/a/Sub", "/home/a/z.txt"]);
        assert_eq!((ix.below["/home/a"], ix.below["/home/a/Sub"]), (12, 7));
        assert_eq!(ix.start(), "");
    }
}
