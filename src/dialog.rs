//! Dialogs built in code, in the look of the main window.

use std::mem::zeroed;
use std::ptr::{null, null_mut};

use netconf::to_wide;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemServices::SS_NOPREFIX;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::{PCWSTR, w};

use crate::look::{
    Buffer, Painter, brush, draw_button, fonts, set_icon, style_control, style_window, theme,
};

pub const OK: u16 = IDOK as u16;
pub const CANCEL: u16 = IDCANCEL as u16;
/// Text in the softer color. Such labels need no id of their own.
pub const DIM: u16 = 99;

/// What one kind of dialog does. Ids below 99 are free for its controls.
pub trait Form {
    /// Title, width and height, at 100% scaling.
    fn shape(&self) -> (&str, i32, i32);
    fn init(&self, dialog: &Dialog);
    /// A button was pressed or a control changed. `code` says how.
    fn command(&self, dialog: &Dialog, id: u16, code: u32);
    fn timer(&self, _dialog: &Dialog) {}
    /// Draws one row of a list. The background is already there.
    fn row(&self, _row: &Row) {}
    /// Draws on the dialog itself, below the controls.
    fn paint(&self, _dialog: &Dialog, _paint: &Painter) {}
}

/// A list row to draw.
pub struct Row<'a> {
    pub list: u16,
    pub index: usize,
    pub area: RECT,
    pub paint: &'a Painter,
    pub selected: bool,
}

impl Row<'_> {
    pub fn text_color(&self) -> u32 {
        if self.selected { theme().on_selected } else { theme().text }
    }

    /// Writes one column. Positions are from the left, at 100% scaling.
    pub fn cell(&self, text: &str, from: i32, to: i32, color: u32) {
        let area = RECT {
            left: self.area.left + self.paint.scale(from),
            right: (self.area.left + self.paint.scale(to)).min(self.area.right),
            ..self.area
        };
        self.paint.line(text, area, self.paint.fonts().normal, color, DT_NOPREFIX);
    }
}

pub struct Dialog {
    pub window: HWND,
    pub dpi: u32,
}

/// Shows a form and waits until it closes. True when it ended with OK.
pub fn show(owner: HWND, form: &dyn Form) -> bool {
    // An empty template: class, title and menu are all zero, and the controls
    // are added once the scaling is known.
    #[repr(C, align(4))]
    struct Template(DLGTEMPLATE, [u16; 3]);
    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN | DS_MODALFRAME as u32;
    let template = Template(DLGTEMPLATE { style, ..unsafe { zeroed() } }, [0; 3]);
    let form: *const &dyn Form = &form;
    unsafe {
        let instance = GetModuleHandleW(null());
        DialogBoxIndirectParamW(instance, &template.0, owner, Some(procedure), form as LPARAM)
            == IDOK as isize
    }
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    unsafe {
        if message == WM_INITDIALOG {
            SetWindowLongPtrW(window, GWLP_USERDATA, lparam);
        }
        // Safety: `show` keeps the form alive until the dialog is gone.
        let form = GetWindowLongPtrW(window, GWLP_USERDATA) as *const &dyn Form;
        let Some(form) = form.as_ref() else {
            return 0;
        };
        let dialog = Dialog { window, dpi: GetDpiForWindow(window) };
        match message {
            WM_INITDIALOG => {
                style_window(window);
                // For the taskbar, where a dialog without an owner shows up.
                set_icon(window, dialog.dpi, false);
                dialog.place(form);
                form.init(&dialog);
            }
            WM_COMMAND => {
                let code = (wparam >> 16) as u32 & 0xffff;
                if lparam != 0 && matches!(code, EN_SETFOCUS | EN_KILLFOCUS) {
                    // The frame around the text box shows the focus.
                    InvalidateRect(window, null(), 0);
                }
                form.command(&dialog, wparam as u16, code);
            }
            WM_TIMER => form.timer(&dialog),
            WM_ERASEBKGND => {}
            WM_PAINT => dialog.draw(*form),
            WM_DRAWITEM => {
                draw_row(&*(lparam as *const DRAWITEMSTRUCT), dialog.dpi, theme().card, |r| {
                    form.row(r)
                });
            }
            WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                let theme = theme();
                let dc = wparam as HDC;
                let boxed = matches!(message, WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX);
                let back = if boxed { theme.card } else { theme.window };
                let dim = GetDlgCtrlID(lparam as HWND) == DIM.into();
                SetTextColor(dc, if dim { theme.dim } else { theme.text });
                SetBkColor(dc, back);
                // These return their brush directly, unlike other messages.
                return brush(dc, back) as isize;
            }
            WM_NOTIFY if (*(lparam as *const NMHDR)).code == NM_CUSTOMDRAW => {
                let draw = &*(lparam as *const NMCUSTOMDRAW);
                let primary = draw.hdr.idFrom == OK.into();
                // Check boxes stand on cards.
                let style = GetWindowLongPtrW(draw.hdr.hwndFrom, GWL_STYLE) as i32;
                let on_card = style & BS_TYPEMASK == BS_AUTOCHECKBOX;
                let around = if on_card { theme().card } else { theme().window };
                let result = draw_button(draw, around, primary, dialog.dpi);
                SetWindowLongPtrW(window, DWLP_MSGRESULT as i32, result as isize);
            }
            _ => return 0,
        }
        1
    }
}

