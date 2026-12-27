//! The dialogs that collect a change. They change nothing themselves.

use std::cell::{Cell, RefCell};

use netconf::settings::*;
use netconf::{Adapter, State, format_mac};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::SystemServices::SS_NOPREFIX;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::w;

use crate::dialog::{CANCEL, Dialog, Form, OK, Row, show};
use crate::look::theme;

/// Asks for IP and DNS settings. None when cancelled.
pub fn ask_ip(owner: HWND, adapter: &Adapter, settings: &Settings) -> Option<Vec<Edit>> {
    let title = format!("IP and DNS for {}", adapter.name);
    let mut fields: [String; 5] = Default::default();
    match &settings.ipv4 {
        Ipv4Setup::Manual { addresses, gateways } => {
            if let Some((ip, prefix)) = addresses.first() {
                fields[0] = ip.to_string();
                fields[1] = netconf::mask(*prefix).to_string();
            }
            fields[2] = gateways.first().map(|g| g.to_string()).unwrap_or_default();
        }
        Ipv4Setup::Automatic => {
            // Start from what the router gave, which is usually close.
            if let Some(a) = adapter.addresses.iter().find(|a| a.ip.is_ipv4()) {
                fields[0] = a.ip.to_string();
                fields[1] = netconf::mask(a.prefix).to_string();
            }
            let gateway = adapter.gateways.iter().find(|g| g.is_ipv4());
            fields[2] = gateway.map(|g| g.to_string()).unwrap_or_default();
        }
    }
    let servers = settings.dns4.iter().map(|d| d.to_string());
    let servers = servers.chain(settings.dns6.iter().map(|d| d.to_string()));
    for (field, server) in fields[3..].iter_mut().zip(servers) {
        *field = server;
    }
    let form = IpForm {
        title,
        manual_ip: settings.ipv4 != Ipv4Setup::Automatic,
        manual_dns: !settings.dns4.is_empty() || !settings.dns6.is_empty(),
        fields,
        edits: RefCell::default(),
    };
    show(owner, &form).then(|| form.edits.take())
}

struct IpForm {
    title: String,
    manual_ip: bool,
    manual_dns: bool,
    /// IP, mask, gateway and two DNS servers, as shown at the start.
    fields: [String; 5],
    edits: RefCell<Vec<Edit>>,
}

const IP_AUTO: u16 = 10;
const IP_MANUAL: u16 = 11;
const DNS_AUTO: u16 = 12;
const DNS_MANUAL: u16 = 13;
const FIELD: u16 = 20;

impl IpForm {
    fn update(&self, d: &Dialog) {
        for i in 0..5 {
            d.enable(FIELD + i, d.checked(if i < 3 { IP_MANUAL } else { DNS_MANUAL }));
        }
    }

    /// Leaves out what was not touched. That also protects extra addresses
    /// and servers, which this dialog has no room to show.
    fn collect(&self, d: &Dialog) -> Result<Vec<Edit>, String> {
        let text: Vec<_> = (0..5).map(|i| d.text(FIELD + i)).collect();
        let mut edits = Vec::new();
        let manual = d.checked(IP_MANUAL);
        if manual && (!self.manual_ip || text[..3] != self.fields[..3]) {
            edits.push(Edit::Ip(parse_ipv4(&text[0], &text[1], &text[2])?));
        } else if !manual && self.manual_ip {
            edits.push(Edit::Ip(Ipv4Setup::Automatic));
        }
        let manual = d.checked(DNS_MANUAL);
        if manual && (!self.manual_dns || text[3..] != self.fields[3..]) {
            edits.push(Edit::Dns(parse_dns(&text[3], &text[4])?));
        } else if !manual && self.manual_dns {
            edits.push(Edit::Dns(vec![]));
        }
        Ok(edits)
    }
}

impl Form for IpForm {
    fn shape(&self) -> (&str, i32, i32) {
        (&self.title, 440, 424)
    }

