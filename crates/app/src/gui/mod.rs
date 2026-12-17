//! The window. It never runs a backup or reads a config file while drawing: the
//! `Watcher` hands it finished snapshots, `launch` starts work as separate processes
//! (so closing the window interrupts nothing), and everything slow goes through
//! `App::background`, whose result comes back as a closure on the next frame.

mod activity;
mod files;
mod job_editor;
mod jobs;
mod menu;
mod palette;
mod places;
mod settings;
mod shots;
pub mod theme;
mod timeline;

use lifeboat_engine::errors::tell;
use crate::instance;
use anyhow::{anyhow, Result};
use chrono::{DateTime, Local};
use eframe::egui::{self, pos2, vec2, Align2, Color32, CornerRadius, Key, Margin, Modifiers, Order, Sense, Stroke, Ui};
use lifeboat_core::edit::{self, Edit};
use lifeboat_core::launch::{self, Task};
use lifeboat_core::request::{self, Request, Response};
use lifeboat_core::snapshot::{JobView, Snapshot, Watcher};
use lifeboat_engine::health::HealthLevel;
use lifeboat_engine::model::*;
use lifeboat_engine::store::{self, Paths, Session};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use theme::*;

/// Opens the window, or brings the one that is already open to the front.
pub fn run() -> Result<i32> {
    let (lock, listener) = match instance::claim()? {
        instance::Instance::Activated => {
            eprintln!("Lifeboat is already open: brought its window to the front");
            return Ok(0);
        }
        instance::Instance::Primary { lock, listener } => (lock, listener),
    };
    let activate = Arc::new(AtomicBool::new(false));
    let act = activate.clone();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Lifeboat")
            .with_app_id("backupmgr-app")
            // Linux desktops take the icon from the launcher; Windows wants it from the window
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../../../../dist/icons/lifeboat.png")).unwrap_or_default())
            .with_inner_size(shots::size().unwrap_or([1240.0, 820.0]))
            .with_min_inner_size([960.0, 640.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Lifeboat",
        options,
        Box::new(move |cc| {
            theme::install(&cc.egui_ctx);
            let (ctx, a2) = (cc.egui_ctx.clone(), act.clone());
            instance::serve(listener, move || {
                a2.store(true, Ordering::SeqCst);
                ctx.request_repaint();
                // Wayland does not let a window take focus by itself; ask KWin
                #[cfg(unix)]
                {
                    let pid = std::process::id();
                    std::thread::spawn(move || instance::kwin_raise(pid));
                }
            });
            Ok(Box::new(App::new(&cc.egui_ctx, act)))
        }),
    )
    .map_err(|e| anyhow!("cannot open the window: {e}"))?;
    request::clear_previews();
    drop(lock);
    Ok(0)
}

/// The pages of the side menu.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Timeline,
    Jobs,
    Files,
    Activity,
    Places,
    Settings,
}

/// The two halves of Lifeboat do not speak the same version.
const ODD_ANSWER: &str = "Lifeboat gave an answer this window does not understand. Close and open it again";

// Pages in menu order, with the shortcut that opens each (Ctrl 1 to 6).
const PAGES: [(Page, &str); 6] =
    [(Page::Timeline, "Timeline"), (Page::Jobs, "Jobs"), (Page::Files, "Files"), (Page::Activity, "Activity"), (Page::Places, "Places"), (Page::Settings, "Settings")];

type Then = Box<dyn FnOnce(&mut App) + Send>;

/// A short message in the corner that goes away by itself.
struct Toast {
    text: String,
    bad: bool,
    at: Instant,
}

/// A question that must be answered before something is lost.
pub struct Confirm {
    title: String,
    text: String,
    button: String,
    action: Then,
}

/// The window's state. What it shows comes from the latest snapshot; everything it
/// does is handed to a background thread or a separate Lifeboat process.
pub struct App {
    watcher: Watcher,
    pub snap: Arc<Snapshot>,
    pub now: DateTime<Local>,
    pub page: Page,
    ctx: egui::Context,
    tx: mpsc::Sender<Then>,
    rx: mpsc::Receiver<Then>,
    activate: Arc<AtomicBool>,
    toasts: Vec<Toast>,
    confirm: Option<Confirm>,
    /// What slow work is under way, shown at the foot of the menu.
    working: Vec<(u64, String)>,
    work_id: u64,
    pub timeline: timeline::State,
    pub jobs: jobs::State,
    pub files: files::State,
    pub activity: activity::State,
    pub places: places::State,
    pub editor: Option<job_editor::Editor>,
    palette: Option<palette::State>,
    shots: Option<shots::Shots>,
    /// Set by the screenshot walk only.
    force_light: bool,
}

