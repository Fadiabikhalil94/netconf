//! The main window: the adapters on the left, the selected one on the right.

use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::c_void;
use std::mem::zeroed;
use std::ptr::{null, null_mut};

use netconf::settings::{Check, Command, Target, change, check_gaming, describe, is_on};
use netconf::system::read_settings;
use netconf::{Adapter, State, Watcher, adapters, format_speed, setup, to_wide, winproxy};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::SystemServices::{SS_CENTERIMAGE, SS_ENDELLIPSIS, SS_NOPREFIX};
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::{PCWSTR, w};

use crate::cards::{Card, card_height, draw_card};
use crate::connections::Connections;
use crate::dialog::{Row, ask, draw_row, tell};
use crate::forms::{ask_advanced, ask_gaming, ask_ip, ask_order};
use crate::helper::{self, FAILED, KEPT, REFUSED, UNCHANGED, UNDONE};
use crate::installer;
use crate::look::*;

pub const CLASS: PCWSTR = w!("NetconfWindow");

const ID_ADAPTERS: usize = 1;
const ID_NOTICE: usize = 2;
const ID_IP: usize = 10;
const ID_GAMING: usize = 11;
const ID_ADVANCED: usize = 12;
const ID_RESTART: usize = 13;
const ID_POWER: usize = 14;
const ID_RESET: usize = 15;
const ID_COPY: usize = 16;
const ID_ORDER: usize = 20;
const ID_CONNECTIONS: usize = 21;
const ID_INSTALL: usize = 22;
const TIMER_REFRESH: usize = 1;
const TIMER_BUSY: usize = 2;
const TIMER_NOTICE: usize = 3;
const WM_NETWORK_CHANGED: u32 = WM_APP;
const WM_HELPER_STARTED: u32 = WM_APP + 1;
/// Carries the exit code of the administrator copy.
const WM_HELPER_DONE: u32 = WM_APP + 2;
/// In place of an exit code, when the copy could not start.
const NO_START: u32 = 100;
/// Closes the app without a question, because it is being updated or removed.
pub const WM_LEAVE: u32 = WM_APP + 3;

/// These act on the selected adapter.
const ACTIONS: [(usize, PCWSTR); 7] = [
    (ID_IP, w!("&IP and DNS")),
    (ID_GAMING, w!("&Gaming check")),
    (ID_ADVANCED, w!("&Advanced")),
    (ID_RESTART, w!("Re&start")),
    (ID_POWER, w!("&Turn off")),
    (ID_RESET, w!("R&eset")),
    (ID_COPY, w!("&Copy details")),
];
/// The last one is only there while this copy can be installed.
const GENERAL: [(usize, PCWSTR); 3] = [
    (ID_ORDER, w!("Adapter &order")),
    (ID_CONNECTIONS, w!("Use se&veral connections")),
    (ID_INSTALL, w!("I&nstall this app")),
];

// Sizes at 100% scaling.
const SIDE: i32 = 272;
/// Room for the name of the maker, below the buttons on the left.
const CREDIT: i32 = 44;
const MARGIN: i32 = 24;
const BUTTON: i32 = 34;
const GAP: i32 = 8;
const ACTIONS_TOP: i32 = 92;
const NOTICE: i32 = 42;
const ADAPTER_ROW: i32 = 62;
const CARD_GAP: i32 = 16;

/// The strip above the cards that says what is going on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Notice {
    None,
    Busy,
    Good,
    Plain,
    Bad,
}

struct App {
    window: HWND,
    list: HWND,
    notice_text: HWND,
    /// Holds the cards, and scrolls when they don't fit.
    pane: HWND,
    actions: [HWND; 7],
    general: [HWND; 3],
    installable: Cell<bool>,
    /// The running command is the installation.
    installing: Cell<bool>,
    /// The app goes on in the installed copy once this window is gone.
    moving: Cell<bool>,
    adapters: RefCell<Vec<Adapter>>,
    selected: RefCell<String>,
    checks: RefCell<Vec<Check>>,
    notice: Cell<Notice>,
    /// Top of the notice, which moves when the buttons wrap.
    notice_top: Cell<i32>,
    /// What to say when the running command works out.
    success: RefCell<String>,
    scroll: Cell<i32>,
    connections: Connections,
}

thread_local! {
    static APP: OnceCell<App> = const { OnceCell::new() };
}