    fn init(&self, d: &Dialog) {
        d.heading("IP address", 0, [20, 14, 400, 28]);
        d.radio("&Automatic, from the router", IP_AUTO, true, !self.manual_ip, [20, 48, 220, 26]);
        d.radio("&Manual", IP_MANUAL, false, self.manual_ip, [250, 48, 150, 26]);
        d.heading("DNS servers", 0, [20, 208, 400, 28]);
        d.radio(
            "A&utomatic, from the router",
            DNS_AUTO,
            true,
            !self.manual_dns,
            [20, 242, 220, 26],
        );
        d.radio("Ma&nual", DNS_MANUAL, false, self.manual_dns, [250, 242, 150, 26]);
        let labels = ["IP address", "Subnet mask", "Gateway", "First server", "Second (optional)"];
        for (i, label) in labels.into_iter().enumerate() {
            let y = 82 + 38 * i as i32 + if i < 3 { 0 } else { 80 };
            d.label(label, [20, y + 6, 140, 22]);
            d.edit(&self.fields[i], FIELD + i as u16, [170, y, 250, 32]);
        }
        d.button("Apply", OK, [164, 374, 124, 32]);
        d.button("Cancel", CANCEL, [296, 374, 124, 32]);
        self.update(d);
    }

    fn command(&self, d: &Dialog, id: u16, _code: u32) {
        match id {
            IP_AUTO..=DNS_MANUAL => self.update(d),
            OK => match self.collect(d) {
                Ok(edits) => {
                    self.edits.replace(edits);
                    d.close(true);
                }
                Err(text) => d.complain(&text),
            },
            CANCEL => d.close(false),
            _ => {}
        }
    }
}

/// Asks for MTU, MAC and driver settings. None when cancelled.
pub fn ask_advanced(owner: HWND, adapter: &Adapter, settings: &Settings) -> Option<Vec<Edit>> {
    let mac = settings.setting(MAC_KEYWORD);
    let form = AdvancedForm {
        title: format!("Advanced settings for {}", adapter.name),
        mtu: settings.v4.as_ref().or(settings.v6.as_ref()).map(|f| f.mtu.to_string()),
        mac: mac.map(|s| match s.value.as_deref().map(parse_mac) {
            Some(Ok(mac)) => format_mac(&mac),
            _ => String::new(),
        }),
        current_mac: format_mac(&adapter.mac),
        rows: settings
            .driver
            .iter()
            .filter(|s| !s.keyword.eq_ignore_ascii_case(MAC_KEYWORD))
            .cloned()
            .collect(),
        settings,
        values: RefCell::default(),
        row: Cell::new(0),
        edits: RefCell::default(),
    };
    form.values.replace(form.rows.iter().map(|r| r.value.clone()).collect());
    show(owner, &form).then(|| form.edits.take())
}

struct AdvancedForm<'a> {
    title: String,
    /// None when the adapter has no such setting.
    mtu: Option<String>,
    mac: Option<String>,
    current_mac: String,
    rows: Vec<DriverSetting>,
    settings: &'a Settings,
    /// The chosen value of each row.
    values: RefCell<Vec<Option<String>>>,
    row: Cell<usize>,
    edits: RefCell<Vec<Edit>>,
}

const MTU: u16 = 10;
const MAC: u16 = 11;
const LIST: u16 = 12;
const CHOICE: u16 = 13;
const VALUE: u16 = 14;
const HINT: u16 = 15;
const CHOSEN: u16 = 16;

