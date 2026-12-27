//! Using several internet connections at once, through the proxy.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::process::Child;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

use netconf::apps::{App, Finder, Running, load_rules, owner, save_rule};
use netconf::proxy::{Line, Proxy};
use netconf::system::{dial, load_line, route, save_line};
use netconf::{Adapter, settings::is_on, winproxy};
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{DT_NOPREFIX, DT_RIGHT, InvalidateRect};

use windows_sys::Win32::System::SystemServices::{SS_ENDELLIPSIS, SS_NOPREFIX};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::w;

use crate::dialog::{CANCEL, Dialog, Form, OK, Row, TOGGLED, show, tell};
use crate::look::{Painter, theme};

const PORT: u16 = 1080;

#[derive(Default)]
pub struct Connections {
    /// The lines in the order the proxy knows them, with their adapters' names.
    lines: RefCell<Vec<(Arc<Line>, String)>>,
    proxy: RefCell<Option<Proxy>>,
    /// The process that cleans up if this one can't.
    guard: RefCell<Option<Child>>,
    /// The apps with a connection of their own, and the id of that connection.
    rules: RefCell<Vec<(App, String)>>,
}

impl Connections {
    pub fn running(&self) -> bool {
        self.proxy.borrow().is_some()
    }

    /// Takes in new adapters and new addresses.
    pub fn update(&self, adapters: &[Adapter]) {
        let mut lines = self.lines.borrow_mut();
        for adapter in adapters.iter().filter(|a| is_on(a)) {
            let leads_out = adapter.physical || matches!(adapter.kind, "Mobile" | "PPP");
            if !leads_out || lines.iter().any(|(l, _)| l.id == adapter.id) {
                continue;
            }
            let line =
                Arc::new(Line::new(adapter.id.clone(), load_line(&adapter.id).unwrap_or(false)));
            if let Some(proxy) = self.proxy.borrow().as_ref() {
                proxy.add(line.clone());
            }
            lines.push((line, adapter.name.clone()));
        }
        for (line, name) in lines.iter_mut() {
            let adapter = adapters.iter().find(|a| a.id == line.id);
            line.set_route(adapter.and_then(route));
            if let Some(adapter) = adapter {
                name.clone_from(&adapter.name);
            }
        }
    }

    fn start(&self) -> Result<(), String> {
        let lines = self.lines.borrow().iter().map(|(l, _)| l.clone()).collect();
        let proxy = Proxy::start(PORT, lines, dial, owner).map_err(|e| e.to_string())?;
        for (app, line) in self.rules.borrow().iter() {
            proxy.assign(&app.file, Some(line));
        }
        // Only now, so that Windows never points at a proxy that isn't there.
        let guard = winproxy::turn_on(PORT)
            .map_err(|e| format!("Windows didn't accept the new proxy setting: {e}"))?;
        self.guard.replace(Some(guard));
        self.proxy.replace(Some(proxy));
        Ok(())
    }

    /// Goes back to how the PC was before.
    pub fn stop(&self) -> Result<(), String> {
        if !self.running() {
            return Ok(());
        }
        // First, so that apps have already left when the proxy ends.
        let result = winproxy::restore();
        self.proxy.replace(None);
        if let Some(mut guard) = self.guard.take()
            && result.is_ok()
        {
            _ = guard.kill();
        }
        result.map_err(|e| {
            format!(
                "Your own proxy settings could not be put back: {e}\n\nCheck them in Windows \
                 Settings, under Network & internet, Proxy."
            )
        })
    }

    fn switch(&self, d: &Dialog) {
        let result = if self.running() {
            self.stop()
        } else if !self.lines.borrow().iter().any(|(l, _)| l.enabled()) {
            Err("Tick at least one connection for sharing first.".into())
        } else {
            self.start()
        };
        if let Err(text) = result {
            d.complain(&text);
        }
    }

    /// The connection that an app has for itself.
    fn rule(&self, file: &str) -> Option<String> {
        self.rules.borrow().iter().find(|(app, _)| app.file == file).map(|r| r.1.clone())
    }

    /// How many apps have this connection for themselves.
    fn apps_of(&self, id: &str) -> usize {
        self.rules.borrow().iter().filter(|r| r.1 == id).count()
    }

