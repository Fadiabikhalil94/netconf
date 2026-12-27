//! Reads an adapter's settings from Windows and carries out changes. The
//! functions that change something need administrator rights.

use std::io;
use std::net::*;
use std::os::windows::io::FromRawSocket;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::ptr::{null, null_mut};
use std::thread::sleep;
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Globalization::{CP_OEMCP, MultiByteToWideChar};
use windows_sys::Win32::NetworkManagement::IpHelper::*;
use windows_sys::Win32::Networking::WinSock::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::adapters::{each_device, reg_string, reg_strings, reg_u32};
use crate::proxy::Route;
use crate::settings::*;
use crate::{Adapter, State, adapters, to_wide};

/// Reads what the adapter is set to, rather than what it uses right now, so
/// that this also works without a connection.
pub fn read_settings(adapter: &Adapter) -> Settings {
    let id = &adapter.id;
    let path = |service| {
        format!(r"SYSTEM\CurrentControlSet\Services\{service}\Parameters\Interfaces\{id}")
    };
    let (path4, path6) = (path("Tcpip"), path("Tcpip6"));

    let automatic = reg_u32(HKEY_LOCAL_MACHINE, &path4, "EnableDHCP")
        .map_or(adapter.dhcp != Some(false), |on| on != 0);
    let list = |name| reg_strings(HKEY_LOCAL_MACHINE, &path4, name);
    let masks = list("SubnetMask");
    let mut addresses: Vec<(Ipv4Addr, u8)> = list("IPAddress")
        .iter()
        .zip(&masks)
        .filter_map(|(ip, mask)| {
            let mask: Ipv4Addr = mask.parse().ok()?;
            Some((ip.parse().ok()?, u32::from(mask).leading_ones() as u8))
        })
        .filter(|(ip, _): &(Ipv4Addr, u8)| !ip.is_unspecified())
        .collect();
    let mut gateways: Vec<Ipv4Addr> =
        list("DefaultGateway").iter().filter_map(|g| g.parse().ok()).collect();
    // Some tools set an address without storing it there.
    if !automatic && addresses.is_empty() {
        addresses = adapter
            .addresses
            .iter()
            .filter_map(|a| match a.ip {
                IpAddr::V4(ip) => Some((ip, a.prefix)),
                IpAddr::V6(_) => None,
            })
            .collect();
    }
    if !automatic && gateways.is_empty() {
        gateways = adapter
            .gateways
            .iter()
            .filter_map(|g| match g {
                IpAddr::V4(ip) => Some(*ip),
                IpAddr::V6(_) => None,
            })
            .collect();
    }

    fn servers<T: std::str::FromStr>(path: &str) -> Vec<T> {
        reg_string(HKEY_LOCAL_MACHINE, path, "NameServer")
            .unwrap_or_default()
            .split([',', ' '])
            .filter_map(|s| s.parse().ok())
            .collect()
    }

    Settings {
        ipv4: if automatic || addresses.is_empty() {
            Ipv4Setup::Automatic
        } else {
            Ipv4Setup::Manual { addresses, gateways }
        },
        dns4: servers(&path4),
        dns6: servers(&path6),
        v4: family(adapter.index, AF_INET),
        v6: family(adapter.index, AF_INET6),
        link_mtu: link_mtu(adapter.index).unwrap_or(1500),
        driver: driver_settings(id),
    }
}

fn family(index: u32, family: ADDRESS_FAMILY) -> Option<Family> {
    let mut row = MIB_IPINTERFACE_ROW::default();
    let result = unsafe {
        InitializeIpInterfaceEntry(&mut row);
        row.Family = family;
        row.InterfaceIndex = index;
        GetIpInterfaceEntry(&mut row)
    };
    (index != 0 && result == NO_ERROR).then(|| Family {
        metric: (row.UseAutomaticMetric == 0).then_some(row.Metric),
        mtu: row.NlMtu,
    })
}

fn link_mtu(index: u32) -> Option<u32> {
    let mut row = MIB_IF_ROW2 { InterfaceIndex: index, ..Default::default() };
    let result = unsafe { GetIfEntry2(&mut row) };
    (result == NO_ERROR && (576..=65535).contains(&row.Mtu)).then_some(row.Mtu)
}