impl AdvancedForm<'_> {
    /// Shows the control that fits the selected row.
    fn select(&self, d: &Dialog, row: usize) {
        let Some(setting) = self.rows.get(row) else {
            return;
        };
        self.row.set(row);
        let value = self.values.borrow()[row].clone();
        d.set_text(CHOSEN, &setting.label);
        let choices = self.choices();
        d.reveal(CHOICE, !choices.is_empty());
        d.reveal(VALUE, choices.is_empty());
        let hint = match &setting.range {
            Range::Choice(_) => String::new(),
            Range::Number { min, max, .. } => format!("A number from {min} to {max}"),
            Range::Text => "Text".into(),
        };
        d.set_text(HINT, &hint);
        if choices.is_empty() {
            d.set_text(VALUE, value.as_deref().unwrap_or_default());
        } else {
            let place = choices.iter().position(|c| Some(&c.0) == value.as_ref());
            let labels = choices.iter().map(|c| c.1.clone());
            d.fill(CHOICE, labels, place.unwrap_or(usize::MAX));
        }
    }

    /// The values the selected setting can take, when it has a fixed set.
    fn choices(&self) -> &[(String, String)] {
        match self.rows.get(self.row.get()).map(|r| &r.range) {
            Some(Range::Choice(choices)) => choices,
            _ => &[],
        }
    }

    fn store(&self, d: &Dialog, value: String) {
        self.values.borrow_mut()[self.row.get()] = Some(value);
        d.redraw(LIST);
    }

    fn collect(&self, d: &Dialog) -> Result<Vec<Edit>, String> {
        let mut edits = Vec::new();
        let mtu = d.text(MTU);
        if self.mtu.as_ref().is_some_and(|old| *old != mtu) {
            edits.push(Edit::Mtu(mtu.trim().parse().map_err(|_| "Enter the MTU as a number.")?));
        }
        let mac = d.text(MAC);
        if self.mac.as_ref().is_some_and(|old| *old != mac) {
            edits.push(Edit::Mac(match mac.trim() {
                "" => None,
                mac => Some(parse_mac(mac)?),
            }));
        }
        for (row, value) in self.rows.iter().zip(self.values.borrow().iter()) {
            if let Some(value) = value.as_ref().filter(|_| row.value != *value) {
                edits.push(Edit::Driver(row.keyword.clone(), value.clone()));
            }
        }
        // Find mistakes now, before Windows asks for administrator rights.
        let mut trial = self.settings.clone();
        edits.iter().try_for_each(|e| trial.edit(e))?;
        Ok(edits)
    }
}

impl Form for AdvancedForm<'_> {
    fn shape(&self) -> (&str, i32, i32) {
        (&self.title, 760, 560)
    }

    fn init(&self, d: &Dialog) {
        d.label("MAC address", [20, 26, 100, 22]);
        d.edit(self.mac.as_deref().unwrap_or_default(), MAC, [124, 20, 180, 32]);
        d.enable(MAC, self.mac.is_some());
        let now = &self.current_mac;
        d.hint(
            &match self.mac {
                Some(_) => format!("Leave empty for the built-in address.\nIn use now: {now}"),
                None => format!("This driver can't change it.\nIn use now: {now}"),
            },
            [124, 58, 260, 44],
        );
        d.label("MTU", [440, 26, 60, 22]);
        d.edit(self.mtu.as_deref().unwrap_or_default(), MTU, [500, 20, 100, 32]);
        d.enable(MTU, self.mtu.is_some());
        let most = self.settings.link_mtu;
        d.hint(&format!("From 576 to {most}. {most} suits nearly everyone."), [500, 58, 240, 44]);

        d.heading("Driver settings", 0, [20, 112, 300, 28]);
        d.list("Driver settings", LIST, 30, [20, 148, 440, 340]);
        d.add(w!("STATIC"), "", SS_NOPREFIX, CHOSEN, [480, 150, 260, 22]);
        d.list("Values", CHOICE, 30, [480, 178, 260, 310]);
        d.edit("", VALUE, [480, 178, 260, 32]);
        d.add(w!("STATIC"), "", SS_NOPREFIX, HINT, [480, 218, 260, 22]);
        d.fill(LIST, self.rows.iter().map(|r| r.label.clone()), 0);
        if self.rows.is_empty() {
            d.reveal(CHOICE, false);
            d.reveal(VALUE, false);
            d.set_text(CHOSEN, "This driver has no settings.");
        }
        self.select(d, 0);
        d.button("Apply", OK, [484, 512, 124, 32]);
        d.button("Cancel", CANCEL, [616, 512, 124, 32]);
    }

    fn command(&self, d: &Dialog, id: u16, code: u32) {
        match id {
            LIST if code == LBN_SELCHANGE => {
                if let Some(row) = d.selected(LIST) {
                    self.select(d, row);
                }
            }
            CHOICE if code == LBN_SELCHANGE => {
                let value = d.selected(CHOICE).and_then(|i| self.choices().get(i));
                if let Some((value, _)) = value {
                    self.store(d, value.clone());
                }
            }
            VALUE if code == EN_CHANGE && self.choices().is_empty() => {
                let text = d.text(VALUE);
                if !text.is_empty() {
                    self.store(d, text);
                }
            }
            OK => match self.collect(d) {
                Ok(edits) => {
                    self.edits.replace(edits);
                    d.close(true);
                }
                Err(text) => d.complain(&text),
            },
            CANCEL => d.close(false),
            _ => {}
        }
    }

    fn row(&self, row: &Row) {
        let color = row.text_color();
        if row.list == CHOICE {
            if let Some((value, label)) = self.choices().get(row.index) {
                let values = self.values.borrow();
                if values[self.row.get()].as_ref() == Some(value) {
                    let middle = (row.area.top + row.area.bottom) / 2;
                    row.paint.tick(row.area.left + row.paint.scale(16), middle, theme().accent);
                }
                row.cell(label, 32, 260, color);
            }
            return;
        }
        let Some(setting) = self.rows.get(row.index) else {
            return;
        };
        let value = &self.values.borrow()[row.index];
        row.cell(&setting.label, 12, 250, color);
        // A new value stands out until it is applied.
        let soft = if row.selected { color } else { theme().dim };
        let color = if *value == setting.value { soft } else { theme().accent };
        row.cell(&setting.show(value.as_deref()), 258, 418, color);
    }
}

