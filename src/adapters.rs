//! Collects adapters from two places. IP Helper knows the live network
//! settings but leaves out adapters that are turned off. The device list has
//! those, and the driver details. The interface GUID joins the two.

use std::ffi::c_void;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::NetworkManagement::IpHelper::*;
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinSock::*;
use windows_sys::Win32::System::Registry::*;

use crate::{Adapter, Address, Driver, State, to_wide};

// Bits of the "Characteristics" registry value of a network driver.
const NCF_PHYSICAL: u32 = 0x4;
const NCF_HIDDEN: u32 = 0x8;

struct Device {
    id: String,
    description: String,
    characteristics: u32,
    problem: u32,
    driver: Driver,
}

/// Lists the adapters. Only reads, and needs no administrator rights.
pub fn adapters() -> io::Result<Vec<Adapter>> {
    let mut found = live_adapters()?;
    // Without the device list, the live settings are still worth showing.
    let devices = devices().unwrap_or_default();

    found.retain_mut(|adapter| {
        let Some(d) = devices.iter().find(|d| d.id.eq_ignore_ascii_case(&adapter.id)) else {
            return true;
        };
        adapter.physical = d.characteristics & NCF_PHYSICAL != 0;
        adapter.driver = Some(d.driver.clone());
        // Windows keeps idle helper adapters that its own settings also hide.
        d.characteristics & NCF_HIDDEN == 0 || adapter.state == State::Connected
    });

    for d in devices {
        if d.characteristics & NCF_HIDDEN != 0
            || found.iter().any(|a| a.id.eq_ignore_ascii_case(&d.id))
        {
            continue;
        }
        let Some(name) = connection_name(&d.id) else {
            continue;
        };
        found.push(Adapter {
            name,
            physical: d.characteristics & NCF_PHYSICAL != 0,
            state: match d.problem {
                0 => State::NoTcpIp,
                CM_PROB_DISABLED => State::Disabled,
                code => State::Problem(code),
            },
            id: d.id,
            description: d.description,
            driver: Some(d.driver),
            ..Adapter::default()
        });
    }

    crate::sort(&mut found);
    Ok(found)
}

fn live_adapters() -> io::Result<Vec<Adapter>> {
    let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST;
    let mut size: u32 = 16 * 1024;
    // u64 keeps the buffer aligned for the structures inside it.
    let mut buffer: Vec<u64> = Vec::new();
    let mut result = ERROR_BUFFER_OVERFLOW;
    // The list can grow between two calls, so ask a few times.
    for _ in 0..4 {
        buffer.resize((size as usize).div_ceil(8), 0);
        result = unsafe {
            let first = buffer.as_mut_ptr().cast();
            GetAdaptersAddresses(AF_UNSPEC as u32, flags, null(), first, &mut size)
        };
        if result != ERROR_BUFFER_OVERFLOW {
            break;
        }
    }
    match result {
        NO_ERROR => {}
        ERROR_NO_DATA => return Ok(vec![]),
        code => return Err(io::Error::from_raw_os_error(code as i32)),
    }

    let first = buffer.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    let mut found = Vec::new();
    // Safety: the call succeeded, so every pointer in the list is either null
    // or points into `buffer`, which outlives this loop.
    unsafe {
        for a in linked(first, |a| a.Next) {
            let connected = a.OperStatus == IfOperStatusUp;
            if a.IfType == IF_TYPE_SOFTWARE_LOOPBACK || (a.IfType == IF_TYPE_TUNNEL && !connected) {
                continue;
            }
            let flags = a.Anonymous2.Flags;
            let has_ipv4 = flags & IP_ADAPTER_IPV4_ENABLED != 0;
            let mac_length = (a.PhysicalAddressLength as usize).min(a.PhysicalAddress.len());
            found.push(Adapter {
                id: ansi(a.AdapterName),
                index: a.Anonymous1.Anonymous.IfIndex,
                name: wide(a.FriendlyName),
                description: wide(a.Description),
                kind: match a.IfType {
                    IF_TYPE_ETHERNET_CSMACD => "Ethernet",
                    IF_TYPE_IEEE80211 => "Wi-Fi",
                    IF_TYPE_PPP => "PPP",
                    IF_TYPE_WWANPP | IF_TYPE_WWANPP2 => "Mobile",
                    IF_TYPE_PROP_VIRTUAL | IF_TYPE_TUNNEL => "Tunnel",
                    _ => "Other",
                },
                physical: false,
                state: if connected { State::Connected } else { State::Disconnected },
                // Windows reports all ones when it does not know the speed.
                speed: Some(a.TransmitLinkSpeed).filter(|&s| connected && s != 0 && s != u64::MAX),
                addresses: linked(a.FirstUnicastAddress, |x| x.Next)
                    .filter_map(|x| {
                        Some(Address { ip: ip(&x.Address)?, prefix: x.OnLinkPrefixLength })
                    })
                    .collect(),
                gateways: linked(a.FirstGatewayAddress, |x| x.Next)
                    .filter_map(|x| ip(&x.Address))
                    .collect(),
                dns: linked(a.FirstDnsServerAddress, |x| x.Next)
                    .filter_map(|x| ip(&x.Address))
                    .filter(|ip| !is_placeholder_dns(ip))
                    .collect(),
                mac: a.PhysicalAddress[..mac_length].to_vec(),
                dhcp: has_ipv4.then_some(flags & IP_ADAPTER_DHCP_ENABLED != 0),
                metric: has_ipv4.then_some(a.Ipv4Metric),
                // Also all ones when unknown.
                mtu: Some(a.Mtu).filter(|&m| m != u32::MAX),
                driver: None,
            });
        }
    }
    Ok(found)
}

