//! Finds out which app a connection belongs to, and remembers which apps have
//! a connection of their own.
//!
//! An app is known by the name of its file, in lower case. The folder is left
//! out, because many apps move to a new one with each update.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::*;
use windows_sys::Win32::NetworkManagement::IpHelper::*;
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::adapters::{reg_string, wide};
use crate::system::names;
use crate::to_wide;

const STORE: &str = r"Software\Netconf\Apps";

/// The app that has a connection from one port of this PC to another.
pub fn owner(from: u16, to: u16) -> Option<String> {
    let own = Ipv4Addr::LOCALHOST;
    let rows = connections_v4();
    let row = rows.iter().find(|r| {
        (port(r.dwLocalPort), port(r.dwRemotePort)) == (from, to)
            && address(r.dwLocalAddr) == own
            && address(r.dwRemoteAddr) == own
    })?;
    Some(file_name(&path(row.dwOwningPid)?))
}

/// The apps that have a connection to the internet of their own, and so one
/// that does not go through the proxy.
fn direct() -> HashMap<u32, String> {
    let established = MIB_TCP_STATE_ESTAB as u32;
    let v4 = connections_v4().into_iter().filter(|r| {
        let ip = address(r.dwRemoteAddr);
        r.dwState == established && !ip.is_loopback() && !ip.is_private() && !ip.is_link_local()
    });
    let v6 = connections_v6().into_iter().filter(|r| {
        // Only these addresses are on the internet.
        let global = Ipv6Addr::from(r.ucRemoteAddr).segments()[0] & 0xe000 == 0x2000;
        r.dwState == established && global
    });
    let owners: HashSet<u32> = v4.map(|r| r.dwOwningPid).chain(v6.map(|r| r.dwOwningPid)).collect();
    let paths = owners.into_iter().filter_map(|id| Some((id, path(id)?)));
    paths.filter(|(id, _)| *id != std::process::id()).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub file: String,
    /// What people call it.
    pub name: String,
}

#[derive(Default)]
pub struct Running {
    pub apps: Vec<App>,
    /// The files of the apps that connect without the proxy.
    pub direct: HashSet<String>,
}

/// Remembers the names, because looking them up means opening each file.
#[derive(Default)]
pub struct Finder {
    names: HashMap<String, String>,
}

impl Finder {
    /// The apps that have a window, use the internet, or use the proxy at `to`.
    pub fn running(&mut self, to: u16) -> Running {
        let direct = direct();
        let mut windows: HashSet<u32> = HashSet::new();
        unsafe { EnumWindows(Some(add_window), (&raw mut windows) as LPARAM) };
        let proxied = connections_v4().into_iter().filter(|r| {
            address(r.dwRemoteAddr) == Ipv4Addr::LOCALHOST && port(r.dwRemotePort) == to
        });
        windows.extend(proxied.map(|r| r.dwOwningPid));
        windows.remove(&std::process::id());
        let paths = windows.into_iter().filter_map(path);

        let system = std::env::var("SystemRoot").unwrap_or_default().to_lowercase();
        let mut running = Running::default();
        for path in paths.chain(direct.values().cloned()) {
            let file = file_name(&path);
            // Parts of Windows, which nobody means by an app.
            let ours = path.to_lowercase().starts_with(&format!("{system}\\"));
            if ours || running.apps.iter().any(|a| a.file == file) {
                continue;
            }
            let name = self.names.entry(path).or_insert_with_key(|path| {
                description(path).unwrap_or_else(|| stem(path).to_string())
            });
            running.apps.push(App { file, name: name.clone() });
        }
        running.direct = direct.values().map(|path| file_name(path)).collect();
        running
    }
}

unsafe extern "system" fn add_window(window: HWND, found: LPARAM) -> i32 {
    unsafe {
        let extended = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
        let mut cloaked = 0u32;
        let attribute = DWMWA_CLOAKED as u32;
        DwmGetWindowAttribute(window, attribute, (&raw mut cloaked).cast(), 4);
        let hidden = IsWindowVisible(window) == 0 || cloaked != 0;
        if !hidden && extended & WS_EX_TOOLWINDOW == 0 && GetWindowTextLengthW(window) > 0 {
            let mut process = 0;
            GetWindowThreadProcessId(window, &mut process);
            (*(found as *mut HashSet<u32>)).insert(process);
        }
    }
    1
}

