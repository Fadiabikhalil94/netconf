//! Points Windows at the proxy, and puts the person's own settings back.
//!
//! The old settings are kept in the registry before anything changes, so that
//! they survive a crash or a power cut. Three things can put them back: the
//! app, a guard process that outlives it, and Windows at the next sign-in.

use std::io;
use std::mem::zeroed;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
use std::ptr::{null, null_mut};
use std::time::{SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Networking::WinInet::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Threading::*;

use crate::adapters::{reg_string, reg_u32, wide};
use crate::proxy::SCRIPT;
use crate::to_wide;

/// Starts this program as the guard. The process to watch comes after it.
pub const GUARD_FLAG: &str = "--guard";
/// Only puts the old settings back.
pub const RESTORE_FLAG: &str = "--restore-proxy";

const SAVED: &str = r"Software\Netconf\SavedProxy";
const RUN_ONCE: &str = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";
const RUN_ONCE_NAME: &str = "Netconf";

/// The proxy settings of this person, as in the Windows settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowsProxy {
    flags: u32,
    server: String,
    bypass: String,
    script: String,
}

impl WindowsProxy {
    pub fn read() -> io::Result<WindowsProxy> {
        // The first one also knows about automatic detection, but can be missing.
        WindowsProxy::read_with(INTERNET_PER_CONN_FLAGS_UI)
            .or_else(|_| WindowsProxy::read_with(INTERNET_PER_CONN_FLAGS))
    }

    fn read_with(flags: u32) -> io::Result<WindowsProxy> {
        let mut options = [
            flags,
            INTERNET_PER_CONN_PROXY_SERVER,
            INTERNET_PER_CONN_PROXY_BYPASS,
            INTERNET_PER_CONN_AUTOCONFIG_URL,
        ]
        .map(|option| INTERNET_PER_CONN_OPTIONW { dwOption: option, ..Default::default() });
        let mut list = list(&mut options);
        let mut size = list.dwSize;
        let option = INTERNET_OPTION_PER_CONNECTION_OPTION;
        unsafe {
            if InternetQueryOptionW(null(), option, (&raw mut list).cast(), &mut size) == 0 {
                return Err(io::Error::last_os_error());
            }
            let text = |option: &INTERNET_PER_CONN_OPTIONW| {
                let value = option.Value.pszValue;
                let text = wide(value);
                if !value.is_null() {
                    GlobalFree(value.cast());
                }
                text
            };
            Ok(WindowsProxy {
                flags: options[0].Value.dwValue,
                server: text(&options[1]),
                bypass: text(&options[2]),
                script: text(&options[3]),
            })
        }
    }

    fn write(&self) -> io::Result<()> {
        let mut texts = [&self.server, &self.bypass, &self.script].map(|t| to_wide(t));
        let mut options: [INTERNET_PER_CONN_OPTIONW; 4] = unsafe { zeroed() };
        options[0].dwOption = INTERNET_PER_CONN_FLAGS;
        options[0].Value.dwValue = self.flags;
        let kinds = [
            INTERNET_PER_CONN_PROXY_SERVER,
            INTERNET_PER_CONN_PROXY_BYPASS,
            INTERNET_PER_CONN_AUTOCONFIG_URL,
        ];
        for ((option, kind), text) in options[1..].iter_mut().zip(kinds).zip(&mut texts) {
            option.dwOption = kind;
            option.Value.pszValue = text.as_mut_ptr();
        }
        let list = list(&mut options);
        unsafe {
            let option = INTERNET_OPTION_PER_CONNECTION_OPTION;
            if InternetSetOptionW(null(), option, (&raw const list).cast(), list.dwSize) == 0 {
                return Err(io::Error::last_os_error());
            }
            // Tells running apps to look again.
            InternetSetOptionW(null(), INTERNET_OPTION_SETTINGS_CHANGED, null(), 0);
            InternetSetOptionW(null(), INTERNET_OPTION_REFRESH, null(), 0);
        }
        Ok(())
    }

    fn save(&self) -> io::Result<()> {
        write_text(SAVED, "Server", &self.server)?;
        write_text(SAVED, "Bypass", &self.bypass)?;
        write_text(SAVED, "Script", &self.script)?;
        // Written last, because it is what makes the copy count.
        write_u32(SAVED, "Flags", self.flags)?;
        if WindowsProxy::saved().as_ref() == Some(self) {
            return Ok(());
        }
        forget();
        Err(io::Error::other("the current proxy settings could not be saved"))
    }