/// `welcome` says that the app was just installed.
pub fn run(welcome: bool) {
    unsafe {
        // A second copy could not share the connections, so show the first one.
        let first = FindWindowW(CLASS, null());
        if !first.is_null() {
            if IsIconic(first) != 0 {
                ShowWindow(first, SW_RESTORE);
            }
            SetForegroundWindow(first);
            return;
        }
        // In case an earlier run ended without cleaning up.
        _ = winproxy::restore();
        let instance = GetModuleHandleW(null());
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_STANDARD_CLASSES,
        });

        // Windows' own network icon, so the .exe carries none.
        let mut icon = SHSTOCKICONINFO { cbSize: size_of::<SHSTOCKICONINFO>() as u32, ..zeroed() };
        SHGetStockIconInfo(SIID_MYNETWORK, SHGSI_ICON, &mut icon);

        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hIcon: icon.hIcon,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: CLASS,
            ..zeroed()
        };
        RegisterClassW(&class);
        let pane = WNDCLASSW { lpfnWndProc: Some(pane_proc), lpszClassName: PANE_CLASS, ..class };
        RegisterClassW(&pane);
        let window = CreateWindowExW(
            0,
            CLASS,
            w!("Network adapters"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if window.is_null() {
            return;
        }

        let app = App::new(window, instance);
        app.set_style();
        app.set_fonts();
        APP.with(|cell| _ = cell.set(app));
        // The first size depends on the scaling of the screen it landed on.
        with_app(|app| {
            let (w, h) = (app.scale(1100), app.scale(720));
            SetWindowPos(window, null_mut(), 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER);
            app.reload(true);
        });
        ShowWindow(window, SW_SHOWDEFAULT);
        with_app(|app| {
            SetFocus(app.list);
            if welcome {
                let text = "Installed. Netconf is in the Start menu now, so you can delete the \
                            file you downloaded.";
                app.notify(Notice::Good, text);
            }
        });

        let watcher = Watcher::new(network_changed, window);
        let mut message = zeroed();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            if message.message == WM_KEYDOWN && message.wParam == VK_F5 as usize {
                with_app(|app| app.reload(true));
            } else if IsDialogMessageW(window, &message) == 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        drop(watcher);
        if with_app(|app| app.moving.get()).unwrap_or(false) {
            installer::open_installed();
        }
    }
}

/// Runs on a Windows worker thread.
unsafe fn network_changed(window: *const c_void) {
    unsafe { PostMessageW(window.cast_mut(), WM_NETWORK_CHANGED, 0, 0) };
}

fn with_app<R>(action: impl FnOnce(&App) -> R) -> Option<R> {
    APP.with(|app| app.get().map(action))
}

unsafe extern "system" fn window_proc(
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_SIZE if wparam != SIZE_MINIMIZED as usize => _ = with_app(App::layout),
            WM_GETMINMAXINFO => {
                let scale = |v: i32| v * GetDpiForWindow(window) as i32 / 96;
                (*(lparam as *mut MINMAXINFO)).ptMinTrackSize =
                    POINT { x: scale(720), y: scale(500) };
            }
            WM_DPICHANGED => {
                let r = &*(lparam as *const RECT);
                let (w, h) = (r.right - r.left, r.bottom - r.top);
                with_app(App::set_fonts);
                SetWindowPos(window, null_mut(), r.left, r.top, w, h, SWP_NOZORDER);
                with_app(App::layout);
            }
            // Windows changed its colors, among other things.
            WM_SETTINGCHANGE | WM_SYSCOLORCHANGE => {
                update_theme();
                with_app(App::set_style);
                let all = RDW_INVALIDATE | RDW_ALLCHILDREN;
                RedrawWindow(window, null(), null_mut(), all);
            }
            WM_ERASEBKGND => return 1,
            WM_PAINT => {
                let mut paint = zeroed();
                let dc = BeginPaint(window, &mut paint);
                with_app(|app| app.paint(dc, paint.rcPaint));
                EndPaint(window, &paint);
            }
            WM_DRAWITEM => {
                let item = &*(lparam as *const DRAWITEMSTRUCT);
                with_app(|app| {
                    draw_row(item, app.dpi(), theme().side, |row| app.draw_adapter(row))
                });
                return 1;
            }
            WM_CTLCOLORLISTBOX => return brush(wparam as HDC, theme().side) as LRESULT,
            WM_CTLCOLORSTATIC => {
                let dc = wparam as HDC;
                SetTextColor(dc, theme().text);
                SetBkColor(dc, theme().card);
                return brush(dc, theme().card) as LRESULT;
            }
            WM_NOTIFY => {
                let header = &*(lparam as *const NMHDR);
                if header.code == NM_CUSTOMDRAW {
                    let side = header.idFrom >= ID_ORDER;
                    let around = if side { theme().side } else { theme().window };
                    let draw = &*(lparam as *const NMCUSTOMDRAW);
                    return draw_button(draw, around, false, GetDpiForWindow(window)) as LRESULT;
                }
            }
            WM_COMMAND => match wparam & 0xffff {
                ID_ADAPTERS if (wparam >> 16) as u32 == LBN_SELCHANGE => {
                    _ = with_app(App::selection_changed);
                }
                ID_COPY => _ = with_app(App::copy_details),
                ID_ORDER => _ = with_app(App::order),
                ID_CONNECTIONS => {
                    with_app(|app| {
                        app.connections.show(window);
                        app.update_buttons();
                    });
                }
                ID_INSTALL => _ = with_app(App::install),
                id @ ID_IP..=ID_RESET => _ = with_app(|app| app.act(id)),
                _ => {}
            },
            // Over the sidebar and the header the wheel scrolls the cards too.
            WM_MOUSEWHEEL => _ = with_app(|app| SendMessageW(app.pane, msg, wparam, lparam)),
            // One change arrives as a burst of messages, so wait for it to end.
            WM_NETWORK_CHANGED => _ = SetTimer(window, TIMER_REFRESH, 300, None),
            WM_TIMER => match wparam {
                TIMER_BUSY => _ = with_app(App::redraw_notice),
                TIMER_NOTICE => _ = with_app(|app| app.notify(Notice::None, "")),
                _ => {
                    KillTimer(window, TIMER_REFRESH);
                    with_app(|app| app.reload(false));
                }
            },
            WM_HELPER_STARTED => {
                with_app(|app| {
                    let text = if app.installing.get() {
                        "Installing\u{2026}"
                    } else {
                        "Applying the change. Its window shows each step."
                    };
                    app.notify(Notice::Busy, text);
                });
            }
            WM_HELPER_DONE => _ = with_app(|app| app.helper_done(wparam as u32, lparam as i32)),
            WM_CLOSE => {
                let text = "Closing the app also turns off \"Use several connections\". Downloads \
                            that use it now will stop.";
                if !with_app(|app| app.connections.running()).unwrap_or(false)
                    || ask(window, "Close the app?", text, "Close it")
                {
                    if let Some(Err(text)) = with_app(|app| app.connections.stop()) {
                        tell(window, "That didn't work", &text);
                    }
                    DestroyWindow(window);
                }
            }
            WM_LEAVE => {
                with_app(|app| app.connections.stop());
                DestroyWindow(window);
            }
            // Windows is about to shut down or sign out.
            WM_ENDSESSION if wparam != 0 => _ = with_app(|app| app.connections.stop()),
            WM_DESTROY => PostQuitMessage(0),
            _ => return DefWindowProcW(window, msg, wparam, lparam),
        }
        0
    }
}