    fn assign(&self, app: &App, id: Option<&str>) {
        let mut rules = self.rules.borrow_mut();
        rules.retain(|(a, _)| a.file != app.file);
        if let Some(id) = id {
            rules.push((app.clone(), id.into()));
        }
        save_rule(app, id);
        if let Some(proxy) = self.proxy.borrow().as_ref() {
            proxy.assign(&app.file, id);
        }
    }

    /// The names of the ticked connections that work right now.
    fn working(&self) -> Vec<String> {
        let lines = self.lines.borrow();
        let works = lines.iter().filter(|(l, _)| l.ready() && !l.resting());
        works.map(|(_, name)| name.clone()).collect()
    }

    pub fn show(&self, owner: HWND) {
        let lines = self.lines.borrow().clone();
        if lines.is_empty() {
            tell(owner, "No connections found", "Turn on a network adapter first.");
            return;
        }
        self.rules.replace(load_rules());
        // Everything is ticked at first. That's what most people come for.
        if !lines.iter().any(|(l, _)| l.enabled()) {
            for (line, _) in &lines {
                line.enable(true);
                save_line(&line.id, true);
            }
        }
        let speeds = lines.iter().map(|_| Speed::default()).collect();
        show(owner, &ConnectionsForm { all: self, lines, speeds });
    }
}

/// What the last few seconds of a line looked like.
#[derive(Default)]
struct Speed {
    samples: RefCell<VecDeque<(Instant, u64)>>,
}

impl Speed {
    fn sample(&self, total: u64) {
        let mut samples = self.samples.borrow_mut();
        samples.push_back((Instant::now(), total));
        if samples.len() > 4 {
            samples.pop_front();
        }
    }

    /// Bytes per second.
    fn now(&self) -> u64 {
        let samples = self.samples.borrow();
        let (Some(first), Some(last)) = (samples.front(), samples.back()) else {
            return 0;
        };
        let time = (last.0 - first.0).as_secs_f64();
        if time > 0.0 { ((last.1 - first.1) as f64 / time) as u64 } else { 0 }
    }
}

struct ConnectionsForm<'a> {
    all: &'a Connections,
    /// As they were when the window opened. Later ones appear next time.
    lines: Vec<(Arc<Line>, String)>,
    speeds: Vec<Speed>,
}

const STATE: u16 = 11;
/// The main button, so that it stands out.
const SWITCH: u16 = OK;
const CHOOSE: u16 = 13;
/// The first check box. The others count up from here.
const TICK: u16 = 30;

// Sizes at 100% scaling.
const WIDTH: i32 = 560;
const TOP: i32 = 124;
const ROW: i32 = 62;

impl ConnectionsForm<'_> {
    fn bottom(&self) -> i32 {
        TOP + ROW * self.lines.len() as i32
    }

    fn refresh(&self, d: &Dialog) {
        let running = self.all.running();
        let state = match (running, &self.all.working()[..]) {
            (false, _) => "Off".into(),
            (true, []) => "On, but nothing ticked has internet".into(),
            (true, [only]) => format!("On, but only {only} works now"),
            (true, all) => format!("On, sharing {} connections", all.len()),
        };
        for (id, text) in
            [(SWITCH, if running { "&Turn off" } else { "&Turn on" }), (STATE, &state)]
        {
            // Setting the same text again would flicker.
            if d.text(id) != text {
                d.set_text(id, text);
            }
        }
        let card = RECT {
            left: d.scale(20),
            top: d.scale(TOP),
            right: d.scale(WIDTH - 20),
            bottom: d.scale(self.bottom()),
        };
        unsafe { InvalidateRect(d.window, &card, 0) };
    }

    fn toggle(&self, d: &Dialog, row: usize) {
        let Some((line, _)) = self.lines.get(row) else {
            return;
        };
        let on = d.checked(TICK + row as u16);
        line.enable(on);
        save_line(&line.id, on);
        if let Some(proxy) = self.all.proxy.borrow().as_ref()
            && !on
        {
            proxy.cut(line);
        }
        self.refresh(d);
    }

    /// What a line is doing, and how good that is.
    fn status(&self, line: &Line) -> (String, u32) {
        let theme = theme();
        let open = line.active.load(Relaxed);
        let apps = self.all.apps_of(&line.id);
        let own =
            if apps > 0 { format!(", {} of its own", counted(apps, "app")) } else { String::new() };
        let (text, color) = if !line.connected() && (line.enabled() || apps > 0) {
            ("Not connected".into(), theme.warn)
        } else if open > 0 && self.all.running() {
            (
                format!("In use, {open} open {}", if open == 1 { "link" } else { "links" }),
                theme.good,
            )
        } else if !line.enabled() {
            (if apps > 0 { "Not shared" } else { "Not used" }.into(), theme.dim)
        } else if line.resting() {
            ("No internet, so skipped for now".into(), theme.warn)
        } else if !self.all.running() {
            ("Ready".into(), theme.dim)
        } else {
            ("Ready, nothing to carry yet".into(), theme.good)
        };
        (text + &own, color)
    }
}

