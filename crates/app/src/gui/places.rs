//! Places: where backups live, how full they are and what else is stored there.

use lifeboat_engine::errors::tell;
use super::theme::*;
use super::{modal, App};
use eframe::egui::{self, Key, Ui};
use lifeboat_core::edit::Edit;
use lifeboat_core::request::{Request, Response};
use lifeboat_core::snapshot::PlaceView;
use lifeboat_engine::dest::{self, UsbFs};
use lifeboat_engine::health::HealthLevel;
use lifeboat_engine::model::*;
use lifeboat_engine::runner::FoundRepo;
use lifeboat_engine::store::{self, Paths, Secrets};

/// The fields of a place, shared by this page and the job editor.
#[derive(Clone, Default)]
pub struct Form {
    pub place: Destination,
    pub secret: String,
    /// The password was typed, not just left alone.
    pub secret_changed: bool,
    usb: Option<Vec<UsbFs>>,
    advanced: bool,
    tested: Option<Result<String, String>>,
    testing: bool,
}

/// Which form a background answer belongs to.
#[derive(Clone, Copy, PartialEq)]
pub enum Owner {
    Places,
    Editor,
}

/// What the Places page remembers between frames.
#[derive(Default)]
pub struct State {
    form: Option<Form>,
    found: Option<Finding>,
    /// Scroll to this place once.
    pub show: Option<String>,
}

/// Looking for existing backups on a place, to take them over after a reinstall.
struct Finding {
    place: Destination,
    password: String,
    repos: Option<Result<Vec<FoundRepo>, String>>,
}

impl Form {
    /// An empty form for a new place.
    pub fn new() -> Form {
        Form { place: Destination { id: new_id(), ..Default::default() }, ..Default::default() }
    }
    /// A form filled in from an existing place.
    fn edit(d: &Destination) -> Form {
        Form { place: d.clone(), ..Default::default() }
    }
    /// The place ready to be saved, or what is still missing.
    pub fn finish(&self) -> Result<Destination, &'static str> {
        let mut d = self.place.clone();
        for s in [&mut d.name, &mut d.path, &mut d.server, &mut d.username, &mut d.folder] {
            *s = s.trim().to_string();
        }
        match d.kind {
            DestKind::Local if !lifeboat_engine::sys::is_absolute(&d.path) => return Err("Choose the folder where backups should go"),
            DestKind::Removable if d.drives.is_empty() => return Err("Choose at least one drive"),
            DestKind::Smb if dest::split_server(&d.server).is_err() => return Err("Enter the share as //server/share"),
            _ => {}
        }
        if d.name.is_empty() {
            d.name = match d.kind {
                DestKind::Local => d.path.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or("Local folder").into(),
                DestKind::Removable => d.drives[0].label.clone(),
                DestKind::Smb => dest::split_server(&d.server).map(|(h, _)| h).unwrap_or_default(),
            };
            if d.name.is_empty() {
                d.name = d.kind.label().into();
            }
        }
        Ok(d)
    }
}

/// The open form, whichever page opened it.
fn slot(app: &mut App, o: Owner) -> Option<&mut Form> {
    match o {
        Owner::Places => app.places.form.as_mut(),
        Owner::Editor => app.editor.as_mut().and_then(|e| e.new_place.as_mut()),
    }
}

/// The icon for a kind of place.
pub fn place_glyph(k: DestKind) -> Glyph {
    match k {
        DestKind::Local => Glyph::Folder,
        DestKind::Removable => Glyph::Usb,
        DestKind::Smb => Glyph::Network,
    }
}