const PANE_CLASS: PCWSTR = w!("NetconfCards");

unsafe extern "system" fn pane_proc(
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => return 1,
            WM_PAINT => {
                let mut paint = zeroed();
                let dc = BeginPaint(window, &mut paint);
                with_app(|app| app.paint_cards(dc));
                EndPaint(window, &paint);
            }
            WM_SETFOCUS | WM_KILLFOCUS => _ = InvalidateRect(window, null(), 0),
            WM_LBUTTONDOWN => _ = SetFocus(window),
            WM_GETDLGCODE => return DLGC_WANTARROWS as LRESULT,
            WM_MOUSEWHEEL => {
                let turned = (wparam >> 16) as i16 as i32;
                with_app(|app| app.scroll_by(-app.scale(turned * 72 / WHEEL_DELTA as i32)));
            }
            WM_KEYDOWN => {
                with_app(|app| {
                    let page = app.page().bottom * 9 / 10;
                    match wparam as u16 {
                        VK_UP => app.scroll_by(-app.scale(40)),
                        VK_DOWN => app.scroll_by(app.scale(40)),
                        VK_PRIOR => app.scroll_by(-page),
                        VK_NEXT => app.scroll_by(page),
                        VK_HOME => app.scroll_by(-app.scroll.get()),
                        VK_END => app.scroll_by(i32::MAX / 2),
                        _ => {}
                    }
                });
            }
            WM_VSCROLL => {
                with_app(|app| {
                    let page = app.page().bottom * 9 / 10;
                    match (wparam & 0xffff) as i32 {
                        SB_LINEUP => app.scroll_by(-app.scale(40)),
                        SB_LINEDOWN => app.scroll_by(app.scale(40)),
                        SB_PAGEUP => app.scroll_by(-page),
                        SB_PAGEDOWN => app.scroll_by(page),
                        SB_THUMBTRACK | SB_THUMBPOSITION => {
                            let mut info = SCROLLINFO {
                                cbSize: size_of::<SCROLLINFO>() as u32,
                                fMask: SIF_TRACKPOS,
                                ..zeroed()
                            };
                            GetScrollInfo(window, SB_VERT, &mut info);
                            app.scroll_by(info.nTrackPos - app.scroll.get());
                        }
                        _ => {}
                    }
                });
            }
            _ => return DefWindowProcW(window, msg, wparam, lparam),
        }
        0
    }
}

impl App {
    unsafe fn new(window: HWND, instance: HINSTANCE) -> App {
        let child = |class: PCWSTR, text: PCWSTR, style: u32, id: usize| unsafe {
            let style = WS_CHILD | WS_VISIBLE | style;
            let id = id as HMENU;
            CreateWindowExW(0, class, text, style, 0, 0, 0, 0, window, id, instance, null())
        };
        let button = |(id, text)| child(w!("BUTTON"), text, WS_TABSTOP, id);
        let list = LBS_OWNERDRAWFIXED | LBS_HASSTRINGS | LBS_NOTIFY | LBS_NOINTEGRALHEIGHT;
        let list = WS_TABSTOP | WS_VSCROLL | list as u32;
        let line = SS_CENTERIMAGE | SS_ENDELLIPSIS | SS_NOPREFIX;
        // Creation order is also the Tab order.
        App {
            window,
            list: child(w!("LISTBOX"), w!("Adapters"), list, ID_ADAPTERS),
            general: GENERAL.map(button),
            installable: Cell::new(!setup::is_installed_copy() && setup::installed().is_none()),
            installing: Cell::new(false),
            moving: Cell::new(false),
            actions: ACTIONS.map(button),
            notice_text: child(w!("STATIC"), w!(""), line, ID_NOTICE),
            pane: child(PANE_CLASS, w!("Details"), WS_VSCROLL, 0),
            adapters: RefCell::default(),
            selected: RefCell::default(),
            checks: RefCell::default(),
            notice: Cell::new(Notice::None),
            notice_top: Cell::new(0),
            success: RefCell::default(),
            scroll: Cell::new(0),
            connections: Connections::default(),
        }
    }