impl Form for ConnectionsForm<'_> {
    fn shape(&self) -> (&str, i32, i32) {
        ("Use several connections", WIDTH, self.bottom() + 152)
    }

    fn init(&self, d: &Dialog) {
        d.heading("Use several connections at once", 0, [20, 14, 520, 28]);
        d.hint(
            "Tick your connections and turn it on. Browsers and other apps that follow the Windows \
             proxy setting then share them, with nothing to set up. To give an app a connection of \
             its own, press Choose apps.",
            [20, 48, 520, 62],
        );
        for (i, (line, name)) in self.lines.iter().enumerate() {
            let y = TOP + ROW * i as i32 + 8;
            d.check(name, TICK + i as u16, line.enabled(), [34, y, 320, 26]);
        }
        let y = self.bottom();
        d.hint(
            "This speeds up several downloads or sites at once. One single download, and most \
             games, still use one connection. Untick any that has a data limit.",
            [20, y + 12, 520, 62],
        );
        d.heading("", STATE, [20, y + 74, 520, 28]);
        d.button("&Choose apps", CHOOSE, [20, y + 108, 150, 32]);
        d.button("", SWITCH, [284, y + 108, 124, 32]);
        d.button("Close", CANCEL, [416, y + 108, 124, 32]);
        self.refresh(d);
        d.tick(1000);
    }

    fn command(&self, d: &Dialog, id: u16, _code: u32) {
        match id {
            SWITCH => {
                self.all.switch(d);
                self.refresh(d);
            }
            CHOOSE => {
                let form = AppsForm {
                    all: self.all,
                    lines: &self.lines,
                    finder: RefCell::default(),
                    running: RefCell::default(),
                    apps: RefCell::default(),
                    line: Cell::new(0),
                    ticks: Cell::new(0),
                };
                show(d.window, &form);
                self.refresh(d);
            }
            CANCEL => d.close(false),
            TICK.. => self.toggle(d, usize::from(id - TICK)),
            _ => {}
        }
    }

    fn timer(&self, d: &Dialog) {
        for ((line, _), speed) in self.lines.iter().zip(&self.speeds) {
            speed.sample(line.received.load(Relaxed));
        }
        self.refresh(d);
    }

    fn paint(&self, _dialog: &Dialog, paint: &Painter) {
        let theme = theme();
        let s = |v| paint.scale(v);
        let normal = paint.fonts().normal;
        let (left, right) = (s(20), s(WIDTH - 20));
        let card = RECT { left, top: s(TOP), right, bottom: s(self.bottom()) };
        paint.round(&card, 8, theme.card, theme.border);
        for (i, ((line, _), speed)) in self.lines.iter().zip(&self.speeds).enumerate() {
            let top = s(TOP + ROW * i as i32);
            if i > 0 {
                paint.fill(
                    &RECT { left: left + 1, top, right: right - 1, bottom: top + 1 },
                    theme.border,
                );
            }
            let right = right - s(14);
            let first = RECT { left: s(360), top: top + s(8), right, bottom: top + s(34) };
            let second = RECT { left: s(62), top: top + s(33), right: s(356), bottom: top + s(54) };
            let (text, color) = self.status(line);
            paint.line(&text, second, normal, color, DT_NOPREFIX);
            let total = line.received.load(Relaxed) + line.sent.load(Relaxed);
            if self.all.running() || total > 0 {
                let text = format!("{}/s", size(speed.now()));
                paint.line(&text, first, paint.fonts().strong, theme.text, DT_RIGHT);
                let text = format!("{} in total", size(total));
                let area = RECT { left: first.left, right, ..second };
                paint.line(&text, area, normal, theme.dim, DT_RIGHT);
            }
        }
    }
}