/// The settings the driver offers on the Advanced tab of Device Manager.
fn driver_settings(id: &str) -> Vec<DriverSetting> {
    let mut found = Vec::new();
    _ = each_device(KEY_READ, |_, _, key, this| {
        if !this.eq_ignore_ascii_case(id) {
            return true;
        }
        for keyword in names(key, r"Ndi\Params", true) {
            let path = format!(r"Ndi\Params\{keyword}");
            let text = |name| reg_string(key, &path, name).map(|t| t.trim().to_string());
            let number = |name| text(name).and_then(|t| t.parse::<i64>().ok());
            let label = text("ParamDesc").unwrap_or_default();
            // Older drivers write "@file,number;text".
            let label = match label.rsplit_once(';') {
                Some((_, text)) if label.starts_with('@') => text.to_string(),
                _ => label,
            };
            // Device Manager hides settings without a name, so leave those alone.
            if label.is_empty() {
                continue;
            }
            let range = match text("type").unwrap_or_default().to_lowercase().as_str() {
                "enum" => {
                    let path = format!(r"{path}\enum");
                    let label = |v: &String| reg_string(key, &path, v).unwrap_or_default();
                    let values = names(key, &path, false).into_iter();
                    Range::Choice(values.map(|v| (v.clone(), label(&v))).collect())
                }
                "int" | "long" | "word" | "dword" => Range::Number {
                    min: number("min").unwrap_or(0),
                    max: number("max").unwrap_or(i64::from(u32::MAX)),
                    step: number("step").unwrap_or(1),
                },
                _ => Range::Text,
            };
            let stored = |t: Option<String>| t.filter(|t| !t.is_empty());
            found.push(DriverSetting {
                default: stored(text("default")),
                value: stored(reg_string(key, "", &keyword).map(|t| t.trim().to_string())),
                keyword,
                label,
                range,
            });
        }
        false
    });
    found
}

/// The names of the keys, or of the values, below `path`.
fn names(key: HKEY, path: &str, keys: bool) -> Vec<String> {
    let mut found = Vec::new();
    unsafe {
        let mut opened = null_mut();
        if RegOpenKeyExW(key, to_wide(path).as_ptr(), 0, KEY_READ, &mut opened) != ERROR_SUCCESS {
            return found;
        }
        loop {
            let mut name = [0u16; 260];
            let mut length = name.len() as u32;
            let (index, text) = (found.len() as u32, name.as_mut_ptr());
            let (size, none) = (&mut length, null());
            let result = if keys {
                let (class, time) = (null_mut(), null_mut());
                RegEnumKeyExW(opened, index, text, size, none, class, null_mut(), time)
            } else {
                let (kind, data) = (null_mut(), null_mut());
                RegEnumValueW(opened, index, text, size, none, kind, data, null_mut())
            };
            if result != ERROR_SUCCESS {
                break;
            }
            found.push(String::from_utf16_lossy(&name[..length as usize]));
        }
        RegCloseKey(opened);
    }
    found
}

pub fn execute(step: &Step, id: &str) -> Result<(), String> {
    match step {
        Step::Driver(values) => {
            write_driver(id, values)?;
            set_power(id, Power::Restart)
        }
        Step::Netsh(args) => run(Command::new(system_file("netsh.exe")).raw_arg(args)),
        Step::PowerShell(commands) => {
            let home = system_file(r"WindowsPowerShell\v1.0");
            let commands = format!("$ErrorActionPreference = 'Stop'; {commands}");
            run(Command::new(home.join("powershell.exe"))
                .args(["-NoProfile", "-NonInteractive", "-Command", &commands])
                // This runs as administrator, so load nothing from user folders.
                .env("PSModulePath", home.join("Modules")))
        }
    }
}

fn system_file(name: &str) -> PathBuf {
    let mut folder = [0u16; 260];
    let length = unsafe { GetSystemDirectoryW(folder.as_mut_ptr(), folder.len() as u32) };
    PathBuf::from(String::from_utf16_lossy(&folder[..length as usize])).join(name)
}