/// Asks for the order, given the adapters in their current one. The result is
/// empty when Windows should choose, and None when cancelled.
pub fn ask_order(owner: HWND, adapters: Vec<Adapter>) -> Option<Vec<String>> {
    let form = OrderForm { adapters: RefCell::new(adapters) };
    show(owner, &form).then(|| form.adapters.take().into_iter().map(|a| a.id).collect())
}

struct OrderForm {
    adapters: RefCell<Vec<Adapter>>,
}

const UP: u16 = 13;
const DOWN: u16 = 14;
const AUTOMATIC: u16 = 15;

impl OrderForm {
    fn refill(&self, d: &Dialog, selected: usize) {
        d.fill(LIST, self.adapters.borrow().iter().map(|a| a.name.clone()), selected);
        self.update(d);
    }

    fn update(&self, d: &Dialog) {
        let place = d.selected(LIST);
        d.enable(UP, place.is_some_and(|p| p > 0));
        d.enable(DOWN, place.is_some_and(|p| p + 1 < self.adapters.borrow().len()));
    }

    fn step(&self, d: &Dialog, by: isize) {
        let Some(from) = d.selected(LIST) else {
            return;
        };
        let to = from.saturating_add_signed(by);
        if to < self.adapters.borrow().len() {
            self.adapters.borrow_mut().swap(from, to);
            self.refill(d, to);
        }
    }
}

impl Form for OrderForm {
    fn shape(&self) -> (&str, i32, i32) {
        ("Adapter order", 520, 396)
    }

    fn init(&self, d: &Dialog) {
        d.heading("Which adapter comes first?", 0, [20, 14, 480, 28]);
        d.hint(
            "Windows uses the first connected adapter in this list for the internet, and the next \
             one when it loses its connection.",
            [20, 46, 480, 44],
        );
        d.list("Adapters", LIST, 40, [20, 98, 344, 230]);
        d.button("Move &up", UP, [376, 98, 124, 32]);
        d.button("Move &down", DOWN, [376, 138, 124, 32]);
        d.button("&Let Windows choose", AUTOMATIC, [20, 348, 170, 32]);
        d.button("Apply", OK, [244, 348, 124, 32]);
        d.button("Cancel", CANCEL, [376, 348, 124, 32]);
        self.refill(d, 0);
    }

    fn command(&self, d: &Dialog, id: u16, code: u32) {
        match id {
            LIST if code == LBN_SELCHANGE => self.update(d),
            UP => self.step(d, -1),
            DOWN => self.step(d, 1),
            AUTOMATIC => {
                self.adapters.borrow_mut().clear();
                d.close(true);
            }
            OK => d.close(true),
            CANCEL => d.close(false),
            _ => {}
        }
    }