impl App {
    /// Sets up the window, the theme and the background loader.
    fn new(ctx: &egui::Context, activate: Arc<AtomicBool>) -> App {
        let (tx, rx) = mpsc::channel();
        let c = ctx.clone();
        let watcher = Watcher::start(move || c.request_repaint());
        App {
            snap: watcher.latest(),
            watcher,
            now: Local::now(),
            page: Page::Timeline,
            ctx: ctx.clone(),
            tx,
            rx,
            activate,
            toasts: vec![],
            confirm: None,
            working: vec![],
            work_id: 0,
            timeline: Default::default(),
            jobs: Default::default(),
            files: Default::default(),
            activity: Default::default(),
            places: Default::default(),
            editor: None,
            palette: None,
            shots: shots::Shots::from_env(),
            force_light: false,
        }
    }

    // -------------------------------------------------------------- doing things

    /// Runs `work` on a thread, then `then` with its result on the window's thread.
    pub fn background<T: Send + 'static>(&mut self, label: &str, work: impl FnOnce() -> T + Send + 'static, then: impl FnOnce(&mut App, T) + Send + 'static) {
        self.work_id += 1;
        let id = self.work_id;
        if !label.is_empty() {
            self.working.push((id, label.to_string()));
        }
        let (tx, ctx, what) = (self.tx.clone(), self.ctx.clone(), label.to_string());
        std::thread::spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
            let _ = tx.send(Box::new(move |app: &mut App| {
                app.working.retain(|w| w.0 != id);
                match r {
                    Ok(r) => then(app, r),
                    Err(e) => {
                        let why = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                        app.err(format!("This is a bug in Lifeboat: {} was cut short ({why}). Look at the job before you rely on it", if what.is_empty() { "a background step" } else { &what }));
                        app.refresh();
                    }
                }
            }));
            ctx.request_repaint();
        });
    }

    /// Starts a task in its own process.
    pub fn start(&mut self, v: &JobView, task: Task) {
        self.start_as(v, task, true);
    }

    /// Starts a task, with or without a message saying so (backing up everything says it once).
    fn start_as(&mut self, v: &JobView, task: Task, loud: bool) {
        let said = match &task {
            Task::Backup { .. } => "Backup started",
            Task::Verify { .. } => "Check started",
            Task::Rehearse { .. } => "Rehearsal started",
            Task::Copy => "Copy started",
            Task::Restore { .. } => "Restore started. Follow it in Activity",
        };
        let (scope, id, name) = (v.job.scope, v.job.id.clone(), v.job.name.clone());
        let w = self.watcher_poke();
        self.background(
            "Starting",
            move || {
                let r = launch::start(scope, &id, &task);
                w();
                r
            },
            move |app, r| match r {
                Ok(()) if loud => app.ok(format!("{said}: {name}")),
                Ok(()) => {}
                Err(e) => app.err(format!("{name}: {}", tell(&e))),
            },
        );
    }

    /// Something a background thread can call to make the window look again at once.
    fn watcher_poke(&self) -> impl Fn() + Send + 'static {
        let p = self.watcher.poker();
        move || {
            let _ = p.send(());
        }
    }

    /// Rebuilds the snapshot now instead of at the next change.
    pub fn refresh(&self) {
        self.watcher.refresh();
    }

    /// Backs up every switched-on job that is not running already.
    pub fn back_up_all(&mut self) {
        let snap = self.snap.clone();
        let mut n = 0;
        for v in snap.jobs.iter().filter(|v| v.job.enabled && v.running.is_none()) {
            self.start_as(v, Task::Backup { full: false }, false);
            n += 1;
        }
        self.ok(format!("{} started", plural(n, "backup")));
    }

    /// Writes a change, then runs `then` if it worked.
    pub fn edit(&mut self, e: Edit, then: impl FnOnce(&mut App) + Send + 'static) {
        let w = self.watcher_poke();
        self.background(
            "Saving",
            move || {
                let r = edit::apply(e);
                w();
                r
            },
            |app, r| match r {
                Ok(said) => {
                    if !said.is_empty() {
                        app.ok(said);
                    }
                    then(app);
                }
                Err(e) => app.err(tell(&e)),
            },
        );
    }

    /// Asks something that has to read a repository.
    pub fn ask(&mut self, label: &str, scope: Scope, req: Request, then: impl FnOnce(&mut App, Result<Response>) + Send + 'static) {
        self.background(label, move || request::call(scope, &req), then);
    }

    /// The same, for requests that only answer "done".
    pub fn tell(&mut self, label: &str, scope: Scope, req: Request, said: &'static str) {
        self.ask(label, scope, req, move |app, r| {
            app.refresh();
            match r {
                Ok(_) => app.ok(said),
                Err(e) => app.err(tell(&e)),
            }
        });
    }

    /// Asks a run to stop. It stops at the next safe point and keeps the backups as they were.
    pub fn stop(&mut self, s: &Session) {
        match store::request_cancel(&Paths::for_scope(s.scope), &s.id) {
            Ok(()) => {
                // the stop file alone is enough; on Linux a signal makes it quicker
                if s.scope == Scope::User && s.pid != 0 && !s.is_stale() {
                    lifeboat_engine::sys::ask_to_stop(s.pid);
                }
                self.ok("Stopping. What is already copied is kept for the next run");
            }
            Err(e) => self.err(format!("It cannot be stopped: {}", tell(&e))),
        }
    }

    /// Changes an app-wide setting and saves it.
    pub fn save_settings(&mut self, f: impl FnOnce(&mut Settings)) {
        let mut s = self.snap.settings.clone();
        f(&mut s);
        // show it at once; the watcher confirms it from disk
        Arc::make_mut(&mut self.snap).settings = s.clone();
        self.edit(Edit::Settings(s), |_| {});
    }

    /// Asks the desktop for a folder, without blocking the window while the dialog is open.
    pub fn pick_folder(&mut self, start: &str, then: impl FnOnce(&mut App, String) + Send + 'static) {
        let start = start.to_string();
        self.background("", move || pick_folder(&start), |app, r| {
            if let Some(p) = r {
                then(app, p);
            }
        });
    }

    /// Shows a message that something worked.
    pub fn ok(&mut self, t: impl Into<String>) {
        self.toasts.push(Toast { text: t.into(), bad: false, at: Instant::now() });
    }
    /// Shows a message that something failed. It stays longer than good news.
    pub fn err(&mut self, t: impl Into<String>) {
        self.toasts.push(Toast { text: t.into(), bad: true, at: Instant::now() });
    }

    /// Asks before doing something that cannot be undone.
    pub fn confirm(&mut self, title: impl Into<String>, text: impl Into<String>, button: &str, action: impl FnOnce(&mut App) + Send + 'static) {
        self.confirm = Some(Confirm { title: title.into(), text: text.into(), button: button.into(), action: Box::new(action) });
    }

    /// Opens a page.
    pub fn go(&mut self, p: Page) {
        if self.editor.as_ref().is_some_and(|e| e.changed()) {
            self.confirm("Leave without saving?", "The changes to this job are lost.", "Discard changes", move |app| {
                app.editor = None;
                app.page = p;
            });
            return;
        }
        self.editor = None;
        self.page = p;
    }

    // -------------------------------------------------------------- the shell

    /// Keyboard shortcuts that work on every page.
    fn keys(&mut self, ctx: &egui::Context) {
        if self.confirm.is_some() {
            return;
        }
        for (i, k) in [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6].into_iter().enumerate() {
            if ctx.input_mut(|s| s.consume_key(Modifiers::COMMAND, k)) {
                self.go(PAGES[i].0);
            }
        }
        if ctx.input_mut(|s| s.consume_key(Modifiers::COMMAND, Key::K)) {
            self.palette = if self.palette.is_some() { None } else { Some(Default::default()) };
        }
        if ctx.input_mut(|s| s.consume_key(Modifiers::COMMAND, Key::N)) && self.editor.is_none() {
            self.editor = Some(job_editor::Editor::new(&self.snap));
        }
        if ctx.input_mut(|s| s.consume_key(Modifiers::COMMAND, Key::F)) && self.editor.is_none() {
            self.page = Page::Files;
            self.files.focus_search = true;
        }
    }

    /// Draws the messages in the corner.
    fn draw_toasts(&mut self, ctx: &egui::Context) {
        let p = palette(ctx.style().visuals.dark_mode);
        self.toasts.retain(|t| t.at.elapsed() < Duration::from_secs(if t.bad { 14 } else { 4 }));
        if self.toasts.is_empty() {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(500));
        let mut close = None;
        egui::Area::new("toasts".into()).order(Order::Tooltip).anchor(Align2::CENTER_BOTTOM, vec2(0.0, -22.0)).show(ctx, |ui| {
            for (i, t) in self.toasts.iter().enumerate().rev().take(3) {
                let f = egui::Frame::new()
                    .fill(if ctx.style().visuals.dark_mode { p.lifted } else { p.surface })
                    .stroke(Stroke::new(1.0_f32, if t.bad { fade(p.bad, 0.7) } else { p.line }))
                    .corner_radius(CornerRadius::same(14))
                    .shadow(ctx.style().visuals.popup_shadow)
                    .inner_margin(Margin::symmetric(16, 10));
                let resp = f
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            level_icon(ui, if t.bad { HealthLevel::Critical } else { HealthLevel::Ok }, 18.0);
                            let g = ui.painter().layout(t.text.clone(), body(14.0), p.text, 520.0);
                            ui.add(egui::Label::new(g));
                        });
                    })
                    .response;
                if resp.interact(Sense::click()).on_hover_text("Click to dismiss").clicked() {
                    close = Some(i);
                }
            }
        });
        if let Some(i) = close {
            self.toasts.remove(i);
        }
    }

    /// Draws the "are you sure" dialog.
    fn draw_confirm(&mut self, ctx: &egui::Context) {
        let Some(c) = &self.confirm else { return };
        let mut answer = None;
        modal(ctx, "confirm", 430.0, |ui| {
            let p = pal(ui);
            ui.label(txt(&c.title, semi(17.0), p.text));
            note(ui, &c.text);
            ui.add_space(8.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if button(ui, &c.button, Kind::Danger).clicked() {
                    answer = Some(true);
                }
                if button(ui, "Cancel", Kind::Normal).clicked() {
                    answer = Some(false);
                }
            });
        });
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            answer = Some(false);
        }
        if let Some(yes) = answer {
            let c = self.confirm.take().unwrap();
            if yes {
                (c.action)(self);
            }
        }
    }
}