/// Every installed network device, including the ones that are turned off.
fn devices() -> io::Result<Vec<Device>> {
    let mut found = Vec::new();
    each_device(KEY_QUERY_VALUE, |_, info, key, id| {
        let text = |name| reg_string(key, "", name).unwrap_or_default();
        let (mut status, mut problem) = (0, 0);
        let result = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, info.DevInst, 0) };
        found.push(Device {
            id: id.into(),
            description: text("DriverDesc"),
            characteristics: reg_u32(key, "", "Characteristics").unwrap_or(0),
            problem: if result == CR_SUCCESS { problem } else { 0 },
            driver: Driver {
                version: text("DriverVersion"),
                date: text("DriverDate"),
                provider: text("ProviderName"),
            },
        });
        true
    })?;
    Ok(found)
}

/// Calls `visit` with each network device, its open driver key and its
/// interface GUID, for as long as it returns true.
pub(crate) fn each_device(
    access: u32,
    mut visit: impl FnMut(HDEVINFO, &SP_DEVINFO_DATA, HKEY, &str) -> bool,
) -> io::Result<()> {
    unsafe {
        let set = SetupDiGetClassDevsW(&GUID_DEVCLASS_NET, null(), null_mut(), DIGCF_PRESENT);
        if set == INVALID_HANDLE_VALUE as isize {
            return Err(io::Error::last_os_error());
        }
        let mut info =
            SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
        let mut index = 0;
        let mut more = true;
        while more && SetupDiEnumDeviceInfo(set, index, &mut info) != 0 {
            index += 1;
            let key = SetupDiOpenDevRegKey(set, &info, DICS_FLAG_GLOBAL, 0, DIREG_DRV, access);
            if key == INVALID_HANDLE_VALUE {
                continue;
            }
            if let Some(id) = reg_string(key, "", "NetCfgInstanceId") {
                more = visit(set, &info, key, &id);
            }
            RegCloseKey(key);
        }
        SetupDiDestroyDeviceInfoList(set);
    }
    Ok(())
}

/// The name shown in Windows settings, for an adapter IP Helper left out.
fn connection_name(id: &str) -> Option<String> {
    let path = format!(
        r"SYSTEM\CurrentControlSet\Control\Network\{{4D36E972-E325-11CE-BFC1-08002BE10318}}\{id}\Connection"
    );
    reg_string(HKEY_LOCAL_MACHINE, &path, "Name")
}

pub(crate) fn reg_string(key: HKEY, path: &str, name: &str) -> Option<String> {
    let mut buffer = [0u16; 1024];
    let bytes = reg_value(key, path, name, RRF_RT_REG_SZ, &mut buffer)?;
    // RegGetValueW always ends the text with a zero, which is counted.
    let text = &buffer[..bytes / 2];
    let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
    Some(String::from_utf16_lossy(&text[..end]))
}