/// The form for adding or changing a place. The job editor shows it too.
pub fn form_ui(app: &mut App, ui: &mut Ui, f: &mut Form, owner: Owner) {
    let p = pal(ui);
    if segments(ui, &mut f.place.kind, &[(DestKind::Smb, "Network share"), (DestKind::Removable, "External drive"), (DestKind::Local, "Folder on this PC")]) {
        f.tested = None;
    }
    let wide = 330.0;
    match f.place.kind {
        DestKind::Local => {
            note(ui, "A folder on the same disk protects against mistakes, not against a broken disk.");
            row(ui, "Folder", "", |ui| {
                if button(ui, "Choose", Kind::Normal).clicked() {
                    app.pick_folder(&f.place.path, move |app, s| {
                        if let Some(f) = slot(app, owner) {
                            f.place.path = s;
                        }
                    });
                }
                field(ui, &mut f.place.path, if cfg!(windows) { "D:/Backups" } else { "/mnt/backup" }, wide - 80.0);
            });
        }
        DestKind::Removable => {
            if f.usb.is_none() {
                f.usb = Some(vec![]);
                app.background("", dest::usb_filesystems, move |app, l| {
                    if let Some(f) = slot(app, owner) {
                        f.usb = Some(l);
                    }
                });
            }
            note(ui, "Tick every drive you take turns with. Lifeboat uses whichever one is plugged in.");
            let usb = f.usb.clone().unwrap_or_default();
            let known: Vec<Drive> = f.place.drives.iter().filter(|d| !usb.iter().any(|u| u.uuid == d.uuid)).cloned().collect();
            for u in &usb {
                let name = [u.label.as_str(), u.model.as_str(), u.device.as_str()].into_iter().find(|s| !s.is_empty()).unwrap_or("Drive").to_string();
                let mut on = f.place.drives.iter().any(|d| d.uuid == u.uuid);
                if switch_row(ui, &name, &format!("{}, {}", human_bytes(u.size), u.fstype), &mut on) {
                    f.place.drives.retain(|d| d.uuid != u.uuid);
                    if on {
                        f.place.drives.push(Drive { uuid: u.uuid.clone(), label: name });
                    }
                }
            }
            for d in known {
                let mut on = true;
                if switch_row(ui, if d.label.is_empty() { &d.uuid } else { &d.label }, "Not plugged in right now", &mut on) {
                    f.place.drives.retain(|x| x.uuid != d.uuid);
                }
            }
            ui.horizontal(|ui| {
                if usb.is_empty() {
                    note(ui, "No external drive is plugged in.");
                }
                if button(ui, "Look again", Kind::Quiet).clicked() {
                    f.usb = None;
                }
            });
        }
        DestKind::Smb => {
            row(ui, "Share", "", |ui| drop(field(ui, &mut f.place.server, "//nas/backup", wide)));
            row(ui, "User name", "Empty signs in as guest", |ui| drop(field(ui, &mut f.place.username, "", wide)));
            row(ui, "Password", "", |ui| {
                let hint = if f.secret_changed { "" } else { "Unchanged" };
                f.secret_changed |= password(ui, &mut f.secret, hint, wide).changed();
            });
        }
    }
    row(ui, "Name", "How it shows up in Lifeboat", |ui| drop(field(ui, &mut f.place.name, "", wide)));
    if f.advanced {
        if f.place.kind == DestKind::Smb {
            row(ui, "Folder on the share", "", |ui| drop(field(ui, &mut f.place.subpath, "", wide)));
            row(ui, "Domain", "", |ui| drop(field(ui, &mut f.place.domain, "", wide)));
            row(ui, "SMB version", "Only for administrator jobs", |ui| drop(field(ui, &mut f.place.smb_version, "Automatic", wide)));
        }
        row(ui, "Backup folder", "Created inside the place", |ui| drop(field(ui, &mut f.place.folder, "Lifeboat", wide)));
    }
    ui.horizontal(|ui| {
        let ready = f.finish();
        ui.add_enabled_ui(ready.is_ok() && !f.testing, |ui| {
            if button(ui, "Test it", Kind::Normal).clicked() {
                let d = ready.clone().unwrap();
                let typed = f.secret_changed.then(|| f.secret.clone());
                f.testing = true;
                f.tested = None;
                app.background(
                    "Testing the place",
                    move || {
                        let sec = store::load_secrets(&Paths::user()).unwrap_or_default();
                        let s = typed.or_else(|| sec.get(&Secrets::dest_key(&d.id)).map(String::from));
                        dest::test(&d, s.as_deref()).map(|c| format!("Works. {} free of {}", human_bytes(c.free), human_bytes(c.total))).map_err(|e| tell(&e))
                    },
                    move |app, r| {
                        if let Some(f) = slot(app, owner) {
                            f.testing = false;
                            f.tested = Some(r);
                        }
                    },
                );
            }
        });
        if !f.advanced && button(ui, "More options", Kind::Quiet).clicked() {
            f.advanced = true;
        }
        if f.testing {
            ui.add(egui::Spinner::new().size(16.0).color(p.accent));
        }
    });
    if let Some(t) = &f.tested {
        ui.horizontal_top(|ui| {
            let (l, s) = match t {
                Ok(s) => (HealthLevel::Ok, s),
                Err(s) => (HealthLevel::Critical, s),
            };
            level_icon(ui, l, 18.0);
            ui.add(egui::Label::new(txt(s, body(13.5), p.text)).wrap());
        });
    }
}