    fn dpi(&self) -> u32 {
        unsafe { GetDpiForWindow(self.window) }
    }

    fn scale(&self, value: i32) -> i32 {
        value * self.dpi() as i32 / 96
    }

    fn set_style(&self) {
        style_window(self.window);
        style_control(self.list);
        style_control(self.pane);
    }

    fn set_fonts(&self) {
        let font = fonts(self.dpi()).normal as WPARAM;
        let buttons = self.actions.iter().chain(&self.general);
        unsafe {
            for child in [self.list, self.notice_text].iter().chain(buttons) {
                SendMessageW(*child, WM_SETFONT, font, 1);
            }
            let row = self.scale(ADAPTER_ROW) as LPARAM;
            SendMessageW(self.list, LB_SETITEMHEIGHT, 0, row);
        }
    }

    /// Measures or draws without waiting for a paint message.
    fn with_painter<R>(&self, action: impl FnOnce(&Painter) -> R) -> R {
        unsafe {
            let dc = GetDC(self.window);
            let result = action(&Painter::new(dc, self.dpi()));
            ReleaseDC(self.window, dc);
            result
        }
    }

    fn shown_general(&self) -> &[HWND] {
        &self.general[..if self.installable.get() { 3 } else { 2 }]
    }

    fn layout(&self) {
        let s = |v| self.scale(v);
        let area = client(self.window);
        let place = |child, x, y, w: i32, h: i32| unsafe {
            MoveWindow(child, x, y, w.max(0), h.max(0), 1);
        };

        let (side, edge) = (s(SIDE), s(16));
        let step = s(BUTTON + GAP);
        let mut y = area.bottom - s(CREDIT) + s(GAP) - step * self.shown_general().len() as i32;
        place(self.list, 0, s(56), side - 1, y - s(12) - s(56));
        unsafe {
            ShowWindow(self.general[2], if self.installable.get() { SW_SHOWNA } else { SW_HIDE })
        };
        for button in self.shown_general() {
            place(*button, edge, y, side - 2 * edge, s(BUTTON));
            y += step;
        }

        // The buttons are as wide as their text, and wrap when needed.
        let (left, right) = (side + s(MARGIN), area.right - s(MARGIN));
        let (mut x, mut y) = (left, s(ACTIONS_TOP));
        for button in self.actions {
            let text = window_text(button).replace('&', "");
            let font = fonts(self.dpi()).normal;
            let width = self.with_painter(|p| p.measure(&text, font, i32::MAX / 2).0) + s(32);
            if x > left && x + width > right {
                x = left;
                y += step;
            }
            place(button, x, y, width, s(BUTTON));
            x += width + s(GAP);
        }
        y += step + s(8);

        self.notice_top.set(y);
        let shown = self.notice.get() != Notice::None;
        let inset = s(34);
        place(
            self.notice_text,
            left + inset,
            y + s(8),
            right - left - inset - s(12),
            s(NOTICE - 16),
        );
        unsafe { ShowWindow(self.notice_text, if shown { SW_SHOWNA } else { SW_HIDE }) };
        if shown {
            y += s(NOTICE) + s(12);
        }
        place(self.pane, side, y, area.right - side, area.bottom - y);
        self.update_scroll();
        unsafe { InvalidateRect(self.window, null(), 0) };
    }

    /// The part of the cards that is in view.
    fn page(&self) -> RECT {
        client(self.pane)
    }

    fn update_scroll(&self) {
        let update = || {
            let page = self.page();
            let height = self.with_painter(|p| self.flow(p, page.right, false));
            let last = (height - page.bottom).max(0);
            self.scroll.set(self.scroll.get().clamp(0, last));
            let info = SCROLLINFO {
                cbSize: size_of::<SCROLLINFO>() as u32,
                fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
                nMin: 0,
                nMax: height - 1,
                nPage: page.bottom.max(0) as u32,
                nPos: self.scroll.get(),
                nTrackPos: 0,
            };
            unsafe {
                SetScrollInfo(self.pane, SB_VERT, &info, 1);
                // The Tab key stops here only when there is something to scroll.
                let style = GetWindowLongPtrW(self.pane, GWL_STYLE) as u32 & !WS_TABSTOP;
                let stop = if last > 0 { WS_TABSTOP } else { 0 };
                SetWindowLongPtrW(self.pane, GWL_STYLE, (style | stop) as isize);
            }
            page.right != self.page().right
        };
        // The scroll bar takes some width, which can change the height.
        if update() {
            update();
        }
        unsafe { InvalidateRect(self.pane, null(), 0) };
    }

