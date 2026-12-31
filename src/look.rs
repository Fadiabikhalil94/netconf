//! Colors, fonts and drawing. Follows the light, dark or high contrast mode
//! that Windows is set to.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::mem::zeroed;
use std::ptr::{null, null_mut};

use netconf::to_wide;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Graphics::GdiPlus::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::UI::Accessibility::*;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::{GetSystemMetricsForDpi, SystemParametersInfoForDpi};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::{PCWSTR, w};

pub type Color = COLORREF;

#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub window: Color,
    pub side: Color,
    pub card: Color,
    pub border: Color,
    pub text: Color,
    pub dim: Color,
    pub accent: Color,
    pub on_accent: Color,
    pub good: Color,
    pub warn: Color,
    pub bad: Color,
    pub hover: Color,
    pub pressed: Color,
    /// Background of the selected row, and the text on it.
    pub selected: Color,
    pub on_selected: Color,
}

/// Turns 0xRRGGBB into the order Windows uses.
const fn rgb(value: u32) -> Color {
    (value & 0xff) << 16 | value & 0xff00 | value >> 16
}

const LIGHT: Theme = Theme {
    dark: false,
    window: rgb(0xf7f7f8),
    side: rgb(0xececef),
    card: rgb(0xffffff),
    border: rgb(0xd5d5da),
    text: rgb(0x1a1a1c),
    dim: rgb(0x5d5d66),
    accent: rgb(0x0b62c4),
    on_accent: rgb(0xffffff),
    good: rgb(0x0f7038),
    warn: rgb(0x8f5200),
    bad: rgb(0xb3261e),
    hover: rgb(0xf0f0f3),
    pressed: rgb(0xe4e4e9),
    selected: rgb(0xd6e6f9),
    on_selected: rgb(0x1a1a1c),
};

const DARK: Theme = Theme {
    dark: true,
    window: rgb(0x1e1f22),
    side: rgb(0x17181a),
    card: rgb(0x2a2b2f),
    border: rgb(0x43454b),
    text: rgb(0xf1f1f3),
    dim: rgb(0xa9abb3),
    accent: rgb(0x6db0ff),
    on_accent: rgb(0x0a1a2b),
    good: rgb(0x6fd08c),
    warn: rgb(0xf2b95c),
    bad: rgb(0xff8a80),
    hover: rgb(0x35373c),
    pressed: rgb(0x404248),
    selected: rgb(0x263a52),
    on_selected: rgb(0xf1f1f3),
};

fn high_contrast() -> Option<Theme> {
    unsafe {
        let mut mode =
            HIGHCONTRASTW { cbSize: size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
        let size = mode.cbSize;
        SystemParametersInfoW(SPI_GETHIGHCONTRAST, size, (&raw mut mode).cast(), 0);
        if mode.dwFlags & HCF_HIGHCONTRASTON == 0 {
            return None;
        }
        let (back, text) = (GetSysColor(COLOR_WINDOW), GetSysColor(COLOR_WINDOWTEXT));
        let (mark, on_mark) = (GetSysColor(COLOR_HIGHLIGHT), GetSysColor(COLOR_HIGHLIGHTTEXT));
        Some(Theme {
            dark: false,
            window: back,
            side: back,
            card: back,
            border: text,
            text,
            dim: text,
            accent: mark,
            on_accent: on_mark,
            good: text,
            warn: text,
            bad: text,
            hover: back,
            pressed: back,
            selected: mark,
            on_selected: on_mark,
        })
    }
}

fn wants_dark() -> bool {
    let mut light = 1u32;
    let mut size = 4;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut light).cast(),
            &mut size,
        );
    }
    light == 0
}

#[derive(Clone, Copy)]
pub struct Fonts {
    pub normal: HFONT,
    pub strong: HFONT,
    pub title: HFONT,
}

thread_local! {
    static THEME: Cell<Theme> = const { Cell::new(LIGHT) };
    /// One set per scaling, kept for as long as the app runs.
    static FONTS: RefCell<Vec<(u32, Fonts)>> = const { RefCell::new(Vec::new()) };
}

pub fn theme() -> Theme {
    THEME.get()
}

/// Call once at the start, and again when Windows changes its colors.
pub fn update_theme() {
    THEME.set(high_contrast().unwrap_or(if wants_dark() { DARK } else { LIGHT }));
}

pub fn start_drawing() {
    let input = GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
    let mut token = 0;
    // If this fails, only the rounded shapes are missing.
    unsafe { GdiplusStartup(&mut token, &input, null_mut()) };
}