// ------------------------------------------------------------------ page

/// The Places page.
pub fn show(app: &mut App, ui: &mut Ui) {
    let snap = app.snap.clone();
    if snap.places.is_empty() {
        if empty(ui, "No places yet", "A place is where backups live: a network share, an external drive or a folder. If you already have Lifeboat backups somewhere, add that place and get them back.", Some("Add a place")) {
            app.places.form = Some(Form::new());
        }
        return;
    }
    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        ui.horizontal(|ui| {
            let p = pal(ui);
            ui.label(txt("Where backups live", display(22.0), p.text));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if button(ui, "Add a place", Kind::Primary).clicked() {
                    app.places.form = Some(Form::new());
                }
            });
        });
        ui.add_space(4.0);
        for v in &snap.places {
            let top = ui.cursor().top();
            group(ui, |ui| card(app, ui, v));
            if app.places.show.as_ref() == Some(&v.place.id) {
                app.places.show = None;
                let r = egui::Rect::from_x_y_ranges(ui.max_rect().x_range(), top..=ui.cursor().top());
                ui.scroll_to_rect(r, Some(egui::Align::Min));
            }
            ui.add_space(4.0);
        }
        ui.add_space(20.0);
    });
}

/// One place: how full it is and which jobs use it.
fn card(app: &mut App, ui: &mut Ui, v: &PlaceView) {
    let p = pal(ui);
    ui.horizontal(|ui| {
        tile(ui, place_glyph(v.place.kind), p.hue(&v.place.id), 40.0);
        ui.add_space(4.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(txt(&v.place.name, semi(16.0), p.text));
            let state = match v.connected {
                Some(true) => ", plugged in",
                Some(false) => ", not plugged in",
                None => "",
            };
            ui.label(txt(format!("{}{state}, {}", v.place.kind.label(), v.place.describe()), body(13.0), p.sub));
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_enabled_ui(v.jobs.is_empty(), |ui| {
                let r = button(ui, "Remove", Kind::Normal).on_disabled_hover_text("A backup job still uses this place");
                if r.clicked() {
                    let (id, name) = (v.place.id.clone(), v.place.name.clone());
                    app.confirm(format!("Remove \"{name}\"?"), "Lifeboat forgets how to reach it. Backups stored there are not touched.", "Remove", move |app| app.edit(Edit::DeletePlace(id), |_| {}));
                }
            });
            if button(ui, "Edit", Kind::Normal).clicked() {
                app.places.form = Some(Form::edit(&v.place));
            }
            if button(ui, "Find backups here", Kind::Normal).on_hover_text("Lists Lifeboat backups stored here that this PC does not know, for example after a reinstall").clicked() {
                find(app, v.place.clone(), None);
            }
        });
    });
    ui.add_space(6.0);
    if v.total > 0 {
        let full = 1.0 - v.free as f32 / v.total as f32;
        let col = if full > 0.95 { p.bad } else if full > 0.85 { p.warn } else { p.accent };
        let w = ui.available_width();
        bar(ui, full, col, w);
        ui.horizontal(|ui| {
            ui.label(txt(format!("{} free of {}", human_bytes(v.free), human_bytes(v.total)), body(13.5), p.text));
            ui.label(txt(format!("Backups use {}", human_bytes(v.used)), body(13.5), p.sub));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(f) = v.forecast {
                    let left = match f.days_left {
                        d if d > 3 * 365 => "years of room left".into(),
                        d if d > 60 => format!("room for about {} months", d / 30),
                        d => format!("full in about {}", plural(d, "day")),
                    };
                    let c = if f.days_left < 60 { p.warn } else { p.sub };
                    ui.label(txt(format!("Grows {} a day, {left}", human_bytes(f.bytes_per_day)), body(13.5), c));
                }
            });
        });
    } else {
        let first = app.snap.jobs.iter().any(|j| j.job.destination == v.place.id);
        note(ui, if first || v.jobs.is_empty() { "How much room there is shows up after the first backup." } else { "Only holds second copies. \"Test it\" under Edit tells how much room is left." });
    }
    note(ui, if v.jobs.is_empty() { "No job uses this place".to_string() } else { format!("Used by {}", v.jobs.join(", ")) });
}