fn run(command: &mut Command) -> Result<(), String> {
    let output = command
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Could not run a Windows command: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let text = [output.stdout, output.stderr].concat();
    let mut wide = vec![0u16; text.len()];
    let length = unsafe {
        let (from, to) = (text.as_ptr(), wide.as_mut_ptr());
        MultiByteToWideChar(CP_OEMCP, 0, from, text.len() as i32, to, wide.len() as i32)
    };
    let text = String::from_utf16_lossy(&wide[..length as usize]);
    let text: String = text.trim().chars().take(400).collect();
    Err(if text.is_empty() { "Windows gave no reason.".into() } else { text })
}

fn write_driver(id: &str, values: &[(String, Option<String>)]) -> Result<(), String> {
    let mut result = Err("The adapter is no longer there.".to_string());
    let walked = each_device(KEY_READ | KEY_SET_VALUE, |_, _, key, this| {
        if !this.eq_ignore_ascii_case(id) {
            return true;
        }
        result = values.iter().try_for_each(|(keyword, value)| {
            let name = to_wide(keyword);
            let code = match value {
                Some(value) => {
                    let value = to_wide(value);
                    let (data, size) = (value.as_ptr().cast(), size_of_val(&value[..]) as u32);
                    unsafe { RegSetValueExW(key, name.as_ptr(), 0, REG_SZ, data, size) }
                }
                None => match unsafe { RegDeleteValueW(key, name.as_ptr()) } {
                    ERROR_FILE_NOT_FOUND => ERROR_SUCCESS,
                    code => code,
                },
            };
            if code == ERROR_SUCCESS { Ok(()) } else { Err(os_error(code)) }
        });
        false
    });
    walked.map_err(|e| e.to_string())?;
    result
}