pub fn fonts(dpi: u32) -> Fonts {
    if let Some(found) = FONTS.with_borrow(|all| all.iter().find(|f| f.0 == dpi).map(|f| f.1)) {
        return found;
    }
    let made = unsafe {
        let size = size_of::<NONCLIENTMETRICSW>() as u32;
        let mut metrics = NONCLIENTMETRICSW { cbSize: size, ..zeroed() };
        let target = (&raw mut metrics).cast();
        SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS, size, target, 0, dpi);
        let mut font = metrics.lfMessageFont;
        // One step up from the tiny classic size, as current Windows apps use.
        font.lfHeight = font.lfHeight * 14 / 12;
        let normal = CreateFontIndirectW(&font);
        font.lfWeight = FW_SEMIBOLD as i32;
        let strong = CreateFontIndirectW(&font);
        font.lfHeight = font.lfHeight * 10 / 7;
        Fonts { normal, strong, title: CreateFontIndirectW(&font) }
    };
    FONTS.with_borrow_mut(|all| all.push((dpi, made)));
    made
}

/// Gives a window and its scroll bars the right shade.
pub fn style_window(window: HWND) {
    let dark = theme().dark;
    unsafe {
        let on = dark as i32;
        let attribute = DWMWA_USE_IMMERSIVE_DARK_MODE as u32;
        DwmSetWindowAttribute(window, attribute, (&raw const on).cast(), 4);
    }
}

/// Gives a window the icon of the app, sharp at this scaling: the big one for
/// the taskbar, and if asked for the small one for the title bar.
pub fn set_icon(window: HWND, dpi: u32, title_bar: bool) {
    thread_local! {
        static LOADED: RefCell<HashMap<(u32, u32), HICON>> = RefCell::default();
    }
    let load = |kind| unsafe {
        let metric = if kind == ICON_BIG { SM_CXICON } else { SM_CXSMICON };
        let size = GetSystemMetricsForDpi(metric, dpi);
        // The number that the build script gives the icon.
        let name = 1 as PCWSTR;
        LoadImageW(GetModuleHandleW(null()), name, IMAGE_ICON, size, size, LR_DEFAULTCOLOR)
    };
    let kinds = if title_bar { &[ICON_BIG, ICON_SMALL][..] } else { &[ICON_BIG] };
    for &kind in kinds {
        let icon =
            LOADED.with_borrow_mut(|all| *all.entry((kind, dpi)).or_insert_with(|| load(kind)));
        unsafe { SendMessageW(window, WM_SETICON, kind as usize, icon as isize) };
    }
}

pub fn style_control(control: HWND) {
    let name = if theme().dark { w!("DarkMode_Explorer") } else { w!("Explorer") };
    unsafe { SetWindowTheme(control, name, null()) };
}

/// A brush in any color. It belongs to the device context, so never delete it.
pub fn brush(dc: HDC, color: Color) -> HBRUSH {
    unsafe {
        SetDCBrushColor(dc, color);
        GetStockObject(DC_BRUSH)
    }
}

/// Draws off screen, and shows the result at once when dropped.
pub struct Buffer {
    target: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    area: RECT,
    pub paint: Painter,
}

impl Buffer {
    pub fn new(target: HDC, area: RECT, dpi: u32) -> Buffer {
        unsafe {
            let dc = CreateCompatibleDC(target);
            let (w, h) = (area.right - area.left, area.bottom - area.top);
            let bitmap = CreateCompatibleBitmap(target, w.max(1), h.max(1));
            let old = SelectObject(dc, bitmap);
            SetViewportOrgEx(dc, -area.left, -area.top, null_mut());
            SetBkMode(dc, TRANSPARENT as i32);
            Buffer { target, bitmap, old, area, paint: Painter { dc, dpi } }
        }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        let a = self.area;
        let dc = self.paint.dc;
        unsafe {
            let (w, h) = (a.right - a.left, a.bottom - a.top);
            BitBlt(self.target, a.left, a.top, w, h, dc, a.left, a.top, SRCCOPY);
            SelectObject(dc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(dc);
        }
    }
}

pub struct Painter {
    pub dc: HDC,
    dpi: u32,
}

impl Painter {
    pub fn new(dc: HDC, dpi: u32) -> Painter {
        Painter { dc, dpi }
    }

    pub fn scale(&self, value: i32) -> i32 {
        value * self.dpi as i32 / 96
    }

    pub fn fonts(&self) -> Fonts {
        fonts(self.dpi)
    }

    pub fn fill(&self, area: &RECT, color: Color) {
        unsafe { FillRect(self.dc, area, brush(self.dc, color)) };
    }