/// Looks for existing backups on a place, in the background.
fn find(app: &mut App, place: Destination, password: Option<String>) {
    let req = Request::FindRepositories { dest: place.id.clone(), password: password.clone() };
    let (scope, id) = (place.scope, place.id.clone());
    app.places.found = Some(Finding { place, password: password.unwrap_or_default(), repos: None });
    app.ask("Looking for backups", scope, req, move |app, r| {
        if let Some(f) = app.places.found.as_mut().filter(|f| f.place.id == id) {
            f.repos = Some(match r {
                Ok(Response::Repositories(l)) => Ok(l),
                Ok(_) => Err(super::ODD_ANSWER.into()),
                Err(e) => Err(tell(&e)),
            });
        }
    });
}

/// The place form and the "found backups" dialog.
pub fn dialogs(app: &mut App, ctx: &egui::Context) {
    let esc = ctx.input(|i| i.key_pressed(Key::Escape));
    if let Some(mut f) = app.places.form.take() {
        let mut keep = !esc;
        let known = app.snap.places.iter().any(|p| p.place.id == f.place.id);
        // the form lives in `app` while its widgets run, so background answers find it
        modal(ctx, "place", 600.0, |ui| {
            let p = pal(ui);
            ui.label(txt(if known { "Edit place" } else { "Add a place" }, display(20.0), p.text));
            ui.add_space(4.0);
            form_ui(app, ui, &mut f, Owner::Places);
            ui.add_space(10.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let done = f.finish();
                let r = ui.add_enabled_ui(done.is_ok(), |ui| button(ui, "Save", Kind::Primary)).inner;
                if let Err(why) = &done {
                    ui.label(txt(*why, body(13.0), p.sub));
                }
                if r.clicked() {
                    let secret = f.secret_changed.then(|| f.secret.clone());
                    app.edit(Edit::SavePlace { place: done.unwrap(), secret }, |app| app.places.form = None);
                }
                if button(ui, "Cancel", Kind::Normal).clicked() {
                    keep = false;
                }
            });
        });
        if keep {
            app.places.form = Some(f);
        }
    }
    if let Some(mut f) = app.places.found.take() {
        let mut keep = !esc;
        let outside = modal(ctx, "found", 600.0, |ui| {
            let p = pal(ui);
            ui.label(txt(format!("Backups on {}", f.place.name), display(20.0), p.text));
            match &f.repos {
                None => {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(18.0).color(p.accent));
                        note(ui, "Looking…");
                    });
                }
                Some(Err(e)) => drop(note(ui, e)),
                Some(Ok(l)) if l.is_empty() => {
                    note(ui, "Every backup here already belongs to one of your jobs.");
                }
                Some(Ok(l)) => {
                    note(ui, "These are not part of any job on this PC. Recover one to browse and restore it. It will not run or clean up by itself.");
                    for r in l {
                        hairline(ui);
                        let name = if r.job_name.is_empty() { "Locked backup" } else { &r.job_name };
                        let text = if r.problem.is_empty() {
                            format!("{} from {}{}", plural(r.points as i64, "restore point"), if r.hostname.is_empty() { "another PC" } else { &r.hostname }, if r.newest.is_empty() { String::new() } else { format!(", newest {}", super::files::time_of(&r.newest).map(|t| lifeboat_core::snapshot::when(t, app.now)).unwrap_or_else(|| r.newest.clone())) })
                        } else {
                            r.problem.clone()
                        };
                        row(ui, name, &text, |ui| {
                            if r.problem.is_empty() && button(ui, "Recover", Kind::Normal).clicked() {
                                let password = r.encrypted.then(|| f.password.clone());
                                let id = r.id.clone();
                                app.edit(Edit::Adopt { found: r.clone(), place: f.place.id.clone(), password }, move |app| {
                                    app.timeline.job = id;
                                    app.timeline.pick = None;
                                    app.places.found = None;
                                    app.go(super::Page::Timeline);
                                });
                            }
                        });
                    }
                    if l.iter().any(|r| !r.problem.is_empty()) {
                        ui.add_space(6.0);
                        let mut go = false;
                        row(ui, "Encryption password", "Opens the locked ones", |ui| {
                            go = button(ui, "Unlock", Kind::Normal).clicked();
                            password(ui, &mut f.password, "", 220.0);
                        });
                        if go {
                            find(app, f.place.clone(), Some(f.password.clone()));
                        }
                    }
                }
            }
            ui.add_space(10.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if button(ui, "Done", Kind::Normal).clicked() {
                    keep = false;
                }
            });
        });
        if keep && !outside && app.places.found.is_none() {
            app.places.found = Some(f);
        }
    }
}
