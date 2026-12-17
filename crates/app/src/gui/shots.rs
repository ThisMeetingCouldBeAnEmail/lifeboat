//! Development aid: with LIFEBOAT_SHOT_DIR set, walks through the pages, saves a
//! picture of each and closes. Used for the README and to review the design.
//!
//! With LIFEBOAT_SHOT_SCRIPT also set, it follows that file instead, one step a line,
//! through the same input path as a real mouse and keyboard:
//! `click X Y`, `drag X Y X2 Y2`, `scroll X Y POINTS`,
//! `type TEXT`, `key Enter`, `wait FRAMES`, `shot NAME`.

use super::{files, job_editor, palette, timeline, App, Page};
use eframe::egui;
use std::collections::VecDeque;
use std::path::PathBuf;

/// The screenshot tour's progress.
pub struct Shots {
    dir: PathBuf,
    step: usize,
    frame: u32,
    script: Option<Vec<String>>,
    /// Events for the next frames, one batch each.
    input: VecDeque<Vec<egui::Event>>,
    hold: u32,
    name: String,
    /// Milliseconds each frame took, for the timing report at the end.
    pub times: Vec<f32>,
}

/// LIFEBOAT_SHOT_SIZE=960x640
pub fn size() -> Option<[f32; 2]> {
    let v = std::env::var("LIFEBOAT_SHOT_SIZE").ok()?;
    let (w, h) = v.split_once('x')?;
    Some([w.parse().ok()?, h.parse().ok()?])
}

type Scene = (&'static str, fn(&mut App));

// The tour: each scene sets the window up, waits a moment and takes a picture.
const SCENES: &[Scene] = &[
    ("timeline", |a| a.page = Page::Timeline),
    ("jobs", |a| a.page = Page::Jobs),
    ("timeline-month", |a| {
        a.page = Page::Timeline;
        a.timeline.range = timeline::Range::Month;
    }),
    ("timeline-year", |a| a.timeline.range = timeline::Range::Year),
    ("problem", |a| {
        a.timeline.range = timeline::Range::Week;
        a.timeline.job = a.snap.jobs.last().map(|v| v.job.id.clone()).unwrap_or_default();
    }),
    ("files", |a| {
        a.timeline.job = a.snap.jobs.first().map(|v| v.job.id.clone()).unwrap_or_default();
        a.page = Page::Files;
    }),
    ("files-versions", files::shot_pick_first_file),
    ("files-restore", files::shot_restore),
    ("files-search", |a| {
        a.files = Default::default();
        let id = a.timeline.job.clone();
        files::search(a, &id, &std::env::var("LIFEBOAT_SHOT_FIND").unwrap_or_else(|_| "a".into()));
    }),
    ("files-compare", |a| {
        let Some(v) = a.snap.job(&a.timeline.job).cloned() else { return };
        if let [.., o, n] = &v.state.points[..] {
            files::compare(a, &v.job.id, &o.id, &n.id);
        }
    }),
    ("activity", |a| {
        a.files = Default::default();
        a.page = Page::Activity;
    }),
    ("places", |a| a.page = Page::Places),
    ("settings", |a| a.page = Page::Settings),
    ("editor-new", |a| {
        a.page = Page::Timeline;
        a.editor = Some(job_editor::Editor::new(&a.snap));
    }),
    ("editor-open", |a| a.editor = a.snap.jobs.first().map(|v| job_editor::Editor::open(&a.snap, v).all_open())),
    ("editor-end", |a| a.editor.iter_mut().for_each(|e| e.scroll_to_end = true)),
    ("palette", |a| {
        a.editor = None;
        a.palette = Some(palette::State { query: "re".into(), ..Default::default() });
    }),
    ("light", |a| {
        a.palette = None;
        a.force_light = true;
    }),
];

impl Shots {
    /// Starts the tour if LIFEBOAT_SHOT_DIR is set.
    pub fn from_env() -> Option<Shots> {
        std::env::var_os("LIFEBOAT_SHOT_DIR").map(|d| Shots {
            dir: d.into(),
            step: 0,
            frame: 0,
            script: std::env::var_os("LIFEBOAT_SHOT_SCRIPT").and_then(|f| std::fs::read_to_string(f).ok()).map(|s| s.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty() && !l.starts_with('#')).collect()),
            input: VecDeque::new(),
            hold: 30,
            name: String::new(),
            times: vec![],
        })
    }
}