    fn smooth(&self, draw: impl FnOnce(*mut GpGraphics)) {
        let mut graphics = null_mut();
        unsafe {
            if GdipCreateFromHDC(self.dc, &mut graphics) == 0 {
                GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
                draw(graphics);
                GdipDeleteGraphics(graphics);
            }
        }
    }

    /// A rectangle with rounded corners and an outline.
    pub fn round(&self, area: &RECT, radius: i32, inside: Color, border: Color) {
        let d = 2 * self.scale(radius);
        let (l, t) = (area.left, area.top);
        let (r, b) = (area.right - 1 - d, area.bottom - 1 - d);
        if r < l || b < t {
            return;
        }
        self.smooth(|graphics| unsafe {
            let mut path = null_mut();
            GdipCreatePath(FillModeAlternate, &mut path);
            GdipAddPathArcI(path, l, t, d, d, 180.0, 90.0);
            GdipAddPathArcI(path, r, t, d, d, 270.0, 90.0);
            GdipAddPathArcI(path, r, b, d, d, 0.0, 90.0);
            GdipAddPathArcI(path, l, b, d, d, 90.0, 90.0);
            GdipClosePathFigure(path);
            let (mut fill, mut pen) = (null_mut(), null_mut());
            GdipCreateSolidFill(opaque(inside), &mut fill);
            GdipFillPath(graphics, fill.cast(), path);
            GdipDeleteBrush(fill.cast());
            GdipCreatePen1(opaque(border), 1.0, UnitPixel, &mut pen);
            GdipDrawPath(graphics, pen, path);
            GdipDeletePen(pen);
            GdipDeletePath(path);
        });
    }

    pub fn dot(&self, x: i32, y: i32, radius: i32, color: Color) {
        let r = self.scale(radius);
        self.smooth(|graphics| unsafe {
            let mut fill = null_mut();
            GdipCreateSolidFill(opaque(color), &mut fill);
            GdipFillEllipseI(graphics, fill.cast(), x - r, y - r, 2 * r, 2 * r);
            GdipDeleteBrush(fill.cast());
        });
    }

    /// The square of a check box, around its center.
    pub fn check_box(&self, x: i32, y: i32, on: bool, hot: bool) {
        let (theme, r) = (theme(), self.scale(9));
        let area = RECT { left: x - r, top: y - r, right: x + r, bottom: y + r };
        let border = if on || hot { theme.accent } else { theme.dim };
        self.round(&area, 4, if on { theme.accent } else { theme.card }, border);
        if on {
            self.tick(x, y, theme.on_accent);
        }
    }

    pub fn tick(&self, x: i32, y: i32, color: Color) {
        let s = |v| self.scale(v);
        self.smooth(|graphics| unsafe {
            let mut pen = null_mut();
            GdipCreatePen1(opaque(color), s(2) as f32, UnitPixel, &mut pen);
            let points =
                [(-4, 0), (-1, 3), (4, -3)].map(|(a, b)| Point { X: x + s(a), Y: y + s(b) });
            GdipDrawLinesI(graphics, pen, points.as_ptr(), 3);
            GdipDeletePen(pen);
        });
    }

    /// One line, cut off with dots when it does not fit. `format` adds
    /// alignment, such as DT_CENTER.
    pub fn line(&self, text: &str, area: RECT, font: HFONT, color: Color, format: u32) {
        let format = format | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS;
        self.draw(text, area, font, color, format);
    }

    /// Text over as many lines as it needs.
    pub fn block(&self, text: &str, area: RECT, font: HFONT, color: Color) {
        self.draw(text, area, font, color, DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX);
    }

    fn draw(&self, text: &str, mut area: RECT, font: HFONT, color: Color, format: u32) {
        let text = to_wide(text);
        unsafe {
            let old = SelectObject(self.dc, font);
            SetTextColor(self.dc, color);
            DrawTextW(self.dc, text.as_ptr(), -1, &mut area, format);
            SelectObject(self.dc, old);
        }
    }

    /// Width and height of text that may use up to `width`.
    pub fn measure(&self, text: &str, font: HFONT, width: i32) -> (i32, i32) {
        let text = to_wide(text);
        let mut area = RECT { left: 0, top: 0, right: width, bottom: 0 };
        unsafe {
            let old = SelectObject(self.dc, font);
            let format = DT_CALCRECT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX;
            DrawTextW(self.dc, text.as_ptr(), -1, &mut area, format);
            SelectObject(self.dc, old);
        }
        (area.right, area.bottom)
    }