/// Which connection, by its adapter's id, each app was given.
pub fn load_rules() -> Vec<(App, String)> {
    let rule = |file: String| {
        let value = reg_string(HKEY_CURRENT_USER, STORE, &file)?;
        let (id, name) = value.split_once(' ')?;
        Some((App { file, name: name.into() }, id.into()))
    };
    names(HKEY_CURRENT_USER, STORE, false).into_iter().filter_map(rule).collect()
}

pub fn save_rule(app: &App, id: Option<&str>) {
    let (path, file) = (to_wide(STORE), to_wide(&app.file));
    // Losing this only means choosing again next time.
    unsafe {
        match id {
            Some(id) => {
                let value = to_wide(&format!("{id} {}", app.name));
                let (path, file, size) = (path.as_ptr(), file.as_ptr(), size_of_val(&value[..]));
                let data = value.as_ptr().cast();
                RegSetKeyValueW(HKEY_CURRENT_USER, path, file, REG_SZ, data, size as u32);
            }
            None => _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, path.as_ptr(), file.as_ptr()),
        }
    }
}

fn port(value: u32) -> u16 {
    u16::from_be(value as u16)
}

fn address(value: u32) -> Ipv4Addr {
    value.to_ne_bytes().into()
}

fn connections_v4() -> Vec<MIB_TCPROW_OWNER_PID> {
    // The rows come right after the number of rows, in both tables.
    unsafe { connections(AF_INET.into()) }
}

fn connections_v6() -> Vec<MIB_TCP6ROW_OWNER_PID> {
    unsafe { connections(AF_INET6.into()) }
}

/// # Safety
/// `T` must be the kind of row that Windows has for this family.
unsafe fn connections<T: Copy>(family: u32) -> Vec<T> {
    let kind = TCP_TABLE_OWNER_PID_CONNECTIONS;
    let mut size = 32 * 1024;
    // The table can grow between two calls.
    for _ in 0..4 {
        let mut buffer = vec![0u32; size as usize / 4 + 1];
        let table: *mut c_void = buffer.as_mut_ptr().cast();
        match unsafe { GetExtendedTcpTable(table, &mut size, 0, family, kind, 0) } {
            NO_ERROR => {
                let rows = buffer[1..].as_ptr().cast::<T>();
                return unsafe { std::slice::from_raw_parts(rows, buffer[0] as usize) }.to_vec();
            }
            ERROR_INSUFFICIENT_BUFFER => size += 4096,
            _ => break,
        }
    }
    Vec::new()
}

/// Where the file of a running process is.
fn path(process: u32) -> Option<String> {
    let mut text = [0u16; 1024];
    let mut length = text.len() as u32;
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process);
        if handle.is_null() {
            return None;
        }
        let kind = PROCESS_NAME_WIN32;
        let found = QueryFullProcessImageNameW(handle, kind, text.as_mut_ptr(), &mut length) != 0;
        CloseHandle(handle);
        found.then(|| String::from_utf16_lossy(&text[..length as usize]))
    }
}

fn file_name(path: &str) -> String {
    path.rsplit('\\').next().unwrap_or(path).to_lowercase()
}

fn stem(path: &str) -> &str {
    let name = path.rsplit('\\').next().unwrap_or(path);
    name.rsplit_once('.').map_or(name, |n| n.0)
}

/// What the maker of a program calls it.
fn description(path: &str) -> Option<String> {
    let path = to_wide(path);
    unsafe {
        let size = GetFileVersionInfoSizeW(path.as_ptr(), null_mut());
        // In units of four bytes, for the alignment.
        let mut data = vec![0u32; size as usize / 4 + 1];
        if size == 0 || GetFileVersionInfoW(path.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let find = |key: &str, least: u32| {
            let (mut value, mut length) = (null_mut(), 0);
            let key = to_wide(key);
            let found = VerQueryValueW(data.as_ptr().cast(), key.as_ptr(), &mut value, &mut length);
            (found != 0 && length >= least).then_some(value)
        };
        let [language, page] = *find(r"\VarFileInfo\Translation", 4)?.cast::<[u16; 2]>();
        let key = format!(r"\StringFileInfo\{language:04x}{page:04x}\FileDescription");
        let text = wide(find(&key, 1)?.cast());
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_string())
    }
}