    fn scroll_by(&self, distance: i32) {
        let before = self.scroll.get();
        self.scroll.set(before.saturating_add(distance).max(0));
        self.update_scroll();
    }

    fn paint(&self, dc: HDC, part: RECT) {
        let area = client(self.window);
        let buffer = Buffer::new(dc, part, self.dpi());
        let paint = &buffer.paint;
        let theme = theme();
        let s = |v| paint.scale(v);
        paint.fill(&area, theme.window);
        let side = s(SIDE);
        paint.fill(&RECT { right: side, ..area }, theme.side);
        paint.fill(&RECT { left: side - 1, right: side, ..area }, theme.border);
        let heading = RECT { left: s(18), top: s(12), right: side, bottom: s(48) };
        paint.line("Adapters", heading, paint.fonts().strong, theme.dim, DT_NOPREFIX);
        let credit = concat!("Version ", env!("CARGO_PKG_VERSION"), ", by Fadi Abi Khalil");
        let line =
            RECT { left: 0, top: area.bottom - s(34), right: side, bottom: area.bottom - s(12) };
        paint.line(credit, line, paint.fonts().normal, theme.dim, DT_CENTER);

        let (left, right) = (side + s(MARGIN), area.right - s(MARGIN));
        let title = RECT { left, top: s(16), right, bottom: s(48) };
        let Some(adapter) = self.selected() else {
            paint.line("No network adapters found", title, paint.fonts().title, theme.text, 0);
            return;
        };
        paint.line(&adapter.name, title, paint.fonts().title, theme.text, DT_NOPREFIX);
        let status = status(&adapter);
        let (width, _) = paint.measure(&status, paint.fonts().normal, right - left);
        let line = RECT { left: left + s(14), top: s(52), right, bottom: s(76) };
        let tone = tone(&adapter);
        paint.dot(left + s(4), s(64), 4, tone);
        paint.line(&status, line, paint.fonts().normal, theme.text, DT_NOPREFIX);
        let line = RECT { left: line.left + width + s(14), ..line };
        paint.line(&adapter.description, line, paint.fonts().normal, theme.dim, DT_NOPREFIX);

        let color = match self.notice.get() {
            Notice::None => return,
            Notice::Busy => theme.accent,
            Notice::Good => theme.good,
            Notice::Plain => theme.dim,
            Notice::Bad => theme.bad,
        };
        let top = self.notice_top.get();
        let strip = RECT { left, top, right, bottom: top + s(NOTICE) };
        paint.round(&strip, 6, theme.card, theme.border);
        let (x, y) = (left + s(18), top + s(NOTICE) / 2);
        if self.notice.get() == Notice::Good {
            paint.tick(x, y, color);
        } else {
            paint.dot(x, y, 4, color);
        }
        if self.notice.get() == Notice::Busy {
            let bar = RECT {
                left: left + s(6),
                top: strip.bottom - s(4),
                right: right - s(6),
                bottom: strip.bottom - s(1),
            };
            paint.busy_bar(&bar, unsafe { GetTickCount64() }.into());
        }
    }

    fn redraw_notice(&self) {
        let top = self.notice_top.get();
        let bottom = top + self.scale(NOTICE);
        let strip = RECT { left: self.scale(SIDE), top, right: client(self.window).right, bottom };
        unsafe { InvalidateRect(self.window, &strip, 0) };
    }

    /// Shows or hides the strip above the cards.
    fn notify(&self, notice: Notice, text: &str) {
        self.notice.set(notice);
        unsafe {
            SetWindowTextW(self.notice_text, to_wide(text).as_ptr());
            KillTimer(self.window, TIMER_NOTICE);
            KillTimer(self.window, TIMER_BUSY);
            match notice {
                Notice::Busy => _ = SetTimer(self.window, TIMER_BUSY, 30, None),
                Notice::Good | Notice::Plain => {
                    _ = SetTimer(self.window, TIMER_NOTICE, 8000, None);
                }
                // A failure stays until the next action.
                Notice::Bad | Notice::None => {}
            }
        }
        self.layout();
        self.update_buttons();
    }

    fn busy(&self) -> bool {
        self.notice.get() == Notice::Busy
    }

    fn draw_adapter(&self, row: &Row) {
        let adapters = self.adapters.borrow();
        let Some(adapter) = adapters.get(row.index) else {
            return;
        };
        let (paint, area) = (row.paint, row.area);
        let s = |v| paint.scale(v);
        let left = area.left + s(36);
        let right = area.right - s(12);
        let first = RECT { left, top: area.top + s(9), right, bottom: area.top + s(31) };
        let second = RECT { left, top: area.top + s(31), right, bottom: area.top + s(52) };
        paint.dot(area.left + s(22), (first.top + first.bottom) / 2 + 1, 4, tone(adapter));
        paint.line(&adapter.name, first, paint.fonts().strong, row.text_color(), DT_NOPREFIX);
        let text = match adapter.ipv4() {
            Some(ip) if adapter.state == State::Connected => format!("Connected, {ip}"),
            _ => adapter.state.label(),
        };
        let soft = if row.selected { row.text_color() } else { theme().dim };
        paint.line(&text, second, paint.fonts().normal, soft, DT_NOPREFIX);
    }