    fn row(&self, row: &Row) {
        let adapters = self.adapters.borrow();
        let Some(adapter) = adapters.get(row.index) else {
            return;
        };
        let soft = if row.selected { row.text_color() } else { theme().dim };
        row.cell(&(row.index + 1).to_string(), 14, 36, soft);
        row.cell(&adapter.name, 38, 210, row.text_color());
        let on = adapter.state == State::Connected;
        row.cell(&adapter.state.label(), 216, 340, if on { theme().good } else { soft });
    }
}

/// Shows how each gaming setting is rated. True when the person wants the rest
/// improved too.
pub fn ask_gaming(owner: HWND, adapter: &Adapter, checks: &[Check]) -> bool {
    let bad = checks.iter().filter(|c| !c.good).count();
    let (heading, text) = if checks.is_empty() {
        (
            "Nothing to improve here".to_string(),
            "This adapter's driver has none of the settings that matter for gaming.",
        )
    } else if bad == 0 {
        ("Ready for gaming".to_string(), "Every setting is already at its best value.")
    } else {
        (
            format!("{} of {} settings are already good", checks.len() - bad, checks.len()),
            "Apply changes only the ones marked Improve. The connection may drop for a few seconds, \
             then you see the ping before and after, and can undo it.",
        )
    };
    let title = format!("Gaming check for {}", adapter.name);
    show(owner, &GamingForm { title, heading, text, checks, improve: bad > 0 })
}

struct GamingForm<'a> {
    title: String,
    heading: String,
    text: &'static str,
    checks: &'a [Check],
    improve: bool,
}

const WHY: u16 = 10;

impl GamingForm<'_> {
    fn list_height(&self) -> i32 {
        32 * self.checks.len().min(10) as i32
    }

    fn explain(&self, d: &Dialog) {
        if let Some(check) = d.selected(LIST).and_then(|i| self.checks.get(i)) {
            d.set_text(WHY, check.why);
        }
    }
}

impl Form for GamingForm<'_> {
    fn shape(&self) -> (&str, i32, i32) {
        let list = if self.checks.is_empty() { 0 } else { self.list_height() + 88 };
        (&self.title, 600, 158 + list)
    }

    fn init(&self, d: &Dialog) {
        d.heading(&self.heading, 0, [20, 14, 560, 28]);
        d.hint(self.text, [20, 46, 560, 44]);
        let mut y = 98;
        if !self.checks.is_empty() {
            for (title, x) in [("Setting", 32), ("Now", 274), ("Best", 384), ("Rating", 494)] {
                d.hint(title, [x, y, 100, 22]);
            }
            let height = self.list_height();
            d.list("Gaming settings", LIST, 32, [20, y + 24, 560, height]);
            d.add(w!("STATIC"), "", SS_NOPREFIX, WHY, [20, y + 34 + height, 560, 44]);
            d.fill(LIST, self.checks.iter().map(|c| c.label.clone()), 0);
            self.explain(d);
            y += height + 88;
        }
        if self.improve {
            d.button("Apply", OK, [324, y + 12, 124, 32]);
        }
        d.button(if self.improve { "Cancel" } else { "Close" }, CANCEL, [456, y + 12, 124, 32]);
    }

    fn command(&self, d: &Dialog, id: u16, code: u32) {
        match id {
            LIST if code == LBN_SELCHANGE => self.explain(d),
            OK if self.improve => d.close(true),
            CANCEL => d.close(false),
            _ => {}
        }
    }

    fn row(&self, row: &Row) {
        let Some(check) = self.checks.get(row.index) else {
            return;
        };
        let theme = theme();
        let color = row.text_color();
        let (rating, tone) =
            if check.good { ("Good", theme.good) } else { ("Improve", theme.warn) };
        row.cell(&check.label, 12, 248, color);
        row.cell(&check.now, 254, 358, if check.good { color } else { tone });
        row.cell(&check.best, 364, 468, color);
        row.cell(rating, 474, 556, tone);
    }
}