/// Gives apps a connection of their own.
struct AppsForm<'a> {
    all: &'a Connections,
    lines: &'a [(Arc<Line>, String)],
    finder: RefCell<Finder>,
    running: RefCell<Running>,
    /// Every app in the list: those that run, and those that have a rule.
    apps: RefCell<Vec<App>>,
    /// The connection that is picked on the left.
    line: Cell<usize>,
    ticks: Cell<u32>,
}

const LINES: u16 = 14;
const APPS: u16 = 15;

impl AppsForm<'_> {
    /// Looks for apps again. The list changes only when there is a reason to.
    fn find(&self, d: &Dialog) {
        let running = self.finder.borrow_mut().running(PORT);
        let mut apps = running.apps.clone();
        for (app, _) in self.all.rules.borrow().iter() {
            if !apps.iter().any(|a| a.file == app.file) {
                apps.push(app.clone());
            }
        }
        apps.sort_by_cached_key(|a| (a.name.to_lowercase(), a.file.clone()));
        self.running.replace(running);
        if *self.apps.borrow() != apps {
            let chosen =
                d.selected(APPS).and_then(|i| Some(self.apps.borrow().get(i)?.file.clone()));
            let place = chosen.and_then(|file| apps.iter().position(|a| a.file == file));
            let top = d.send(APPS, LB_GETTOPINDEX, 0, 0);
            self.apps.replace(apps);
            let names: Vec<_> = self.apps.borrow().iter().map(|a| a.name.clone()).collect();
            d.fill(APPS, names, place.unwrap_or(usize::MAX));
            d.send(APPS, LB_SETTOPINDEX, top.max(0) as usize, 0);
        }
        d.redraw(APPS);
    }

    fn name(&self, id: &str) -> String {
        let line = self.lines.iter().find(|(l, _)| l.id == id);
        line.map_or("a connection that is off".into(), |l| l.1.clone())
    }

    fn update(&self, d: &Dialog) {
        let running = self.all.running();
        let name = self.lines.get(self.line.get()).map_or("", |l| &l.1);
        let texts = [
            (SWITCH, if running { "&Turn off" } else { "&Turn on" }.to_string()),
            (HEAD, format!("2. Tick the apps that use only {name}")),
            (STATE, if running { "On" } else { "Off, so nothing here is in use yet" }.to_string()),
        ];
        for (id, text) in texts {
            if d.text(id) != text {
                d.set_text(id, &text);
            }
        }
        d.redraw(LINES);
        d.redraw(APPS);
    }

    fn toggle(&self, d: &Dialog) {
        let app = d.selected(APPS).and_then(|i| self.apps.borrow().get(i).cloned());
        let (Some(app), Some((line, _))) = (app, self.lines.get(self.line.get())) else {
            return;
        };
        let id = if self.all.rule(&app.file).as_deref() == Some(&line.id) {
            None
        } else {
            Some(line.id.as_str())
        };
        self.all.assign(&app, id);
        self.update(d);
    }

    /// What an app does right now, and how good that is.
    fn status(&self, app: &App) -> (String, u32) {
        let theme = theme();
        let rule = self.all.rule(&app.file);
        let running = self.running.borrow();
        let proxy = self.all.proxy.borrow();
        let runs = running.apps.iter().any(|a| a.file == app.file);
        // Until it is turned on, every app connects on its own.
        let direct = proxy.is_some() && running.direct.contains(&app.file);
        let used = proxy.as_ref().and_then(|p| p.line_of(&app.file)).map(|id| self.name(&id));
        let line = rule.as_ref().map(|id| self.lines.iter().find(|(l, _)| l.id == *id));
        match (line, used) {
            (Some(line), _) if !line.is_some_and(|l| l.0.connected()) => {
                let name = self.name(&rule.unwrap_or_default());
                (format!("No internet for it: {name} isn't connected"), theme.bad)
            }
            (Some(_), _) if !runs => ("Not running".into(), theme.dim),
            (Some(Some((_, name))), _) if proxy.is_none() => {
                (format!("Will use {name} when you turn it on"), theme.dim)
            }
            (Some(_), None) if direct => (
                "Not following: it ignores the Windows proxy. Try restarting it".into(),
                theme.warn,
            ),
            (Some(_), None) => ("Not seen yet. Use it for a moment".into(), theme.dim),
            (Some(_), Some(name)) if direct => {
                (format!("Using {name}, but some of its traffic goes around it"), theme.warn)
            }
            (Some(_), Some(name)) => (format!("Using {name}"), theme.good),
            (None, Some(name)) => (format!("Shares the connections, last used {name}"), theme.dim),
            (None, None) => ("No connection of its own".into(), theme.dim),
        }
    }
}