    fn cards(&self) -> Vec<Card> {
        let Some(adapter) = self.selected() else {
            return Vec::new();
        };
        let theme = theme();
        let mut connection = Card::new("Connection");
        let mut hardware = Card::new("Hardware");
        let mut target = &mut connection;
        for (label, value) in adapter.details() {
            match label {
                // The header has these.
                "Name" | "Device" | "Status" | "Speed" => continue,
                // Continues the row above.
                "" => {}
                "MAC address" | "MTU" | "Driver version" | "Driver date" | "Driver provider" => {
                    target = &mut hardware;
                }
                _ => target = &mut connection,
            }
            let value = if label == "Priority" { self.priority(&adapter) } else { value };
            // On a line of its own, the mask never wraps.
            match value.strip_suffix(')').and_then(|v| v.split_once(" (mask ")) {
                Some((ip, mask)) => {
                    target.row(label, ip.into());
                    target.row("Subnet mask", mask.into());
                }
                None => target.row(label, value),
            }
        }
        if connection.rows.is_empty() {
            connection.note = "Turn the adapter on to see its connection.".into();
        } else if adapter.state != State::Connected && adapter.ipv4().is_none() {
            connection.note = "Not connected, so it has no address now.".into();
        }

        let mut gaming = Card::new("Gaming check");
        let checks = self.checks.borrow();
        for check in checks.iter() {
            let tone = if check.good { theme.good } else { theme.warn };
            let rating = if check.good { "Good" } else { "Improve" };
            gaming.rated(&check.label, check.now.clone(), rating, tone);
        }
        let bad = checks.iter().filter(|c| !c.good).count();
        gaming.note = if !is_on(&adapter) {
            "Turn the adapter on to check it.".into()
        } else if checks.is_empty() {
            "This adapter's driver has none of the settings that matter for gaming.".into()
        } else if bad == 0 {
            "Ready for gaming. Every setting is at its best value.".into()
        } else {
            format!("{bad} to improve. Press Gaming check to see why, and to apply.")
        };
        [connection, gaming, hardware]
            .into_iter()
            .filter(|c| !c.rows.is_empty() || !c.note.is_empty())
            .collect()
    }

    /// The place in the adapter order, in words.
    fn priority(&self, adapter: &Adapter) -> String {
        let adapters = self.adapters.borrow();
        let used = || adapters.iter().filter(|a| is_on(a) && a.metric.is_some());
        let place = 1 + used().filter(|a| a.metric < adapter.metric).count();
        let metric = adapter.metric.unwrap_or_default();
        format!("Number {place} of {} (metric {metric})", used().count())
    }

    /// Lays the cards out in columns, and returns the height they need.
    fn flow(&self, paint: &Painter, width: i32, draw: bool) -> i32 {
        let s = |v| paint.scale(v);
        let cards = self.cards();
        let (margin, gap) = (s(MARGIN), s(CARD_GAP));
        let inner = width - 2 * margin;
        let count = ((inner + gap) / (s(340) + gap)).clamp(1, cards.len().max(1) as i32);
        let each = ((inner - gap * (count - 1)) / count).min(s(640));
        let mut bottoms = vec![s(4); count as usize];
        for card in &cards {
            // Each card goes to the column that is shortest so far.
            let column = (0..bottoms.len()).min_by_key(|i| bottoms[*i]).unwrap_or(0);
            let height = card_height(paint, card, each);
            if draw {
                let left = margin + column as i32 * (each + gap);
                let top = bottoms[column] - self.scroll.get();
                draw_card(
                    paint,
                    card,
                    RECT { left, top, right: left + each, bottom: top + height },
                );
            }
            bottoms[column] += height + gap;
        }
        bottoms.into_iter().max().unwrap_or(0) + s(8)
    }

    fn paint_cards(&self, dc: HDC) {
        let page = self.page();
        let buffer = Buffer::new(dc, page, self.dpi());
        buffer.paint.fill(&page, theme().window);
        self.flow(&buffer.paint, page.right, true);
        let scrolls = self.flow(&buffer.paint, page.right, false) > page.bottom;
        if scrolls && unsafe { GetFocus() } == self.pane {
            // Shows that the arrow keys scroll here.
            let edge = RECT { right: buffer.paint.scale(3), ..page };
            buffer.paint.fill(&edge, theme().accent);
        }
    }

    /// Reads the adapters again. `all` also reads settings that can change
    /// without Windows saying so.
    fn reload(&self, all: bool) {
        let found = match adapters() {
            Ok(found) => found,
            Err(error) => {
                self.notify(Notice::Bad, &format!("Could not read the adapters: {error}"));
                return;
            }
        };
        self.connections.update(&found);
        if *self.adapters.borrow() == found && !all {
            return;
        }
        let names = |list: &[Adapter]| list.iter().map(|a| a.name.clone()).collect::<Vec<_>>();
        let new = names(&found);
        let refill = new != names(&self.adapters.borrow());
        let row = found.iter().position(|a| a.id == *self.selected.borrow()).unwrap_or(0);
        self.adapters.replace(found);
        unsafe {
            if refill {
                // The names are what a screen reader reads.
                SendMessageW(self.list, LB_RESETCONTENT, 0, 0);
                for name in &new {
                    SendMessageW(self.list, LB_ADDSTRING, 0, to_wide(name).as_ptr() as LPARAM);
                }
            }
            SendMessageW(self.list, LB_SETCURSEL, row, 0);
            InvalidateRect(self.list, null(), 0);
        }
        self.select(row);
    }

