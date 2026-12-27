//! Using several internet connections at once, through the proxy.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::process::Child;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

use netconf::proxy::{Line, Proxy};
use netconf::system::{dial, load_line, route, save_line, used_ports};
use netconf::{Adapter, settings::is_on, winproxy};
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{DT_NOPREFIX, DT_RIGHT, InvalidateRect};

use crate::dialog::{CANCEL, Dialog, Form, OK, show, tell};
use crate::look::{Painter, theme};

/// The port that combines every connection. Each one's own port comes after it.
const COMBINED: u16 = 1080;

#[derive(Default)]
pub struct Connections {
    /// The lines in the order the proxy knows them, with their adapters' names.
    lines: RefCell<Vec<(Arc<Line>, String)>>,
    proxy: RefCell<Option<Proxy>>,
    /// The process that cleans up if this one can't.
    guard: RefCell<Option<Child>>,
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
            let (port, enabled) = load_line(&adapter.id).unwrap_or_else(|| {
                let used = used_ports();
                let free = (COMBINED + 1..).find(|p| !used.contains(p)).unwrap_or(COMBINED + 1);
                save_line(&adapter.id, free, false);
                (free, false)
            });
            let line = Arc::new(Line::new(adapter.id.clone(), port, enabled));
            if let Some(proxy) = self.proxy.borrow_mut().as_mut()
                && proxy.add(line.clone()).is_err()
            {
                // Its port is taken. Starting the proxy again will say so.
                continue;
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
        let proxy = Proxy::start(COMBINED, lines, dial).map_err(|e| e.to_string())?;
        // Only now, so that Windows never points at a proxy that isn't there.
        let guard = winproxy::turn_on(COMBINED)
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
        // Everything is ticked at first. That's what most people come for.
        if !lines.iter().any(|(l, _)| l.enabled()) {
            for (line, _) in &lines {
                line.enable(true);
                save_line(&line.id, line.port, true);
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
const PORTS: u16 = 13;
/// The first check box. The others count up from here.
const TICK: u16 = 30;

// Sizes at 100% scaling.
const WIDTH: i32 = 560;
const TOP: i32 = 118;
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
        save_line(&line.id, line.port, on);
        if let Some(proxy) = self.all.proxy.borrow().as_ref()
            && !on
        {
            proxy.cut(line);
        }
        self.refresh(d);
    }

    fn switch(&self, d: &Dialog) {
        let result = if self.all.running() {
            self.all.stop()
        } else if !self.lines.iter().any(|(l, _)| l.enabled()) {
            Err("Tick at least one connection first.".into())
        } else {
            self.all.start()
        };
        if let Err(text) = result {
            d.complain(&text);
        }
        self.refresh(d);
    }

    /// What a line is doing, and how good that is.
    fn status(&self, line: &Line) -> (String, u32) {
        let theme = theme();
        let open = line.active.load(Relaxed);
        if !line.enabled() {
            ("Not used".into(), theme.dim)
        } else if !line.ready() {
            ("Not connected".into(), theme.warn)
        } else if line.resting() {
            ("No internet, so skipped for now".into(), theme.warn)
        } else if !self.all.running() {
            ("Ready".into(), theme.dim)
        } else if open == 0 {
            ("Ready, nothing to carry yet".into(), theme.good)
        } else {
            (
                format!("In use, {open} open {}", if open == 1 { "link" } else { "links" }),
                theme.good,
            )
        }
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
             proxy setting then share them, with nothing to set up.",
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
        d.button("&For one app only", PORTS, [20, y + 108, 150, 32]);
        d.button("", SWITCH, [284, y + 108, 124, 32]);
        d.button("Close", CANCEL, [416, y + 108, 124, 32]);
        self.refresh(d);
        d.tick(1000);
    }

    fn command(&self, d: &Dialog, id: u16, _code: u32) {
        match id {
            SWITCH => self.switch(d),
            PORTS => {
                show(d.window, &PortsForm { lines: &self.lines });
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

/// Explains how one app can have a connection for itself.
struct PortsForm<'a> {
    lines: &'a [(Arc<Line>, String)],
}

const PORTS_TOP: i32 = 142;
const PORTS_ROW: i32 = 38;

impl PortsForm<'_> {
    fn bottom(&self) -> i32 {
        PORTS_TOP + PORTS_ROW * (self.lines.len() as i32 + 1)
    }
}

impl Form for PortsForm<'_> {
    fn shape(&self) -> (&str, i32, i32) {
        ("For one app only", 500, self.bottom() + 64)
    }

    fn init(&self, d: &Dialog) {
        d.heading("Give one app its own connection", 0, [20, 14, 460, 28]);
        d.hint(
            "This is optional, and works only in apps that have a proxy setting of their own, such \
             as many download apps. There, choose SOCKS5 or HTTP, enter 127.0.0.1 as the server, \
             and one of these ports:",
            [20, 48, 460, 84],
        );
        d.button("Close", CANCEL, [356, self.bottom() + 16, 124, 32]);
    }

    fn command(&self, d: &Dialog, id: u16, _code: u32) {
        if id == CANCEL {
            d.close(false);
        }
    }

    fn paint(&self, _dialog: &Dialog, paint: &Painter) {
        let theme = theme();
        let s = |v| paint.scale(v);
        let card = RECT { left: s(20), top: s(PORTS_TOP), right: s(480), bottom: s(self.bottom()) };
        paint.round(&card, 8, theme.card, theme.border);
        let rows = self.lines.iter().map(|(line, name)| {
            let off = if line.enabled() { "" } else { " (not ticked)" };
            (format!("{name}{off}"), line.port)
        });
        let rows = rows.chain([("All ticked connections, shared".into(), COMBINED)]);
        for (i, (name, port)) in rows.enumerate() {
            let top = s(PORTS_TOP + PORTS_ROW * i as i32);
            let area = RECT { left: s(34), top, right: s(466), bottom: top + s(PORTS_ROW) };
            if i > 0 {
                let line =
                    RECT { left: card.left + 1, right: card.right - 1, top, bottom: top + 1 };
                paint.fill(&line, theme.border);
            }
            let left = RECT { right: s(380), ..area };
            paint.line(&name, left, paint.fonts().normal, theme.text, DT_NOPREFIX);
            paint.line(&port.to_string(), area, paint.fonts().strong, theme.text, DT_RIGHT);
        }
    }
}

fn size(bytes: u64) -> String {
    match bytes {
        0..1_000_000 => format!("{} KB", bytes / 1000),
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        _ => format!("{:.2} GB", bytes as f64 / 1e9),
    }
}