/// A dialog over a dimmed window. Returns true when the dimmed part was clicked.
pub fn modal(ctx: &egui::Context, id: &str, width: f32, add: impl FnOnce(&mut Ui)) -> bool {
    let dark = ctx.style().visuals.dark_mode;
    let screen = ctx.screen_rect();
    let mut outside = false;
    egui::Area::new(egui::Id::new(id).with("veil")).order(Order::Middle).fixed_pos(pos2(0.0, 0.0)).show(ctx, |ui| {
        let r = ui.allocate_rect(screen, Sense::click());
        ui.painter().rect_filled(screen, 0, Color32::from_black_alpha(if dark { 150 } else { 90 }));
        outside = r.clicked();
    });
    egui::Window::new(id)
        .id(egui::Id::new(id))
        .title_bar(false)
        .resizable(false)
        .collapsible(false)
        .order(Order::Foreground)
        .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
        .fixed_size(vec2(width, 0.0))
        .show(ctx, |ui| {
            ui.set_width(width);
            add(ui);
        });
    outside
}

impl eframe::App for App {
    /// Lets the screenshot tour type and click (only when it is switched on).
    fn raw_input_hook(&mut self, _: &egui::Context, raw: &mut egui::RawInput) {
        self.shots_input(raw);
    }

    /// Draws one frame.
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let t = Instant::now();
        self.frame(ctx);
        self.shots_time(t.elapsed());
    }
}