    fn selection_changed(&self) {
        let row = unsafe { SendMessageW(self.list, LB_GETCURSEL, 0, 0) };
        if let Ok(row) = usize::try_from(row) {
            self.scroll.set(0);
            self.select(row);
        }
    }

    fn select(&self, row: usize) {
        let adapter = self.adapters.borrow().get(row).cloned();
        self.checks.replace(match &adapter {
            Some(adapter) if is_on(adapter) => check_gaming(&adapter.id, &self.targets()),
            _ => Vec::new(),
        });
        self.selected.replace(adapter.map(|a| a.id).unwrap_or_default());
        self.update_buttons();
        self.layout();
    }

    fn selected(&self) -> Option<Adapter> {
        let id = self.selected.borrow();
        self.adapters.borrow().iter().find(|a| a.id == *id).cloned()
    }

    fn update_buttons(&self) {
        let adapter = self.selected();
        let on = adapter.as_ref().is_some_and(is_on);
        let off = adapter.as_ref().is_some_and(|a| a.state == State::Disabled);
        let free = !self.busy();
        for ((id, _), button) in ACTIONS.iter().zip(self.actions) {
            let usable = match *id {
                ID_COPY => adapter.is_some(),
                ID_POWER => free && (on || off),
                _ => free && on,
            };
            unsafe { EnableWindow(button, usable as i32) };
        }
        for button in [self.general[0], self.general[2]] {
            unsafe { EnableWindow(button, free as i32) };
        }
        let power = if off { "&Turn on" } else { "&Turn off" };
        let running = self.connections.running();
        let several = if running { "Se&veral connections: on" } else { "Use se&veral connections" };
        for (button, text) in [(self.actions[4], power), (self.general[1], several)] {
            if window_text(button) != text {
                unsafe { SetWindowTextW(button, to_wide(text).as_ptr()) };
            }
        }
    }

    /// Runs one of the buttons that act on the selected adapter.
    fn act(&self, button: usize) {
        let Some(adapter) = self.selected() else {
            return;
        };
        let id = adapter.id.clone();
        let command = match button {
            ID_POWER if adapter.state == State::Disabled => Command::TurnOn(id),
            ID_POWER => Command::TurnOff(id),
            ID_RESTART => Command::Restart(id),
            ID_IP | ID_ADVANCED => {
                let settings = read_settings(&adapter);
                let ask = if button == ID_IP { ask_ip } else { ask_advanced };
                match ask(self.window, &adapter, &settings) {
                    Some(edits) if !edits.is_empty() => Command::Set(id, edits),
                    Some(_) => return self.notify(Notice::Plain, "You didn't change anything."),
                    None => return,
                }
            }
            ID_GAMING => Command::Gaming(id),
            _ => Command::Reset(id),
        };
        let agreed = match &command {
            Command::Gaming(id) => {
                ask_gaming(self.window, &adapter, &check_gaming(id, &self.targets()))
            }
            Command::Reset(_) => self.agree_to_reset(&adapter, &command),
            _ => true,
        };
        if agreed {
            let name = &adapter.name;
            let success = match &command {
                Command::TurnOn(_) => format!("{name} is turned on."),
                Command::TurnOff(_) => format!("{name} is turned off."),
                Command::Restart(_) => format!("{name} has restarted."),
                Command::Gaming(_) => format!("{name} now uses the best gaming settings."),
                Command::Reset(_) => format!("{name} is back to the default settings."),
                _ => format!("The changes to {name} are applied."),
            };
            self.change(command, success);
        }
    }

    /// Every adapter that is on, with its settings.
    fn targets(&self) -> Vec<Target> {
        let adapters = self.adapters.borrow();
        let on = adapters.iter().filter(|a| is_on(a));
        on.map(|a| Target::new(a.clone(), read_settings(a))).collect()
    }

    /// Shows what a reset would change, and asks whether to go on.
    fn agree_to_reset(&self, adapter: &Adapter, command: &Command) -> bool {
        let mut all = self.targets();
        if let Err(text) = change(command, &mut all) {
            tell(self.window, "This adapter can't be reset", &text);
            return false;
        }
        let lines = describe(&all);
        if lines.is_empty() {
            tell(
                self.window,
                "Nothing to reset",
                "This adapter already uses the default settings.",
            );
            return false;
        }
        let text = format!(
            "This will change:\n{}\n\nWrite down any address you want to keep. The adapter may \
             restart, which cuts the connection for a few seconds.",
            lines.join("\n")
        );
        ask(self.window, &format!("Reset {}?", adapter.name), &text, "Reset")
    }