/// Prepares a list row and lets `draw` fill it.
pub fn draw_row(item: &DRAWITEMSTRUCT, dpi: u32, back: u32, draw: impl FnOnce(&Row)) {
    let theme = theme();
    let buffer = Buffer::new(item.hDC, item.rcItem, dpi);
    buffer.paint.fill(&item.rcItem, back);
    if item.itemID == u32::MAX {
        return;
    }
    let selected = item.itemState & ODS_SELECTED != 0;
    if selected {
        buffer.paint.fill(&item.rcItem, theme.selected);
        // Shows which list the arrow keys move in.
        if unsafe { GetFocus() } == item.hwndItem {
            let right = item.rcItem.left + buffer.paint.scale(3);
            buffer.paint.fill(&RECT { right, ..item.rcItem }, theme.accent);
        }
    }
    draw(&Row {
        list: item.CtlID as u16,
        index: item.itemID as usize,
        area: item.rcItem,
        paint: &buffer.paint,
        selected,
    });
}

impl Dialog {
    fn place(&self, form: &&dyn Form) {
        let (title, width, height) = form.shape();
        unsafe {
            SetWindowTextW(self.window, to_wide(title).as_ptr());
            let mut frame =
                RECT { left: 0, top: 0, right: self.scale(width), bottom: self.scale(height) };
            let style = GetWindowLongPtrW(self.window, GWL_STYLE) as u32;
            let extended = GetWindowLongPtrW(self.window, GWL_EXSTYLE) as u32;
            AdjustWindowRectExForDpi(&mut frame, style, 0, extended, self.dpi);
            let (w, h) = (frame.right - frame.left, frame.bottom - frame.top);

            // Centered on the app, or on the screen, and always in view. The
            // administrator copy has no owner, so it looks for the main window.
            let mut around = GetWindow(self.window, GW_OWNER);
            if around.is_null() {
                around = FindWindowW(crate::window::CLASS, null());
            }
            let near = if around.is_null() { self.window } else { around };
            let mut screen = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..zeroed() };
            GetMonitorInfoW(MonitorFromWindow(near, MONITOR_DEFAULTTONEAREST), &mut screen);
            let screen = screen.rcWork;
            let mut center = screen;
            if !around.is_null() && IsIconic(around) == 0 {
                GetWindowRect(around, &mut center);
            }
            let x = (center.left + center.right - w) / 2;
            let y = (center.top + center.bottom - h) / 2;
            let x = x.min(screen.right - w).max(screen.left);
            let y = y.min(screen.bottom - h).max(screen.top);
            SetWindowPos(self.window, null_mut(), x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    /// Paints the background, the frames around boxes, and the form's own part.
    fn draw(&self, form: &dyn Form) {
        unsafe {
            let mut paint = zeroed();
            let dc = BeginPaint(self.window, &mut paint);
            let mut area = zeroed();
            GetClientRect(self.window, &mut area);
            {
                let buffer = Buffer::new(dc, paint.rcPaint, self.dpi);
                let theme = theme();
                buffer.paint.fill(&area, theme.window);
                let mut child = GetWindow(self.window, GW_CHILD);
                while !child.is_null() {
                    let mut class = [0u16; 16];
                    let length = GetClassNameW(child, class.as_mut_ptr(), class.len() as i32);
                    let class = String::from_utf16_lossy(&class[..length as usize]);
                    let style = GetWindowLongPtrW(child, GWL_STYLE) as u32;
                    let edit = class == "Edit" && style & ES_READONLY as u32 == 0;
                    if style & WS_VISIBLE != 0 && (edit || class == "ListBox") {
                        let mut frame = zeroed();
                        GetWindowRect(child, &mut frame);
                        MapWindowPoints(null_mut(), self.window, (&raw mut frame).cast(), 2);
                        let (x, y) = if edit { EDIT_INSET } else { (1, 1) };
                        frame.left -= self.scale(x);
                        frame.right += self.scale(x);
                        frame.top -= self.scale(y);
                        frame.bottom += self.scale(y);
                        let focus = edit && GetFocus() == child;
                        let border = if focus { theme.accent } else { theme.border };
                        let on = style & WS_DISABLED == 0;
                        let inside = if on { theme.card } else { theme.window };
                        buffer.paint.round(&frame, if edit { 4 } else { 2 }, inside, border);
                    }
                    child = GetWindow(child, GW_HWNDNEXT);
                }
                form.paint(self, &buffer.paint);
            }
            EndPaint(self.window, &paint);
        }
    }

    pub fn scale(&self, value: i32) -> i32 {
        value * self.dpi as i32 / 96
    }

    /// Adds a control. The rectangle is x, y, width and height at 100% scaling.
    pub fn add(&self, class: PCWSTR, text: &str, style: u32, id: u16, at: [i32; 4]) -> HWND {
        let [x, y, w, h] = at.map(|v| self.scale(v));
        let style = WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS | style;
        unsafe {
            let (text, id) = (to_wide(text), id as usize as HMENU);
            let (owner, instance) = (self.window, GetModuleHandleW(null()));
            let text = text.as_ptr();
            let control =
                CreateWindowExW(0, class, text, style, x, y, w, h, owner, id, instance, null());
            SendMessageW(control, WM_SETFONT, fonts(self.dpi).normal as WPARAM, 0);
            control
        }
    }

    pub fn label(&self, text: &str, at: [i32; 4]) -> HWND {
        self.add(w!("STATIC"), text, SS_NOPREFIX, 0, at)
    }

    pub fn hint(&self, text: &str, at: [i32; 4]) {
        self.add(w!("STATIC"), text, SS_NOPREFIX, DIM, at);
    }

    pub fn heading(&self, text: &str, id: u16, at: [i32; 4]) {
        let label = self.add(w!("STATIC"), text, SS_NOPREFIX, id, at);
        unsafe { SendMessageW(label, WM_SETFONT, fonts(self.dpi).title as WPARAM, 0) };
    }

    pub fn edit(&self, text: &str, id: u16, at: [i32; 4]) {
        let [x, y, w, h] = at;
        let (dx, dy) = EDIT_INSET;
        let style = WS_TABSTOP | ES_AUTOHSCROLL as u32;
        self.add(w!("EDIT"), text, style, id, [x + dx, y + dy, w - 2 * dx, h - 2 * dy]);
    }

    /// Text that can be selected, and scrolls when there is too much of it.
    pub fn text_area(&self, text: &str, id: u16, at: [i32; 4]) {
        let style = (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32 | WS_VSCROLL;
        let area = self.add(w!("EDIT"), "", style, id, at);
        style_control(area);
        // Lines the text up with the heading above it.
        self.send(id, EM_SETMARGINS, (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize, 0);
        self.set_area(id, text);
    }

    pub fn set_area(&self, id: u16, text: &str) {
        self.set_text(id, &text.replace('\n', "\r\n"));
        unsafe {
            let mut area = zeroed();
            GetClientRect(self.item(id), &mut area);
            let dc = GetDC(self.window);
            let paint = Painter::new(dc, self.dpi);
            let (_, line) = paint.measure("X", paint.fonts().normal, 100);
            ReleaseDC(self.window, dc);
            let lines = self.send(id, EM_GETLINECOUNT, 0, 0) as i32;
            ShowScrollBar(self.item(id), SB_VERT, (lines * line > area.bottom) as i32);
        }
    }

    /// A list that the form draws row by row. The texts are for screen readers.
    pub fn list(&self, name: &str, id: u16, height: i32, at: [i32; 4]) {
        let kind = LBS_OWNERDRAWFIXED | LBS_HASSTRINGS | LBS_NOTIFY | LBS_NOINTEGRALHEIGHT;
        let list = self.add(w!("LISTBOX"), name, WS_TABSTOP | WS_VSCROLL | kind as u32, id, at);
        style_control(list);
        self.send(id, LB_SETITEMHEIGHT, 0, self.scale(height) as isize);
    }

    /// Such a list reports TOGGLED when a row is clicked, or the space bar is
    /// pressed on it.
    pub fn toggle_list(&self, name: &str, id: u16, height: i32, at: [i32; 4]) {
        self.list(name, id, height, at);
        unsafe { SetWindowSubclass(self.item(id), Some(toggle_procedure), 1, 0) };
    }

    pub fn fill(&self, id: u16, rows: impl IntoIterator<Item = String>, selected: usize) {
        self.send(id, WM_SETREDRAW, 0, 0);
        self.send(id, LB_RESETCONTENT, 0, 0);
        for row in rows {
            self.send(id, LB_ADDSTRING, 0, to_wide(&row).as_ptr() as isize);
        }
        self.send(id, LB_SETCURSEL, selected, 0);
        self.send(id, WM_SETREDRAW, 1, 0);
        self.redraw(id);
    }

    pub fn redraw(&self, id: u16) {
        unsafe { InvalidateRect(self.item(id), null(), 0) };
    }

    pub fn selected(&self, id: u16) -> Option<usize> {
        usize::try_from(self.send(id, LB_GETCURSEL, 0, 0)).ok()
    }

    pub fn button(&self, text: &str, id: u16, at: [i32; 4]) {
        let kind = if id == OK { BS_DEFPUSHBUTTON } else { BS_PUSHBUTTON };
        self.add(w!("BUTTON"), text, WS_TABSTOP | kind as u32, id, at);
    }

    /// The first of a group starts it. The arrow keys move within the group.
    pub fn radio(&self, text: &str, id: u16, first: bool, on: bool, at: [i32; 4]) {
        let group = if first { WS_GROUP | WS_TABSTOP } else { 0 };
        self.add(w!("BUTTON"), text, BS_AUTORADIOBUTTON as u32 | group, id, at);
        self.send(id, BM_SETCHECK, on as usize, 0);
    }

    /// Belongs on a card that the form paints.
    pub fn check(&self, text: &str, id: u16, on: bool, at: [i32; 4]) {
        self.add(w!("BUTTON"), text, WS_TABSTOP | BS_AUTOCHECKBOX as u32, id, at);
        self.send(id, BM_SETCHECK, on as usize, 0);
    }

    pub fn item(&self, id: u16) -> HWND {
        unsafe { GetDlgItem(self.window, id.into()) }
    }

    pub fn checked(&self, id: u16) -> bool {
        unsafe { IsDlgButtonChecked(self.window, id.into()) == BST_CHECKED }
    }

    pub fn enable(&self, id: u16, on: bool) {
        unsafe {
            EnableWindow(self.item(id), on as i32);
            InvalidateRect(self.window, null(), 0);
        }
    }

    pub fn reveal(&self, id: u16, on: bool) {
        unsafe {
            ShowWindow(self.item(id), if on { SW_SHOW } else { SW_HIDE });
            InvalidateRect(self.window, null(), 0);
        }
    }

    pub fn text(&self, id: u16) -> String {
        let mut text = [0u16; 512];
        let length = unsafe { GetWindowTextW(self.item(id), text.as_mut_ptr(), text.len() as i32) };
        String::from_utf16_lossy(&text[..length as usize])
    }

    pub fn set_text(&self, id: u16, text: &str) {
        unsafe { SetWindowTextW(self.item(id), to_wide(text).as_ptr()) };
    }

    pub fn send(&self, id: u16, message: u32, wparam: usize, lparam: isize) -> isize {
        unsafe { SendMessageW(self.item(id), message, wparam, lparam) }
    }

    /// Calls the form's `timer` again and again.
    pub fn tick(&self, milliseconds: u32) {
        unsafe { SetTimer(self.window, 1, milliseconds, None) };
    }

    pub fn close(&self, ok: bool) {
        unsafe { EndDialog(self.window, if ok { IDOK } else { IDCANCEL } as isize) };
    }

    pub fn complain(&self, text: &str) {
        tell(self.window, "Please check this", text);
    }
}

/// A code for `Form::command` that Windows itself doesn't use.
pub const TOGGLED: u32 = 100;

unsafe extern "system" fn toggle_procedure(
    list: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    unsafe {
        let result = DefSubclassProc(list, message, wparam, lparam);
        let hit = match message {
            WM_CHAR => wparam == usize::from(b' '),
            // The upper half says whether the point is below the last row.
            WM_LBUTTONUP => SendMessageW(list, LB_ITEMFROMPOINT, 0, lparam) >> 16 == 0,
            _ => false,
        };
        if hit && SendMessageW(list, LB_GETCURSEL, 0, 0) >= 0 {
            let id = GetDlgCtrlID(list) as usize & 0xffff;
            let wparam = id | (TOGGLED as usize) << 16;
            SendMessageW(GetParent(list), WM_COMMAND, wparam, list as LPARAM);
        }
        result
    }
}

/// Room between the frame of a text box and its text.
const EDIT_INSET: (i32, i32) = (8, 5);

/// Shows a message with one button.
pub fn tell(owner: HWND, title: &str, text: &str) {
    show(owner, &Message { title, text, yes: None });
}

/// Asks a question. `yes` is the text of the button that means yes.
pub fn ask(owner: HWND, title: &str, text: &str, yes: &str) -> bool {
    show(owner, &Message { title, text, yes: Some(yes) })
}

struct Message<'a> {
    title: &'a str,
    text: &'a str,
    yes: Option<&'a str>,
}

const TEXT: u16 = 10;

impl Message<'_> {
    fn text_height(&self) -> i32 {
        let lines = self.text.lines().map(|l| 1 + l.chars().count() as i32 / 62).sum::<i32>();
        (20 * lines).clamp(40, 340)
    }
}

impl Form for Message<'_> {
    fn shape(&self) -> (&str, i32, i32) {
        ("Network adapters", 480, 132 + self.text_height())
    }

    fn init(&self, d: &Dialog) {
        let height = self.text_height();
        d.heading(self.title, 0, [20, 16, 440, 30]);
        d.text_area(self.text, TEXT, [20, 54, 440, height]);
        let y = 80 + height;
        match self.yes {
            Some(yes) => {
                d.button(yes, OK, [204, y, 124, 32]);
                d.button("Cancel", CANCEL, [336, y, 124, 32]);
            }
            None => d.button("Close", OK, [336, y, 124, 32]),
        }
    }

    fn command(&self, d: &Dialog, id: u16, _code: u32) {
        if id == OK || id == CANCEL {
            d.close(id == OK);
        }
    }
}