impl App {
    /// Everything drawn in one frame: menu, action bar, the current page, then dialogs on top.
    fn frame(&mut self, ctx: &egui::Context) {
        if self.activate.swap(false, Ordering::SeqCst) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
        }
        self.now = Local::now();
        let before = self.snap.clone();
        self.snap = self.watcher.latest();
        if !Arc::ptr_eq(&before, &self.snap) {
            activity::snapshot_changed(self);
        }
        while let Ok(f) = self.rx.try_recv() {
            f(self);
        }
        // the desktop does not always say which theme it uses; Lifeboat is dark unless told
        ctx.set_theme(match self.snap.settings.appearance {
            _ if self.force_light => egui::ThemePreference::Light,
            Appearance::Light => egui::ThemePreference::Light,
            Appearance::Dark => egui::ThemePreference::Dark,
            Appearance::System => ctx.system_theme().map(Into::into).unwrap_or(egui::ThemePreference::Dark),
        });
        self.shots_step(ctx);
        self.keys(ctx);

        let p = palette(ctx.style().visuals.dark_mode);
        let bare = egui::Frame::new().fill(p.bg);
        menu::side(self, ctx);
        if self.editor.is_some() {
            egui::TopBottomPanel::bottom("editor-foot").show_separator_line(false).frame(egui::Frame::new().fill(p.surface).inner_margin(Margin::symmetric(24, 12))).show(ctx, |ui| job_editor::footer(self, ui));
        }
        egui::CentralPanel::default().frame(bare.inner_margin(Margin { left: 24, right: 24, top: 16, bottom: 0 })).show(ctx, |ui| {
            if !self.snap.error.is_empty() {
                group(ui, |ui| {
                    ui.horizontal(|ui| {
                        level_icon(ui, HealthLevel::Critical, 20.0);
                        note(ui, format!("The settings file cannot be read, so nothing is being backed up: {}", self.snap.error));
                    });
                });
            }
            if self.editor.is_some() {
                return job_editor::show(self, ui);
            }
            if matches!(self.page, Page::Timeline | Page::Jobs) {
                if !timeline::choose_job(self, ui) {
                    return;
                }
                menu::actions(self, ui);
                ui.add_space(6.0);
            }
            match self.page {
                Page::Timeline => timeline::show(self, ui),
                Page::Jobs => jobs::show(self, ui),
                Page::Files => files::show(self, ui),
                Page::Activity => activity::show(self, ui),
                Page::Places => places::show(self, ui),
                Page::Settings => settings::show(self, ui),
            }
        });
        places::dialogs(self, ctx);
        files::dialogs(self, ctx);
        palette::show(self, ctx);
        self.draw_confirm(ctx);
        self.draw_toasts(ctx);
        // clocks and ages move on even when nothing else does
        ctx.request_repaint_after(Duration::from_secs(if self.snap.running().next().is_some() { 1 } else { 20 }));
    }
}