    fn saved() -> Option<WindowsProxy> {
        let text = |name| reg_string(HKEY_CURRENT_USER, SAVED, name);
        Some(WindowsProxy {
            flags: reg_u32(HKEY_CURRENT_USER, SAVED, "Flags")?,
            server: text("Server")?,
            bypass: text("Bypass")?,
            script: text("Script")?,
        })
    }

    fn is_ours(&self) -> bool {
        self.script.starts_with("http://127.0.0.1:") && self.script.contains(SCRIPT)
    }
}

fn list(options: &mut [INTERNET_PER_CONN_OPTIONW]) -> INTERNET_PER_CONN_OPTION_LISTW {
    INTERNET_PER_CONN_OPTION_LISTW {
        dwSize: size_of::<INTERNET_PER_CONN_OPTION_LISTW>() as u32,
        // The settings for normal networks, as opposed to dial-up ones.
        pszConnection: null_mut(),
        dwOptionCount: options.len() as u32,
        dwOptionError: 0,
        pOptions: options.as_mut_ptr(),
    }
}

/// Sends the apps of this person to the proxy at `port`. Returns the guard,
/// which may be ended once `restore` has worked.
pub fn turn_on(port: u16) -> io::Result<Child> {
    // What an earlier run left behind must not count as the old settings.
    restore()?;
    let old = WindowsProxy::read()?;
    old.save()?;
    let result = prepare_restore().and_then(|guard| {
        // A new address each time, so that no app uses a script it remembers.
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_secs());
        let new = WindowsProxy {
            flags: PROXY_TYPE_DIRECT | PROXY_TYPE_AUTO_PROXY_URL,
            script: format!("http://127.0.0.1:{port}{SCRIPT}?{now}"),
            ..old
        };
        new.write().map(|()| guard)
    });
    if result.is_err() {
        _ = restore();
    }
    result
}

/// Puts the old settings back. Does nothing when they are in place already.
pub fn restore() -> io::Result<()> {
    if let Some(old) = WindowsProxy::saved() {
        // Someone may have chosen other settings since. Those stay.
        if WindowsProxy::read()?.is_ours() {
            old.write()?;
        }
        forget();
    }
    Ok(())
}

/// Arranges for `restore` to run when this process can no longer do it.
fn prepare_restore() -> io::Result<Child> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let program = std::env::current_exe()?;
    let command = format!("\"{}\" {RESTORE_FLAG}", program.display());
    write_text(RUN_ONCE, RUN_ONCE_NAME, &command)?;
    Command::new(&program)
        .args([GUARD_FLAG, &std::process::id().to_string()])
        // Not the current folder, which would then be impossible to delete.
        .current_dir(std::env::temp_dir())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
}

/// Waits until another process ends, for whatever reason, and cleans up.
pub fn guard(process: u32) {
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, process);
        if !handle.is_null() {
            WaitForSingleObject(handle, INFINITE);
            CloseHandle(handle);
        }
    }
    _ = restore();
}

fn forget() {
    let (path, run_once) = (to_wide(SAVED), to_wide(RUN_ONCE));
    unsafe {
        RegDeleteKeyValueW(HKEY_CURRENT_USER, run_once.as_ptr(), to_wide(RUN_ONCE_NAME).as_ptr());
        RegDeleteKeyW(HKEY_CURRENT_USER, path.as_ptr());
    }
}

fn write_text(path: &str, name: &str, text: &str) -> io::Result<()> {
    let text = to_wide(text);
    write_value(path, name, REG_SZ, text.as_ptr().cast(), size_of_val(&text[..]))
}

fn write_u32(path: &str, name: &str, value: u32) -> io::Result<()> {
    write_value(path, name, REG_DWORD, (&raw const value).cast(), 4)
}

fn write_value(
    path: &str,
    name: &str,
    kind: u32,
    data: *const std::ffi::c_void,
    size: usize,
) -> io::Result<()> {
    let (path, name) = (to_wide(path), to_wide(name));
    let (path, name) = (path.as_ptr(), name.as_ptr());
    match unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, path, name, kind, data, size as u32) } {
        ERROR_SUCCESS => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}