/// A value that holds a list of texts.
pub(crate) fn reg_strings(key: HKEY, path: &str, name: &str) -> Vec<String> {
    let mut buffer = [0u16; 2048];
    let bytes = reg_value(key, path, name, RRF_RT_REG_MULTI_SZ, &mut buffer).unwrap_or(0);
    buffer[..bytes / 2]
        .split(|&c| c == 0)
        .filter(|t| !t.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

pub(crate) fn reg_u32(key: HKEY, path: &str, name: &str) -> Option<u32> {
    let mut value = [0u32];
    reg_value(key, path, name, RRF_RT_REG_DWORD, &mut value)?;
    Some(value[0])
}

/// Returns the size in bytes, or None when the value is missing, has another
/// type or does not fit.
fn reg_value<T>(key: HKEY, path: &str, name: &str, kind: u32, buffer: &mut [T]) -> Option<usize> {
    let mut bytes = size_of_val(buffer) as u32;
    let result = unsafe {
        RegGetValueW(
            key,
            to_wide(path).as_ptr(),
            to_wide(name).as_ptr(),
            kind,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    (result == ERROR_SUCCESS).then_some(bytes as usize)
}

/// Calls back when an adapter or address changes, until it is dropped.
pub struct Watcher([HANDLE; 2]);

impl Watcher {
    /// `notify` gets `context` on a Windows worker thread, so it should only
    /// pass the news on.
    ///
    /// # Safety
    /// `context` must stay valid for `notify` until the watcher is dropped.
    pub unsafe fn new(notify: unsafe fn(*const c_void), context: *const c_void) -> Watcher {
        // The callback gets a single pointer, so it carries both values. It is
        // never freed, because there is one watcher for the life of the app.
        let shared: *const Shared = Box::leak(Box::new(Shared { notify, context }));
        let mut handles = [null_mut(); 2];
        unsafe {
            NotifyIpInterfaceChange(
                AF_UNSPEC,
                Some(interface_changed),
                shared.cast(),
                0,
                &mut handles[0],
            );
            NotifyUnicastIpAddressChange(
                AF_UNSPEC,
                Some(address_changed),
                shared.cast(),
                0,
                &mut handles[1],
            );
        }
        Watcher(handles)
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        for handle in self.0 {
            if !handle.is_null() {
                unsafe { CancelMibChangeNotify2(handle) };
            }
        }
    }
}

struct Shared {
    notify: unsafe fn(*const c_void),
    context: *const c_void,
}

unsafe extern "system" fn interface_changed(
    shared: *const c_void,
    _: *const MIB_IPINTERFACE_ROW,
    _: MIB_NOTIFICATION_TYPE,
) {
    unsafe { call(shared) }
}

unsafe extern "system" fn address_changed(
    shared: *const c_void,
    _: *const MIB_UNICASTIPADDRESS_ROW,
    _: MIB_NOTIFICATION_TYPE,
) {
    unsafe { call(shared) }
}

unsafe fn call(shared: *const c_void) {
    unsafe {
        let shared = &*shared.cast::<Shared>();
        (shared.notify)(shared.context);
    }
}

/// Walks a Windows linked list.
unsafe fn linked<'a, T: 'a>(
    first: *const T,
    next: fn(&T) -> *mut T,
) -> impl Iterator<Item = &'a T> {
    let mut current = first;
    std::iter::from_fn(move || {
        let item = unsafe { current.as_ref() }?;
        current = next(item);
        Some(item)
    })
}

unsafe fn ip(address: &SOCKET_ADDRESS) -> Option<IpAddr> {
    unsafe {
        let socket = address.lpSockaddr;
        match socket.as_ref()?.sa_family {
            AF_INET => {
                let bits = (*socket.cast::<SOCKADDR_IN>()).sin_addr.S_un.S_addr;
                Some(Ipv4Addr::from(bits.to_ne_bytes()).into())
            }
            AF_INET6 => {
                let bytes = (*socket.cast::<SOCKADDR_IN6>()).sin6_addr.u.Byte;
                Some(Ipv6Addr::from(bytes).into())
            }
            _ => None,
        }
    }
}

/// Windows fills in fec0:0:0:ffff::1 to ::3 when no IPv6 DNS server is set.
fn is_placeholder_dns(ip: &IpAddr) -> bool {
    matches!(ip, IpAddr::V6(v6) if v6.segments()[..7] == [0xfec0, 0, 0, 0xffff, 0, 0, 0])
}

pub(crate) unsafe fn wide(text: *const u16) -> String {
    if text.is_null() {
        return String::new();
    }
    unsafe {
        let length = (0..).take_while(|&i| *text.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(text, length))
    }
}

unsafe fn ansi(text: *const u8) -> String {
    if text.is_null() {
        return String::new();
    }
    unsafe { std::ffi::CStr::from_ptr(text.cast()) }.to_string_lossy().into_owned()
}