fn os_error(code: u32) -> String {
    io::Error::from_raw_os_error(code as i32).to_string()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Power {
    On,
    Off,
    Restart,
}

pub fn set_power(id: &str, power: Power) -> Result<(), String> {
    let mut result = Err("The adapter is no longer there.".to_string());
    each_device(KEY_QUERY_VALUE, |set, info, _, this| {
        if !this.eq_ignore_ascii_case(id) {
            return true;
        }
        let (change, scope) = match power {
            Power::On => (DICS_ENABLE, DICS_FLAG_GLOBAL),
            Power::Off => (DICS_DISABLE, DICS_FLAG_GLOBAL),
            Power::Restart => (DICS_PROPCHANGE, DICS_FLAG_CONFIGSPECIFIC),
        };
        let params = SP_PROPCHANGE_PARAMS {
            ClassInstallHeader: SP_CLASSINSTALL_HEADER {
                cbSize: size_of::<SP_CLASSINSTALL_HEADER>() as u32,
                InstallFunction: DIF_PROPERTYCHANGE,
            },
            StateChange: change,
            Scope: scope,
            HwProfile: 0,
        };
        let size = size_of_val(&params) as u32;
        let mut install = SP_DEVINSTALL_PARAMS_W {
            cbSize: size_of::<SP_DEVINSTALL_PARAMS_W>() as u32,
            ..Default::default()
        };
        result = unsafe {
            if SetupDiSetClassInstallParamsW(set, info, (&raw const params).cast(), size) == 0
                || SetupDiCallClassInstaller(DIF_PROPERTYCHANGE, set, info) == 0
            {
                Err(os_error(GetLastError()))
            } else if SetupDiGetDeviceInstallParamsW(set, info, &mut install) != 0
                && install.Flags & (DI_NEEDREBOOT | DI_NEEDRESTART) != 0
            {
                Err("Windows needs a restart of the PC to finish this.".into())
            } else {
                Ok(())
            }
        };
        false
    })
    .map_err(|e| e.to_string())?;
    result
}

/// Waits for an adapter to come back after a restart, and for its connection
/// too if it had one. Returns it as it is once it is back, connected or not.
pub fn wait_for(id: &str, connected: bool) -> Option<Adapter> {
    let end = Instant::now() + Duration::from_secs(25);
    loop {
        let now = adapters().unwrap_or_default().into_iter();
        let found = now.filter(is_on).find(|a| a.id.eq_ignore_ascii_case(id));
        let ready = found.as_ref().is_some_and(|a| {
            !connected || (a.state == State::Connected && a.ipv4().is_some_and(|ip| usable(&ip)))
        });
        if ready || Instant::now() > end {
            return found;
        }
        sleep(Duration::from_millis(300));
    }
}

/// False for the addresses Windows makes up when no router answers.
fn usable(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => !ip.is_link_local() && !ip.is_unspecified(),
        IpAddr::V6(ip) => ip.segments()[0] & 0xe000 == 0x2000 || ip.is_unique_local(),
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Ping {
    /// All in milliseconds.
    pub average: f64,
    pub worst: f64,
    pub lost: u32,
}

pub const PING_TARGET: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);
pub const PING_COUNT: u32 = 20;

/// Measures the round trip through one adapter. None when nothing comes back.
pub fn ping(adapter: &Adapter) -> Option<Ping> {
    let source = adapter.addresses.iter().find_map(|a| match a.ip {
        IpAddr::V4(ip) if usable(&a.ip) => Some(ip),
        _ => None,
    })?;
    let bits = |ip: Ipv4Addr| u32::from_ne_bytes(ip.octets());
    let mut times = Vec::new();
    unsafe {
        let handle = IcmpCreateFile();
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let data = [0u8; 32];
        // u64 keeps the reply aligned.
        let mut reply = [0u64; 32];
        for _ in 0..PING_COUNT {
            // The reply only has whole milliseconds, so time it here.
            let start = Instant::now();
            let count = IcmpSendEcho2Ex(
                handle,
                null_mut(),
                None,
                null(),
                bits(source),
                bits(PING_TARGET),
                data.as_ptr().cast(),
                data.len() as u16,
                null(),
                reply.as_mut_ptr().cast(),
                size_of_val(&reply) as u32,
                1000,
            );
            let time = start.elapsed();
            if count > 0 && (*reply.as_ptr().cast::<ICMP_ECHO_REPLY>()).Status == IP_SUCCESS {
                times.push(time.as_secs_f64() * 1000.0);
            }
            sleep(Duration::from_millis(50));
        }
        IcmpCloseHandle(handle);
    }
    (!times.is_empty()).then(|| Ping {
        average: times.iter().sum::<f64>() / times.len() as f64,
        worst: times.iter().copied().fold(0.0, f64::max),
        lost: PING_COUNT - times.len() as u32,
    })
}

/// The way out through an adapter, or None while it has no internet address.
pub fn route(adapter: &Adapter) -> Option<Route> {
    if adapter.state != State::Connected {
        return None;
    }
    let mut route = Route { index: adapter.index, v4: None, v6: None };
    let has_gateway = |v4| adapter.gateways.iter().any(|g| g.is_ipv4() == v4);
    for address in adapter.addresses.iter().filter(|a| usable(&a.ip)) {
        match address.ip {
            IpAddr::V4(ip) if has_gateway(true) => _ = route.v4.get_or_insert(ip),
            IpAddr::V6(ip) if has_gateway(false) => _ = route.v6.get_or_insert(ip),
            _ => {}
        }
    }
    (route.v4.is_some() || route.v6.is_some()).then_some(route)
}

/// Connects through the adapter in `route`, whatever Windows would prefer.
/// Windows networking must be running, which any socket of the standard
/// library sees to, such as the listener of the proxy.
pub fn dial(route: &Route, to: SocketAddr) -> io::Result<TcpStream> {
    let none = || io::Error::from(io::ErrorKind::AddrNotAvailable);
    let failed = || io::Error::from_raw_os_error(unsafe { WSAGetLastError() });
    let (from, level, option, index): (SocketAddr, _, _, _) = match to {
        SocketAddr::V4(_) => {
            let from = (route.v4.ok_or_else(none)?, 0).into();
            // Windows wants this one in network byte order, but not the IPv6 one.
            (from, IPPROTO_IP, IP_UNICAST_IF, route.index.to_be())
        }
        SocketAddr::V6(_) => {
            let from = (route.v6.ok_or_else(none)?, 0).into();
            (from, IPPROTO_IPV6, IPV6_UNICAST_IF, route.index)
        }
    };
    unsafe {
        let family = if to.is_ipv4() { AF_INET } else { AF_INET6 };
        let flags = WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT;
        let socket = WSASocketW(family.into(), SOCK_STREAM, IPPROTO_TCP, null(), 0, flags);
        if socket == INVALID_SOCKET {
            return Err(failed());
        }
        // From here on the stream closes the socket.
        let stream = TcpStream::from_raw_socket(socket as _);
        if setsockopt(socket, level, option, (&raw const index).cast(), 4) != 0 {
            return Err(failed());
        }
        let (address, length) = raw_address(from);
        if bind(socket, (&raw const address).cast(), length) != 0 {
            return Err(failed());
        }
        stream.set_nonblocking(true)?;
        let (address, length) = raw_address(to);
        if connect(socket, (&raw const address).cast(), length) != 0 {
            let error = failed();
            if error.raw_os_error() != Some(WSAEWOULDBLOCK) {
                return Err(error);
            }
            let mut set = FD_SET { fd_count: 1, ..Default::default() };
            set.fd_array[0] = socket;
            let (mut ready, mut broken) = (set, set);
            let limit = TIMEVAL { tv_sec: 5, tv_usec: 0 };
            match select(0, null_mut(), &mut ready, &mut broken, &limit) {
                0 => return Err(io::ErrorKind::TimedOut.into()),
                SOCKET_ERROR => return Err(failed()),
                _ if broken.fd_count > 0 => {
                    let reason = stream.take_error()?;
                    return Err(reason.unwrap_or(io::ErrorKind::ConnectionRefused.into()));
                }
                _ => {}
            }
        }
        stream.set_nonblocking(false)?;
        // Notice when the other side vanishes without a word.
        let on = 1u32;
        setsockopt(socket, SOL_SOCKET, SO_KEEPALIVE, (&raw const on).cast(), 4);
        Ok(stream)
    }
}

fn raw_address(address: SocketAddr) -> (SOCKADDR_IN6, i32) {
    let mut raw = SOCKADDR_IN6::default();
    match address {
        SocketAddr::V4(a) => {
            let mut v4 = SOCKADDR_IN {
                sin_family: AF_INET,
                sin_port: a.port().to_be(),
                ..Default::default()
            };
            v4.sin_addr.S_un.S_addr = u32::from_ne_bytes(a.ip().octets());
            // The IPv6 form is larger, so the IPv4 one fits at its start.
            unsafe { (&raw mut raw).cast::<SOCKADDR_IN>().write(v4) };
            (raw, size_of::<SOCKADDR_IN>() as i32)
        }
        SocketAddr::V6(a) => {
            raw.sin6_family = AF_INET6;
            raw.sin6_port = a.port().to_be();
            raw.sin6_addr.u.Byte = a.ip().octets();
            raw.Anonymous.sin6_scope_id = a.scope_id();
            (raw, size_of::<SOCKADDR_IN6>() as i32)
        }
    }
}

/// Where the app keeps the port of each connection, for this person only.
const STORE: &str = r"Software\Netconf\Connections";

/// The port of a connection, and whether it is in use.
pub fn load_line(id: &str) -> Option<(u16, bool)> {
    let value = reg_u32(HKEY_CURRENT_USER, STORE, id)?;
    Some((value as u16, value & 0x10000 != 0))
}

pub fn save_line(id: &str, port: u16, enabled: bool) {
    let value = u32::from(port) | u32::from(enabled) << 16;
    let (path, name) = (to_wide(STORE), to_wide(id));
    let data = (&raw const value).cast();
    // Losing this only means choosing again next time.
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, path.as_ptr(), name.as_ptr(), REG_DWORD, data, 4) };
}

/// Every port already given to a connection.
pub fn used_ports() -> Vec<u16> {
    let ids = names(HKEY_CURRENT_USER, STORE, false);
    ids.iter().filter_map(|id| Some(load_line(id)?.0)).collect()
}
