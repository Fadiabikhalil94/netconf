//! What the person sees of installing, updating and removing the app.

use std::cell::Cell;
use std::ptr::{null, null_mut};
use std::thread::sleep;
use std::time::Duration;

use netconf::{setup, winproxy};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::SystemServices::SS_NOPREFIX;
use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW};
use windows_sys::core::w;

use crate::dialog::{CANCEL, Dialog, Form, OK, ask, show, tell};
use crate::helper::{FAILED, KEPT, REFUSED, run_as_admin};
use crate::look::{Painter, theme};
use crate::window::{CLASS, WM_LEAVE};

const DESKTOP: u16 = 10;

struct InstallForm {
    desktop: Cell<bool>,
}

impl Form for InstallForm {
    fn shape(&self) -> (&str, i32, i32) {
        ("Network adapters", 480, 218)
    }

    fn init(&self, d: &Dialog) {
        d.heading("Install Netconf?", 0, [20, 16, 440, 30]);
        let text = "It goes to Program Files and the Start menu, so you no longer need this \
                    file. To remove it again, use the list of apps in the Windows settings.";
        d.add(w!("STATIC"), text, SS_NOPREFIX, 0, [20, 54, 440, 44]);
        d.check("Add a &shortcut to the desktop", DESKTOP, true, [34, 116, 400, 24]);
        d.button("&Install", OK, [204, 166, 124, 32]);
        d.button("Cancel", CANCEL, [336, 166, 124, 32]);
    }

    fn command(&self, d: &Dialog, id: u16, _code: u32) {
        if id == OK || id == CANCEL {
            self.desktop.set(d.checked(DESKTOP));
            d.close(id == OK);
        }
    }

    fn paint(&self, _dialog: &Dialog, paint: &Painter) {
        let [left, top, right, bottom] = [20, 108, 460, 148].map(|v| paint.scale(v));
        let card = windows_sys::Win32::Foundation::RECT { left, top, right, bottom };
        paint.round(&card, 6, theme().card, theme().border);
    }
}

/// Returns what the administrator copy needs, or None if the answer was no.
pub fn ask_install(owner: HWND) -> Option<Vec<String>> {
    let form = InstallForm { desktop: Cell::new(false) };
    show(owner, &form).then(|| {
        let desktop = form.desktop.get().then_some(setup::DESKTOP_FLAG);
        [setup::INSTALL_FLAG].into_iter().chain(desktop).map(String::from).collect()
    })
}

/// In the administrator copy.
pub fn install(args: &[String]) -> u32 {
    finish(setup::install(args.iter().any(|a| a == setup::DESKTOP_FLAG)), "installed")
}

/// In the administrator copy.
pub fn remove() -> u32 {
    finish(setup::remove(), "removed")
}

fn finish(result: std::io::Result<()>, what: &str) -> u32 {
    let Err(error) = result else {
        return KEPT;
    };
    tell(null_mut(), &format!("Netconf could not be {what}"), &error.to_string());
    FAILED
}

/// Starts the installed copy, with the rights of this process.
pub fn open_installed() {
    let started = setup::target()
        .and_then(|program| std::process::Command::new(program).arg(setup::WELCOME_FLAG).spawn());
    if let Err(error) = started {
        let text = format!("Netconf is installed, but it could not be opened: {error}");
        tell(null_mut(), "That didn't work", &text);
    }
}

/// Offers to replace an older installed copy. True when that happened, and the
/// installed copy is open now.
pub fn offer_update() -> bool {
    let old = match setup::installed() {
        Some(old) if !setup::is_installed_copy() && setup::is_newer_than(&old) => old,
        _ => return false,
    };
    let more = if window().is_null() {
        "Cancel opens this file without installing it."
    } else {
        "The open Netconf window closes first. That also turns off \"Use several connections\"."
    };
    let version = setup::VERSION;
    let text =
        format!("Version {old} is installed on this PC. This file is version {version}.\n\n{more}");
    if !ask(null_mut(), "Update Netconf?", &text, "Update") || !close_window() {
        return false;
    }
    let args = [setup::INSTALL_FLAG.to_string()];
    match run_as_admin(null_mut(), &args, || {}) {
        Ok(KEPT) => {
            open_installed();
            true
        }
        Ok(_) => false,
        Err(error) => {
            tell(null_mut(), "Netconf could not be updated", &error.to_string());
            false
        }
    }
}

/// Runs when the person removes the app in the Windows settings.
pub fn uninstall() {
    let text = "Your adapters keep the settings they have now. Your choices in \"Use several \
                connections\" are forgotten, and Windows goes back to your own proxy settings.";
    if !ask(null_mut(), "Remove Netconf?", text, "Remove") || !close_window() {
        return;
    }
    // Without the app nothing would put these back, so this has to work first.
    if let Err(error) = winproxy::restore() {
        let text = format!("Your own proxy settings could not be put back: {error}");
        tell(null_mut(), "Netconf could not be removed", &text);
        return;
    }
    match run_as_admin(null_mut(), &[setup::REMOVE_FLAG.to_string()], || {}) {
        // No message at the end: this program can only go once it has ended.
        Ok(KEPT) => _ = setup::forget_choices(),
        Ok(REFUSED) => {
            let text = "Windows didn't get your permission, so Netconf is still installed.";
            tell(null_mut(), "Nothing was removed", text);
        }
        // The administrator copy has told the reason.
        Ok(_) => {}
        Err(error) => tell(null_mut(), "Netconf could not be removed", &error.to_string()),
    }
}

fn window() -> HWND {
    unsafe { FindWindowW(CLASS, null()) }
}

/// Closes the main window of another copy, and waits until it is gone.
fn close_window() -> bool {
    for _ in 0..50 {
        let window = window();
        if window.is_null() {
            return true;
        }
        unsafe { PostMessageW(window, WM_LEAVE, 0, 0) };
        sleep(Duration::from_millis(200));
    }
    let text = "Close the open Netconf window yourself, and then try again.";
    tell(null_mut(), "Netconf is still open", text);
    false
}