/// The system's own folder picker: the Windows one through PowerShell.
#[cfg(windows)]
fn pick_folder(start: &str) -> Option<String> {
    use std::os::windows::process::CommandExt;
    let start = if start.is_empty() { lifeboat_engine::sys::home_dir().to_string_lossy().into_owned() } else { start.to_string() };
    // the path goes in through an environment variable, so no quoting can go wrong
    let script = "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.FolderBrowserDialog; \
                  $d.SelectedPath = $env:LIFEBOAT_START.Replace('/', '\\'); if ($d.ShowDialog() -eq 'OK') { $d.SelectedPath }";
    let out = Command::new("powershell")
        .args(["-NoProfile", "-STA", "-Command", script])
        .env("LIFEBOAT_START", &start)
        .creation_flags(0x0800_0000) // no console window
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().replace('\\', "/");
    (out.status.success() && !s.is_empty()).then_some(s)
}

/// The desktop's own folder picker: the KDE dialog, else zenity (GNOME and others).
#[cfg(not(windows))]
fn pick_folder(start: &str) -> Option<String> {
    let start = if start.is_empty() { lifeboat_engine::sys::home_dir().to_string_lossy().into_owned() } else { start.to_string() };
    for (cmd, args) in [
        ("kdialog", vec!["--getexistingdirectory".to_string(), start.clone(), "--title".into(), "Choose a folder".into()]),
        ("zenity", vec!["--file-selection".into(), "--directory".into(), format!("--filename={start}/")]),
    ] {
        if let Ok(out) = Command::new(cmd).args(&args).output() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return (out.status.success() && !s.is_empty()).then_some(s);
        }
    }
    None
}

/// Opens a file or folder with whatever the desktop uses for it.
pub fn open_with_desktop(path: &std::path::Path) {
    let opener = if cfg!(windows) { "explorer" } else { "xdg-open" };
    let path = if cfg!(windows) { lifeboat_engine::sys::slash(path).replace('/', "\\").into() } else { path.to_path_buf() };
    if let Ok(mut c) = Command::new(opener).arg(path).spawn() {
        std::thread::spawn(move || c.wait());
    }
}