const HEAD: u16 = 16;

impl Form for AppsForm<'_> {
    fn shape(&self) -> (&str, i32, i32) {
        ("Choose apps", 760, 560)
    }

    fn init(&self, d: &Dialog) {
        d.heading("Which app uses which connection?", 0, [20, 14, 720, 28]);
        d.hint(
            "Pick a connection, then tick the apps that should use only that one. All other apps \
             share the ticked connections. An app that isn't in the list has to be open first.",
            [20, 48, 720, 44],
        );
        d.hint("1. Pick a connection", [20, 102, 220, 22]);
        d.list("Connections", LINES, 54, [20, 128, 220, 300]);
        d.add(w!("STATIC"), "", SS_NOPREFIX | SS_ENDELLIPSIS, HEAD, [256, 102, 484, 22]);
        d.toggle_list("Apps", APPS, 54, [256, 128, 484, 300]);
        d.hint(
            "This works for browsers and other apps that follow the Windows proxy setting. Most \
             games don't, and use the first adapter in the adapter order.",
            [20, 440, 720, 44],
        );
        d.heading("", STATE, [20, 510, 450, 30]);
        d.button("", SWITCH, [484, 508, 124, 32]);
        d.button("Close", CANCEL, [616, 508, 124, 32]);
        d.fill(LINES, self.lines.iter().map(|l| l.1.clone()), 0);
        self.find(d);
        self.update(d);
        d.tick(1000);
    }

    fn command(&self, d: &Dialog, id: u16, code: u32) {
        match id {
            LINES if code == LBN_SELCHANGE => {
                self.line.set(d.selected(LINES).unwrap_or(0));
                self.update(d);
            }
            APPS if code == TOGGLED => self.toggle(d),
            SWITCH => {
                self.all.switch(d);
                self.update(d);
            }
            CANCEL => d.close(false),
            _ => {}
        }
    }

    fn timer(&self, d: &Dialog) {
        self.ticks.set(self.ticks.get() + 1);
        if self.ticks.get().is_multiple_of(2) {
            self.find(d);
        }
    }

    fn row(&self, row: &Row) {
        let theme = theme();
        let paint = row.paint;
        let s = |v| paint.scale(v);
        let color = row.text_color();
        let mut first = RECT { top: row.area.top + s(6), bottom: row.area.top + s(28), ..row.area };
        first.right -= s(10);
        let (name, text, tone);
        if row.list == LINES {
            let Some((line, title)) = self.lines.get(row.index) else {
                return;
            };
            first.left += s(14);
            let count = self.all.apps_of(&line.id);
            let place = if line.connected() { "" } else { "Not connected, " };
            (name, tone) = (title.clone(), if line.connected() { theme.dim } else { theme.warn });
            text = format!("{place}{}", counted(count, "app"));
        } else {
            let apps = self.apps.borrow();
            let Some(app) = apps.get(row.index) else {
                return;
            };
            first.left += s(44);
            let rule = self.all.rule(&app.file);
            let line = self.lines.get(self.line.get());
            let on = rule.is_some() && rule.as_ref() == line.map(|l| &l.0.id);
            let middle = (row.area.top + row.area.bottom) / 2;
            paint.check_box(row.area.left + s(22), middle, on, false);
            name = app.name.clone();
            (text, tone) = self.status(app);
        }
        let second = RECT { top: first.bottom - s(2), bottom: first.bottom + s(20), ..first };
        paint.line(&name, first, paint.fonts().normal, color, DT_NOPREFIX);
        paint.line(&text, second, paint.fonts().normal, tone, DT_NOPREFIX);
    }
}

fn counted(count: usize, thing: &str) -> String {
    match count {
        0 => format!("no {thing}s"),
        1 => format!("1 {thing}"),
        _ => format!("{count} {thing}s"),
    }
}

fn size(bytes: u64) -> String {
    match bytes {
        0..1_000_000 => format!("{} KB", bytes / 1000),
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        _ => format!("{:.2} GB", bytes as f64 / 1e9),
    }
}