    fn order(&self) {
        let mut adapters: Vec<_> =
            self.adapters.borrow().iter().filter(|a| is_on(a)).cloned().collect();
        adapters.sort_by_key(|a| a.metric.unwrap_or(u32::MAX));
        if let Some(ids) = ask_order(self.window, adapters) {
            self.change(Command::Order(ids), "The new adapter order is in use.".into());
        }
    }

    fn install(&self) {
        if let Some(args) = installer::ask_install(self.window) {
            self.installing.set(true);
            self.start(args, "Installed. Next time, open Netconf from the Start menu.".into());
        }
    }

    fn change(&self, command: Command, success: String) {
        self.installing.set(false);
        let args = [helper::FLAG.to_string()].into_iter().chain(command.to_args()).collect();
        self.start(args, success);
    }

    /// Starts the administrator copy of the app. That happens on another
    /// thread, so this window stays alive during the Windows prompt.
    fn start(&self, args: Vec<String>, success: String) {
        // The network can change while a dialog is open, but never run two.
        if self.busy() {
            return;
        }
        self.success.replace(success);
        self.notify(Notice::Busy, "Waiting for your permission in the Windows prompt\u{2026}");
        let window = self.window as usize;
        std::thread::spawn(move || {
            let post = |msg, wparam: u32, lparam: i32| unsafe {
                PostMessageW(window as HWND, msg, wparam as WPARAM, lparam as LPARAM);
            };
            let started = || post(WM_HELPER_STARTED, 0, 0);
            match helper::run_as_admin(window as HWND, &args, started) {
                Ok(code) => post(WM_HELPER_DONE, code, 0),
                Err(e) => post(WM_HELPER_DONE, NO_START, e.raw_os_error().unwrap_or(0)),
            }
        });
    }

    fn helper_done(&self, code: u32, error: i32) {
        self.reload(true);
        let success = self.success.take();
        if self.installing.get() {
            self.installable.set(code != KEPT);
            if code == KEPT && !self.connections.running() {
                self.moving.set(true);
                unsafe { DestroyWindow(self.window) };
                return;
            }
            self.installing.set(false);
        }
        match code {
            KEPT => self.notify(Notice::Good, &success),
            UNDONE => self.notify(Notice::Plain, "Undone. Your old settings are back."),
            UNCHANGED => self.notify(Notice::Plain, "Nothing needed to change."),
            REFUSED => {
                self.notify(Notice::Plain, "Windows didn't get your permission. Nothing changed.");
            }
            NO_START => {
                let error = std::io::Error::from_raw_os_error(error);
                let text = format!("Could not start with administrator rights: {error}");
                self.notify(Notice::Bad, &text);
            }
            FAILED => self.notify(Notice::Bad, "The change didn't work."),
            _ => self.notify(Notice::Bad, "The change stopped before it was finished."),
        }
        // The buttons on the left may have moved.
        let all = RDW_INVALIDATE | RDW_ALLCHILDREN;
        unsafe { RedrawWindow(self.window, null(), null_mut(), all) };
    }

    fn copy_details(&self) {
        let Some(adapter) = self.selected() else {
            return;
        };
        let text: String = adapter
            .details()
            .iter()
            .map(|(label, value)| format!("{label}\t{value}\r\n"))
            .collect();
        let copied = set_clipboard(self.window, &to_wide(&text));
        // Never replace the news about a change that is still running.
        if self.busy() {
            return;
        }
        if copied {
            self.notify(Notice::Good, "Details copied.");
        } else {
            self.notify(Notice::Bad, "Could not copy the details.");
        }
    }
}

fn status(adapter: &Adapter) -> String {
    let label = adapter.state.label();
    match adapter.speed {
        Some(speed) if adapter.state == State::Connected => {
            format!("{label} at {}", format_speed(speed))
        }
        _ => label,
    }
}

fn tone(adapter: &Adapter) -> Color {
    match adapter.state {
        State::Connected => theme().good,
        State::Problem(_) => theme().bad,
        _ => theme().dim,
    }
}

fn client(window: HWND) -> RECT {
    unsafe {
        let mut area = zeroed();
        GetClientRect(window, &mut area);
        area
    }
}

fn window_text(window: HWND) -> String {
    let mut text = [0u16; 128];
    let length = unsafe { GetWindowTextW(window, text.as_mut_ptr(), text.len() as i32) };
    String::from_utf16_lossy(&text[..length as usize])
}

fn set_clipboard(window: HWND, text: &[u16]) -> bool {
    unsafe {
        if OpenClipboard(window) == 0 {
            return false;
        }
        EmptyClipboard();
        let memory = GlobalAlloc(GMEM_MOVEABLE, size_of_val(text));
        let target = GlobalLock(memory).cast::<u16>();
        let mut copied = false;
        if !target.is_null() {
            target.copy_from_nonoverlapping(text.as_ptr(), text.len());
            GlobalUnlock(memory);
            // On success the clipboard owns the memory.
            copied = !SetClipboardData(CF_UNICODETEXT as u32, memory).is_null();
        }
        if !copied {
            GlobalFree(memory);
        }
        CloseClipboard();
        copied
    }
}
