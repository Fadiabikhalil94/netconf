use std::net::{IpAddr, Ipv4Addr};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    Connected,
    #[default]
    Disconnected,
    /// Turned off in Windows.
    Disabled,
    /// Working, but Windows gives it no IP settings, for example because a
    /// virtual switch has taken it over.
    NoTcpIp,
    /// Device Manager reports this problem code.
    Problem(u32),
}

impl State {
    pub fn label(self) -> String {
        match self {
            State::Connected => "Connected".into(),
            State::Disconnected => "Not connected".into(),
            State::Disabled => "Turned off".into(),
            State::NoTcpIp => "On, no TCP/IP".into(),
            State::Problem(code) => format!("Problem (code {code})"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    pub ip: IpAddr,
    pub prefix: u8,
}

impl Address {
    /// `192.168.1.20 (mask 255.255.255.0)` or `fe80::1/64`.
    pub fn label(&self) -> String {
        match self.ip {
            IpAddr::V4(ip) => format!("{ip} (mask {})", mask(self.prefix)),
            IpAddr::V6(ip) => format!("{ip}/{}", self.prefix),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Driver {
    pub version: String,
    pub date: String,
    pub provider: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Adapter {
    /// The interface GUID, in braces. Stays the same across renames.
    pub id: String,
    /// The number Windows commands use, or 0 while the adapter is off.
    pub index: u32,
    pub name: String,
    pub description: String,
    pub kind: &'static str,
    /// True for a real device, false for VPN, virtual machine and similar adapters.
    pub physical: bool,
    pub state: State,
    /// Bits per second.
    pub speed: Option<u64>,
    pub addresses: Vec<Address>,
    pub gateways: Vec<IpAddr>,
    pub dns: Vec<IpAddr>,
    pub mac: Vec<u8>,
    /// None when the adapter has no IPv4 settings to read.
    pub dhcp: Option<bool>,
    pub metric: Option<u32>,
    pub mtu: Option<u32>,
    pub driver: Option<Driver>,
}

impl Adapter {
    pub fn ipv4(&self) -> Option<IpAddr> {
        self.addresses.iter().map(|a| a.ip).find(IpAddr::is_ipv4)
    }

    /// Label and value pairs. An empty label continues the row above.
    pub fn details(&self) -> Vec<(&'static str, String)> {
        fn list<T>(
            rows: &mut Vec<(&'static str, String)>,
            label: &'static str,
            items: impl IntoIterator<Item = T>,
            show: impl Fn(T) -> String,
        ) {
            for (i, item) in items.into_iter().enumerate() {
                rows.push((if i == 0 { label } else { "" }, show(item)));
            }
        }

        let mut rows = vec![
            ("Name", self.name.clone()),
            ("Device", self.description.clone()),
            ("Status", self.state.label()),
        ];
        list(&mut rows, "Speed", self.speed, format_speed);
        list(&mut rows, "IPv4 setup", self.dhcp, |on| {
            if on { "Automatic (DHCP)" } else { "Manual" }.into()
        });
        let v4 = self.addresses.iter().filter(|a| a.ip.is_ipv4());
        list(&mut rows, "IPv4 address", v4, Address::label);
        let v6 = self.addresses.iter().filter(|a| a.ip.is_ipv6());
        list(&mut rows, "IPv6 address", v6, Address::label);
        list(&mut rows, "Gateway", &self.gateways, IpAddr::to_string);
        list(&mut rows, "DNS server", &self.dns, IpAddr::to_string);
        if !self.mac.is_empty() {
            rows.push(("MAC address", format_mac(&self.mac)));
        }
        list(&mut rows, "Priority", self.metric, |m| format!("{m} (lower is preferred)"));
        list(&mut rows, "MTU", self.mtu, |m| format!("{m} bytes"));
        if let Some(d) = &self.driver {
            for (label, value) in [
                ("Driver version", &d.version),
                ("Driver date", &d.date),
                ("Driver provider", &d.provider),
            ] {
                if !value.is_empty() {
                    rows.push((label, value.clone()));
                }
            }
        }
        rows
    }
}

/// Real devices first, then connected ones, then by name.
pub fn sort(adapters: &mut [Adapter]) {
    adapters
        .sort_by_cached_key(|a| (!a.physical, a.state != State::Connected, a.name.to_lowercase()));
}

pub fn format_speed(bits: u64) -> String {
    let (unit, name) = match bits {
        1_000_000_000.. => (1_000_000_000, "Gbps"),
        1_000_000.. => (1_000_000, "Mbps"),
        _ => (1_000, "Kbps"),
    };
    let tenths = bits / (unit / 10);
    match tenths % 10 {
        0 => format!("{} {name}", tenths / 10),
        t => format!("{}.{t} {name}", tenths / 10),
    }
}

pub fn format_mac(mac: &[u8]) -> String {
    let parts: Vec<String> = mac.iter().map(|b| format!("{b:02X}")).collect();
    parts.join("-")
}

/// The subnet mask for a prefix length.
pub fn mask(prefix: u8) -> Ipv4Addr {
    let host_bits = 32 - u32::from(prefix.min(32));
    Ipv4Addr::from(u32::MAX.checked_shl(host_bits).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(name: &str, physical: bool, state: State) -> Adapter {
        Adapter { name: name.into(), physical, state, ..Adapter::default() }
    }

    #[test]
    fn speeds() {
        assert_eq!(format_speed(1_000_000_000), "1 Gbps");
        assert_eq!(format_speed(2_500_000_000), "2.5 Gbps");
        assert_eq!(format_speed(866_700_000), "866.7 Mbps");
        assert_eq!(format_speed(100_000_000), "100 Mbps");
        assert_eq!(format_speed(0), "0 Kbps");
    }

    #[test]
    fn masks() {
        assert_eq!(mask(24).to_string(), "255.255.255.0");
        assert_eq!(mask(0).to_string(), "0.0.0.0");
        assert_eq!(mask(32).to_string(), "255.255.255.255");
        assert_eq!(mask(255).to_string(), "255.255.255.255");
    }

    #[test]
    fn repeated_values_share_one_label() {
        let mut a = adapter("LAN", true, State::Connected);
        a.dns = vec!["1.1.1.1".parse().unwrap(), "8.8.8.8".parse().unwrap()];
        let rows = a.details();
        let i = rows.iter().position(|r| r.0 == "DNS server").unwrap();
        assert_eq!(rows[i + 1], ("", "8.8.8.8".to_string()));
    }

    #[test]
    fn order() {
        let mut list = [
            adapter("VPN", false, State::Connected),
            adapter("Wi-Fi", true, State::Disabled),
            adapter("ethernet", true, State::Connected),
        ];
        sort(&mut list);
        assert_eq!(list.map(|a| a.name), ["ethernet", "Wi-Fi", "VPN"]);
    }
}