impl Shots {
    /// Runs the next script line; false at the end.
    fn script_step(&mut self, ctx: &egui::Context) -> bool {
        if self.hold > 0 {
            self.hold -= 1;
            return true;
        }
        let Some(line) = self.script.as_ref().and_then(|s| s.get(self.step)).cloned() else { return false };
        self.step += 1;
        self.hold = 8;
        let (cmd, rest) = line.split_once(' ').unwrap_or((&line, ""));
        let n: Vec<f32> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
        let press = |x: f32, y: f32, pressed| egui::Event::PointerButton { pos: egui::pos2(x, y), button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        let to = |x: f32, y: f32| egui::Event::PointerMoved(egui::pos2(x, y));
        match (cmd, &n[..]) {
            ("click", [x, y]) => self.input.extend([vec![to(*x, *y)], vec![press(*x, *y, true)], vec![press(*x, *y, false)]]),
            ("drag", [x, y, a, b]) => {
                self.input.extend([vec![to(*x, *y)], vec![press(*x, *y, true)]]);
                self.input.extend((1..=6).map(|i| vec![to(x + (a - x) * i as f32 / 6.0, y + (b - y) * i as f32 / 6.0)]));
                self.input.push_back(vec![press(*a, *b, false)]);
            }
            ("scroll", [x, y, by]) => {
                self.input.push_back(vec![to(*x, *y)]);
                self.input.push_back(vec![egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, -by), modifiers: Default::default() }]);
            }
            ("type", _) => self.input.push_back(vec![egui::Event::Text(rest.into())]),
            ("key", _) => {
                let (modifiers, name) = rest.strip_prefix("Ctrl+").map(|k| (egui::Modifiers::COMMAND | egui::Modifiers::CTRL, k)).unwrap_or((Default::default(), rest));
                if let Some(key) = egui::Key::from_name(name) {
                    self.input.extend([true, false].map(|pressed| vec![egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }]));
                }
            }
            ("wait", [f]) => self.hold = *f as u32,
            ("shot", _) => {
                self.name = rest.into();
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            }
            _ => eprintln!("shot script: {line}"),
        }
        true
    }
}

impl Drop for Shots {
    /// Ends the tour.
    fn drop(&mut self) {
        self.times.sort_by(f32::total_cmp);
        if let Some(n) = self.times.len().checked_sub(1) {
            eprintln!("{} frames: median {:.1} ms, 95 % under {:.1} ms, slowest {:.1} ms", n + 1, self.times[n / 2], self.times[n * 95 / 100], self.times[n]);
        }
    }
}

impl App {
    /// Notes how long each frame took to draw, for the tour's report.
    pub fn shots_time(&mut self, t: std::time::Duration) {
        self.shots.iter_mut().for_each(|s| s.times.push(t.as_secs_f32() * 1000.0));
    }

    /// Adds the tour's clicks and keys to the frame's input.
    pub fn shots_input(&mut self, raw: &mut egui::RawInput) {
        if let Some(events) = self.shots.as_mut().and_then(|s| s.input.pop_front()) {
            for e in &events {
                if let egui::Event::Key { modifiers, .. } = e {
                    raw.modifiers = *modifiers;
                }
            }
            raw.events.extend(events);
        }
    }

    /// Moves the tour on.
    pub fn shots_step(&mut self, ctx: &egui::Context) {
        let Some(mut s) = self.shots.take() else { return };
        for e in ctx.input(|i| i.raw.events.clone()) {
            if let egui::Event::Screenshot { image, .. } = e {
                let mut ppm = format!("P6\n{} {}\n255\n", image.size[0], image.size[1]).into_bytes();
                for px in &image.pixels {
                    ppm.extend_from_slice(&[px.r(), px.g(), px.b()]);
                }
                if s.script.is_some() {
                    let _ = std::fs::write(s.dir.join(format!("{}.ppm", s.name)), ppm);
                    continue;
                }
                let _ = std::fs::write(s.dir.join(format!("{:02}-{}.ppm", s.step, SCENES[s.step].0)), ppm);
                s.step += 1;
                s.frame = 0;
            }
        }
        if s.script.is_some() {
            if s.script_step(ctx) || s.hold > 0 {
                self.shots = Some(s);
                ctx.request_repaint_after(std::time::Duration::from_millis(12));
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            return;
        }
        if s.step >= SCENES.len() {
            return ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if s.frame == 0 {
            SCENES[s.step].1(self);
        }
        // long enough for background answers and animations
        if s.frame == 60 {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        }
        s.frame += 1;
        self.shots = Some(s);
        ctx.request_repaint_after(std::time::Duration::from_millis(12));
    }
}