    /// A moving bar for work of unknown length.
    pub fn busy_bar(&self, area: &RECT, milliseconds: u128) {
        let theme = theme();
        self.fill(area, theme.border);
        let width = area.right - area.left;
        let part = width / 3;
        let start =
            area.left - part + ((width + part) as u128 * (milliseconds % 1400) / 1400) as i32;
        let piece =
            RECT { left: start.max(area.left), right: (start + part).min(area.right), ..*area };
        self.fill(&piece, theme.accent);
    }
}

fn opaque(color: Color) -> u32 {
    0xff00_0000 | rgb(color)
}

/// Draws a button in place of Windows. Works for normal and radio buttons and
/// check boxes, which keep their own behavior and stay readable for screen readers.
pub fn draw_button(draw: &NMCUSTOMDRAW, around: Color, primary: bool, dpi: u32) -> u32 {
    if draw.dwDrawStage != CDDS_PREPAINT {
        return 0;
    }
    let button = draw.hdr.hwndFrom;
    let theme = theme();
    let area = draw.rc;
    let is = |flag| draw.uItemState & flag != 0;
    let off = is(CDIS_DISABLED);
    let mut text = [0u16; 128];
    let (length, style, hidden) = unsafe {
        let length = GetWindowTextW(button, text.as_mut_ptr(), text.len() as i32);
        let style = GetWindowLongPtrW(button, GWL_STYLE) as u32;
        (length, style, SendMessageW(button, WM_QUERYUISTATE, 0, 0) as u32)
    };
    let text = String::from_utf16_lossy(&text[..length as usize]);
    let focus = is(CDIS_FOCUS) && hidden & UISF_HIDEFOCUS == 0;
    let prefix = if hidden & UISF_HIDEACCEL != 0 { DT_HIDEPREFIX } else { 0 };

    let buffer = Buffer::new(draw.hdc, area, dpi);
    let paint = &buffer.paint;
    let s = |v| paint.scale(v);
    let font = paint.fonts().normal;
    paint.fill(&area, around);
    let kind = (style & BS_TYPEMASK as u32) as i32;
    if kind == BS_AUTORADIOBUTTON || kind == BS_AUTOCHECKBOX {
        let on = unsafe { SendMessageW(button, BM_GETCHECK, 0, 0) } == BST_CHECKED as isize;
        let (x, y) = (area.left + s(10), (area.top + area.bottom) / 2);
        let edge = if on || focus || is(CDIS_HOT) { theme.accent } else { theme.dim };
        let inside = if on { theme.accent } else { theme.card };
        if kind == BS_AUTOCHECKBOX {
            paint.check_box(x, y, on, focus || is(CDIS_HOT));
        } else {
            paint.dot(x, y, 8, edge);
            paint.dot(x, y, 7, inside);
            if on {
                paint.dot(x, y, 3, theme.on_accent);
            }
        }
        let area = RECT { left: area.left + s(28), ..area };
        paint.line(&text, area, font, theme.text, prefix);
        if focus {
            let (w, _) = paint.measure(&text.replace('&', ""), font, area.right - area.left);
            let y = (area.top + area.bottom) / 2 + s(11);
            paint.fill(
                &RECT { top: y, bottom: y + s(1).max(1), right: area.left + w, ..area },
                theme.accent,
            );
        }
    } else {
        let (inside, border, color) = if off {
            (around, theme.border, mix(theme.dim, around))
        } else if primary {
            let inside = if is(CDIS_SELECTED | CDIS_HOT) {
                mix(theme.accent, theme.text)
            } else {
                theme.accent
            };
            (inside, inside, theme.on_accent)
        } else if is(CDIS_SELECTED) {
            (theme.pressed, theme.border, theme.text)
        } else if is(CDIS_HOT) {
            (theme.hover, theme.border, theme.text)
        } else {
            (theme.card, theme.border, theme.text)
        };
        paint.round(&area, 5, inside, if focus { theme.accent } else { border });
        if focus {
            let i = s(2).max(2);
            let ring = RECT {
                left: area.left + i,
                top: area.top + i,
                right: area.right - i,
                bottom: area.bottom - i,
            };
            paint.round(&ring, 3, inside, if primary { theme.on_accent } else { theme.accent });
        }
        let area = RECT { left: area.left + s(8), right: area.right - s(8), ..area };
        paint.line(&text, area, font, color, DT_CENTER | prefix);
    }
    CDRF_SKIPDEFAULT
}

/// Three parts of the first color and one of the second.
fn mix(a: Color, b: Color) -> Color {
    let part = |shift: u32| (((a >> shift & 0xff) * 3 + (b >> shift & 0xff)) / 4) << shift;
    part(0) | part(8) | part(16)
}
