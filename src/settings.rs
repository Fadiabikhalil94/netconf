//! The settings of one adapter, the changes the app can make to them, and the
//! Windows commands that carry a change out. Nothing here touches the system.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::{Adapter, State, format_mac, mask};

/// The driver keyword that replaces the MAC address.
pub const MAC_KEYWORD: &str = "NetworkAddress";

/// Room between two adapters in the order. Windows adds the metric of the
/// route to the metric of the adapter, and gives a manual gateway a route
/// metric of 256, so smaller gaps would not hold the order.
const ORDER_STEP: u32 = 300;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ipv4Setup {
    Automatic,
    Manual { addresses: Vec<(Ipv4Addr, u8)>, gateways: Vec<Ipv4Addr> },
}

/// The settings Windows keeps separately for IPv4 and IPv6.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Family {
    /// None lets Windows pick.
    pub metric: Option<u32>,
    pub mtu: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub ipv4: Ipv4Setup,
    /// Empty means automatic.
    pub dns4: Vec<Ipv4Addr>,
    pub dns6: Vec<Ipv6Addr>,
    /// None when the adapter does not use that family.
    pub v4: Option<Family>,
    pub v6: Option<Family>,
    /// The largest MTU the hardware takes, which is also the default.
    pub link_mtu: u32,
    pub driver: Vec<DriverSetting>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Range {
    Choice(Vec<(String, String)>),
    Number { min: i64, max: i64, step: i64 },
    Text,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriverSetting {
    pub keyword: String,
    pub label: String,
    pub range: Range,
    pub default: Option<String>,
    /// None when the driver has no stored value and uses its own.
    pub value: Option<String>,
}

impl DriverSetting {
    /// The text the driver gives for a value, or the value itself.
    pub fn show(&self, value: Option<&str>) -> String {
        let Some(value) = value else {
            return "Not set".into();
        };
        if let Range::Choice(choices) = &self.range
            && let Some((_, label)) = choices.iter().find(|c| c.0 == value)
        {
            return label.clone();
        }
        value.into()
    }

    pub fn accepts(&self, value: &str) -> bool {
        match &self.range {
            Range::Choice(choices) => choices.iter().any(|c| c.0 == value),
            Range::Number { min, max, step } => value
                .parse::<i64>()
                .is_ok_and(|n| n >= *min && n <= *max && (n - min) % (*step).max(1) == 0),
            Range::Text => value.len() <= 64 && value.chars().all(|c| !c.is_control()),
        }
    }
}

impl Settings {
    pub fn setting(&self, keyword: &str) -> Option<&DriverSetting> {
        self.driver.iter().find(|s| s.keyword.eq_ignore_ascii_case(keyword))
    }

    fn setting_mut(&mut self, keyword: &str) -> Option<&mut DriverSetting> {
        self.driver.iter_mut().find(|s| s.keyword.eq_ignore_ascii_case(keyword))
    }

    fn families(&mut self) -> impl Iterator<Item = &mut Family> {
        self.v4.iter_mut().chain(self.v6.iter_mut())
    }

    fn set_metric(&mut self, metric: Option<u32>) {
        self.families().for_each(|f| f.metric = metric);
    }

    pub fn edit(&mut self, edit: &Edit) -> Result<(), String> {
        match edit {
            Edit::Ip(setup) => self.ipv4 = setup.clone(),
            Edit::Dns(servers) => {
                self.dns4.clear();
                self.dns6.clear();
                for server in servers {
                    match server {
                        IpAddr::V4(ip) => self.dns4.push(*ip),
                        IpAddr::V6(ip) => self.dns6.push(*ip),
                    }
                }
            }
            Edit::Mtu(mtu) => {
                if !(576..=self.link_mtu).contains(mtu) {
                    return Err(format!("The MTU must be from 576 to {}.", self.link_mtu));
                }
                if let Some(v4) = &mut self.v4 {
                    v4.mtu = *mtu;
                }
                if let Some(v6) = &mut self.v6 {
                    // IPv6 does not work below 1280.
                    v6.mtu = (*mtu).max(1280);
                }
            }
            Edit::Mac(mac) => {
                let value = mac.map(|m| format_mac(&m).replace('-', ""));
                match self.setting_mut(MAC_KEYWORD) {
                    Some(setting) => setting.value = value,
                    None => return Err("This driver can't change the MAC address.".into()),
                }
            }
            Edit::Driver(keyword, value) => {
                let setting = self
                    .setting_mut(keyword)
                    .ok_or_else(|| format!("The driver has no setting called {keyword}."))?;
                if !setting.accepts(value) {
                    return Err(format!("{value} is not a valid value for {}.", setting.label));
                }
                setting.value = Some(value.clone());
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    Ip(Ipv4Setup),
    /// Empty means automatic.
    Dns(Vec<IpAddr>),
    Mtu(u32),
    /// None restores the address built into the hardware.
    Mac(Option<[u8; 6]>),
    Driver(String, String),
}

/// What the app asks its administrator copy to do. Adapters are named by id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    TurnOn(String),
    TurnOff(String),
    Restart(String),
    Set(String, Vec<Edit>),
    Gaming(String),
    Reset(String),
    /// First to last. Empty leaves the order to Windows.
    Order(Vec<String>),
}

impl Command {
    pub fn to_args(&self) -> Vec<String> {
        let one = |verb: &str, id: &String| vec![verb.to_string(), id.clone()];
        match self {
            Command::TurnOn(id) => one("on", id),
            Command::TurnOff(id) => one("off", id),
            Command::Restart(id) => one("restart", id),
            Command::Gaming(id) => one("gaming", id),
            Command::Reset(id) => one("reset", id),
            Command::Order(ids) => ["order".to_string()].into_iter().chain(ids.clone()).collect(),
            Command::Set(id, edits) => {
                let mut args = one("set", id);
                args.extend(edits.iter().map(Edit::to_arg));
                args
            }
        }
    }

    pub fn from_args(args: &[String]) -> Option<Command> {
        let (verb, rest) = args.split_first()?;
        if verb == "order" {
            return rest.iter().all(|id| is_id(id)).then(|| Command::Order(rest.to_vec()));
        }
        let (id, rest) = rest.split_first()?;
        if !is_id(id) || (verb != "set" && !rest.is_empty()) {
            return None;
        }
        let id = id.clone();
        Some(match verb.as_str() {
            "on" => Command::TurnOn(id),
            "off" => Command::TurnOff(id),
            "restart" => Command::Restart(id),
            "gaming" => Command::Gaming(id),
            "reset" => Command::Reset(id),
            "set" => {
                Command::Set(id, rest.iter().map(|a| Edit::from_arg(a)).collect::<Option<_>>()?)
            }
            _ => return None,
        })
    }
}

/// Quotes one argument the way Windows programs take them apart again.
pub fn quote(arg: &str) -> String {
    let mut quoted = String::from("\"");
    let mut slashes = 0;
    for c in arg.chars() {
        // Backslashes only count as special in front of a quote.
        if c == '"' {
            quoted.push_str(&"\\".repeat(slashes + 1));
        }
        slashes = if c == '\\' { slashes + 1 } else { 0 };
        quoted.push(c);
    }
    quoted.push_str(&"\\".repeat(slashes));
    quoted.push('"');
    quoted
}

/// An interface GUID in braces. It ends up in registry paths, so be strict.
fn is_id(text: &str) -> bool {
    text.len() == 38
        && text.starts_with('{')
        && text.ends_with('}')
        && text[1..37].bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

impl Edit {
    fn to_arg(&self) -> String {
        match self {
            Edit::Ip(Ipv4Setup::Automatic) => "ip=auto".into(),
            Edit::Ip(Ipv4Setup::Manual { addresses, gateways }) => {
                let addresses = addresses.iter().map(|(ip, prefix)| format!("{ip}/{prefix}"));
                format!("ip={};{}", join(addresses), join(gateways))
            }
            Edit::Dns(servers) if servers.is_empty() => "dns=auto".into(),
            Edit::Dns(servers) => format!("dns={}", join(servers)),
            Edit::Mtu(mtu) => format!("mtu={mtu}"),
            Edit::Mac(None) => "mac=auto".into(),
            Edit::Mac(Some(mac)) => format!("mac={}", format_mac(mac)),
            Edit::Driver(keyword, value) => format!("driver={keyword}={value}"),
        }
    }

    fn from_arg(arg: &str) -> Option<Edit> {
        fn list<T: std::str::FromStr>(text: &str) -> Option<Vec<T>> {
            text.split(',').filter(|t| !t.is_empty()).map(|t| t.parse().ok()).collect()
        }
        let (key, value) = arg.split_once('=')?;
        Some(match (key, value) {
            ("ip", "auto") => Edit::Ip(Ipv4Setup::Automatic),
            ("ip", _) => {
                let (addresses, gateways) = value.split_once(';')?;
                let addresses: Vec<_> = addresses
                    .split(',')
                    .map(|a| {
                        let (ip, prefix) = a.split_once('/')?;
                        let prefix = prefix.parse().ok().filter(|p| (1..=32).contains(p))?;
                        Some((ip.parse().ok()?, prefix))
                    })
                    .collect::<Option<_>>()?;
                Edit::Ip(Ipv4Setup::Manual { addresses, gateways: list(gateways)? })
            }
            ("dns", "auto") => Edit::Dns(vec![]),
            ("dns", _) => Edit::Dns(list(value)?),
            ("mtu", _) => Edit::Mtu(value.parse().ok()?),
            ("mac", "auto") => Edit::Mac(None),
            ("mac", _) => Edit::Mac(Some(parse_mac(value).ok()?)),
            ("driver", _) => {
                let (keyword, value) = value.split_once('=')?;
                Edit::Driver(keyword.into(), value.into())
            }
            _ => return None,
        })
    }
}

/// One adapter's settings now, and as they should become.
#[derive(Clone, Debug)]
pub struct Target {
    pub adapter: Adapter,
    pub from: Settings,
    pub to: Settings,
}

impl Target {
    pub fn new(adapter: Adapter, settings: Settings) -> Target {
        Target { adapter, to: settings.clone(), from: settings }
    }
}

/// Applies a settings command to `all`, which holds every adapter that is on.
pub fn change(command: &Command, all: &mut [Target]) -> Result<(), String> {
    fn find<'a>(all: &'a mut [Target], id: &str) -> Result<&'a mut Target, String> {
        all.iter_mut()
            .find(|t| t.adapter.id.eq_ignore_ascii_case(id))
            .ok_or_else(|| "This adapter is turned off or no longer there.".into())
    }
    match command {
        Command::TurnOn(_) | Command::TurnOff(_) | Command::Restart(_) => {}
        Command::Set(id, edits) => {
            let target = find(all, id)?;
            for edit in edits {
                target.to.edit(edit)?;
            }
        }
        Command::Gaming(id) => {
            gaming(&mut find(all, id)?.to);
            if cable_first(all, id) == Some(false) {
                let mut rest: Vec<_> = all
                    .iter()
                    .filter(|t| !t.adapter.id.eq_ignore_ascii_case(id))
                    .map(|t| (t.adapter.metric.unwrap_or(u32::MAX), t.adapter.id.clone()))
                    .collect();
                rest.sort();
                let ids: Vec<_> =
                    [id.clone()].into_iter().chain(rest.into_iter().map(|r| r.1)).collect();
                order(all, &ids);
            }
        }
        Command::Reset(id) => {
            reset(&mut find(all, id)?.to);
            // The order only means something across all adapters.
            order(all, &[]);
        }
        Command::Order(ids) => order(all, ids),
    }
    Ok(())
}

fn order(all: &mut [Target], ids: &[String]) {
    for target in all {
        let place = ids.iter().position(|id| target.adapter.id.eq_ignore_ascii_case(id));
        match place {
            Some(place) => target.to.set_metric(Some(10 + place as u32 * ORDER_STEP)),
            None if ids.is_empty() => target.to.set_metric(None),
            None => {}
        }
    }
}

/// Settings that delay packets to save processor time or power, and what each
/// one does. The starred names are Windows standards, the others are used by
/// Realtek and Intel. In all of them 0 is off, which is best for gaming.
const DELAYS: [(&str, &str); 10] = [
    (
        "*InterruptModeration",
        "Holds packets back to handle several at once. Off means less delay and a little more \
         processor use.",
    ),
    ("*EEE", "Lets the adapter doze between packets. Waking up adds delay."),
    ("*SelectiveSuspend", "Lets Windows put an idle adapter to sleep. Waking up adds delay."),
    ("*NicAutoPowerSaver", "Lets the adapter save power by itself. Waking up adds delay."),
    ("AdvancedEEE", "A deeper form of dozing between packets. Waking up adds delay."),
    ("EEELinkAdvertisement", "Lets the adapter doze between packets. Waking up adds delay."),
    ("EnableGreenEthernet", "Lowers the power of the cable signal, which can make it less stable."),
    ("GigaLite", "Allows a slower, simpler link in place of a full gigabit one."),
    ("PowerSavingMode", "Lets the adapter save power while it is quiet. Waking up adds delay."),
    ("ULPMode", "Lets the adapter go into a very low power state. Waking up adds delay."),
];

/// What a gaming setting does, or None when gaming leaves the setting alone.
fn delay(setting: &DriverSetting) -> Option<&'static str> {
    let (_, why) = DELAYS.iter().find(|d| setting.keyword.eq_ignore_ascii_case(d.0))?;
    (matches!(setting.range, Range::Choice(_)) && setting.accepts("0")).then_some(why)
}

fn gaming(settings: &mut Settings) {
    for setting in &mut settings.driver {
        if delay(setting).is_some() {
            setting.value = Some("0".into());
        }
    }
}

/// Whether Windows uses this cable before every Wi-Fi adapter. None when the
/// question does not come up.
fn cable_first(all: &[Target], id: &str) -> Option<bool> {
    let this = all.iter().find(|t| t.adapter.id.eq_ignore_ascii_case(id))?;
    let mut wifi = all.iter().filter(|t| t.adapter.kind == "Wi-Fi").peekable();
    wifi.peek()?;
    if !this.adapter.physical || this.adapter.kind != "Ethernet" {
        return None;
    }
    let cost = |t: &Target| {
        // The metric Windows gives the route of a manual gateway.
        let manual =
            matches!(&t.from.ipv4, Ipv4Setup::Manual { gateways, .. } if !gateways.is_empty());
        t.adapter.metric.map(|m| m + if manual { 256 } else { 0 })
    };
    let own = cost(this);
    Some(wifi.all(|t| own.zip(cost(t)).is_some_and(|(own, other)| own < other)))
}

/// One gaming setting, rated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub label: String,
    pub now: String,
    pub best: String,
    pub good: bool,
    pub why: &'static str,
}

/// Rates everything the gaming command looks at, also what is already right.
pub fn check_gaming(id: &str, all: &[Target]) -> Vec<Check> {
    let Some(target) = all.iter().find(|t| t.adapter.id.eq_ignore_ascii_case(id)) else {
        return vec![];
    };
    let mut checks: Vec<_> = target
        .from
        .driver
        .iter()
        .filter_map(|s| {
            Some(Check {
                why: delay(s)?,
                label: s.label.clone(),
                now: s.show(s.value.as_deref()),
                best: s.show(Some("0")),
                good: s.value.as_deref() == Some("0"),
            })
        })
        .collect();
    if let Some(good) = cable_first(all, id) {
        checks.push(Check {
            label: "Adapter order".into(),
            now: if good { "Cable first" } else { "Wi-Fi first" }.into(),
            best: "Cable first".into(),
            good,
            why: "A cable has steadier delay than Wi-Fi, so Windows should use it when both are \
                  connected.",
        });
    }
    // What needs attention comes first.
    checks.sort_by_key(|c| c.good);
    checks
}

fn reset(settings: &mut Settings) {
    settings.ipv4 = Ipv4Setup::Automatic;
    settings.dns4.clear();
    settings.dns6.clear();
    let mtu = settings.link_mtu;
    settings.families().for_each(|f| f.mtu = mtu);
    for setting in &mut settings.driver {
        if setting.keyword.eq_ignore_ascii_case(MAC_KEYWORD) {
            setting.value = None;
        } else if setting.value.is_some() && setting.default.is_some() {
            setting.value = setting.default.clone();
        }
    }
}

/// The differences in words, for the person to check.
pub fn describe(targets: &[Target]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut order_changed = false;
    for Target { adapter, from, to } in targets {
        let mut line = |label: &str, a: String, b: String| {
            if a != b {
                lines.push(format!("{}, {label}: {a} \u{2192} {b}", adapter.name));
            }
        };
        let ip = |s: &Settings| match &s.ipv4 {
            Ipv4Setup::Automatic => "automatic".to_string(),
            Ipv4Setup::Manual { addresses, gateways } => {
                let all = join(addresses.iter().map(|a| a.0));
                if gateways.is_empty() { all } else { format!("{all} via {}", join(gateways)) }
            }
        };
        line("IP address", ip(from), ip(to));
        let dns = |s: &Settings| {
            let all: Vec<IpAddr> = (s.dns4.iter().map(|&ip| ip.into()))
                .chain(s.dns6.iter().map(|&ip| ip.into()))
                .collect();
            if all.is_empty() { "automatic".to_string() } else { join(all) }
        };
        line("DNS", dns(from), dns(to));
        let mtu = |s: &Settings| {
            s.v4.as_ref().or(s.v6.as_ref()).map(|f| f.mtu.to_string()).unwrap_or_default()
        };
        line("MTU", mtu(from), mtu(to));
        for (a, b) in from.driver.iter().zip(&to.driver) {
            line(&a.label, a.show(a.value.as_deref()), b.show(b.value.as_deref()));
        }
        let metrics =
            |s: &Settings| (s.v4.as_ref().map(|f| f.metric), s.v6.as_ref().map(|f| f.metric));
        order_changed |= metrics(from) != metrics(to);
    }
    if order_changed {
        let mut names: Vec<_> = targets
            .iter()
            .filter_map(|t| {
                let family = t.to.v4.as_ref().or(t.to.v6.as_ref())?;
                Some((family.metric?, t.adapter.name.as_str()))
            })
            .collect();
        names.sort();
        lines.push(if names.is_empty() {
            "Adapter order: chosen by Windows".into()
        } else {
            let names: Vec<_> = names.into_iter().map(|n| n.1).collect();
            format!("Adapter order: {}", names.join(", then "))
        });
    }
    lines
}

/// One action on the system. The commands hold only numbers and addresses,
/// never text a person typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Stores these driver values, then restarts the adapter to load them.
    Driver(Vec<(String, Option<String>)>),
    Netsh(String),
    PowerShell(String),
}

/// The steps that turn `from` into `to` on the interface with this number.
pub fn plan(from: &Settings, to: &Settings, index: u32) -> Vec<Step> {
    let mut steps = Vec::new();

    // First, because the restart interrupts the network settings.
    let driver: Vec<_> = to
        .driver
        .iter()
        .filter(|s| from.setting(&s.keyword).is_none_or(|old| old.value != s.value))
        .map(|s| (s.keyword.clone(), s.value.clone()))
        .collect();
    if !driver.is_empty() {
        steps.push(Step::Driver(driver));
    }

    let mut netsh = |text: String| steps.push(Step::Netsh(format!("interface {text}")));
    if from.ipv4 != to.ipv4 {
        match &to.ipv4 {
            Ipv4Setup::Automatic => netsh(format!("ipv4 set address name={index} source=dhcp")),
            Ipv4Setup::Manual { addresses, gateways } => {
                let gateway = gateways.first().map_or("none".into(), Ipv4Addr::to_string);
                for (i, (ip, prefix)) in addresses.iter().enumerate() {
                    let mask = mask(*prefix);
                    netsh(if i == 0 {
                        format!(
                            "ipv4 set address name={index} source=static address={ip} mask={mask} gateway={gateway}"
                        )
                    } else {
                        format!("ipv4 add address name={index} address={ip} mask={mask}")
                    });
                }
                for gateway in gateways.iter().skip(1) {
                    netsh(format!("ipv4 add address name={index} gateway={gateway}"));
                }
            }
        }
    }
    let dns = [
        ("ipv4", from.dns4 != to.dns4, to.dns4.iter().map(|d| d.to_string()).collect::<Vec<_>>()),
        ("ipv6", from.dns6 != to.dns6, to.dns6.iter().map(|d| d.to_string()).collect()),
    ];
    for (family, changed, servers) in dns {
        if !changed {
            continue;
        }
        if servers.is_empty() {
            netsh(format!("{family} set dnsservers name={index} source=dhcp"));
        }
        for (i, server) in servers.iter().enumerate() {
            // Skip the test of each server, which can take many seconds.
            netsh(if i == 0 {
                format!(
                    "{family} set dnsservers name={index} source=static address={server} validate=no"
                )
            } else {
                let place = i + 1;
                format!(
                    "{family} add dnsservers name={index} address={server} index={place} validate=no"
                )
            });
        }
    }

    // Set-NetIPInterface stores these for after a restart too, which the plain
    // Windows call does not promise.
    let mut commands = Vec::new();
    for (name, old, new) in [("IPv4", &from.v4, &to.v4), ("IPv6", &from.v6, &to.v6)] {
        let (Some(old), Some(new)) = (old, new) else {
            continue;
        };
        let mut options = String::new();
        if old.metric != new.metric {
            options += &match new.metric {
                Some(metric) => format!(" -InterfaceMetric {metric}"),
                None => " -AutomaticMetric Enabled".into(),
            };
        }
        if old.mtu != new.mtu {
            options += &format!(" -NlMtuBytes {}", new.mtu);
        }
        if !options.is_empty() {
            commands.push(format!(
                "Set-NetIPInterface -InterfaceIndex {index} -AddressFamily {name}{options}"
            ));
        }
    }
    if !commands.is_empty() {
        steps.push(Step::PowerShell(commands.join("; ")));
    }
    steps
}

/// Checks a manual IPv4 setup as typed. The gateway may be empty.
pub fn parse_ipv4(ip: &str, mask: &str, gateway: &str) -> Result<Ipv4Setup, String> {
    let address: Ipv4Addr =
        ip.trim().parse().map_err(|_| "Enter an IP address like 192.168.1.20.")?;
    let prefix = parse_mask(mask)?;
    let bits = |ip: Ipv4Addr| u32::from(ip) & u32::from(crate::mask(prefix));
    if address.is_unspecified()
        || address.is_loopback()
        || address.is_multicast()
        || address.is_broadcast()
        || (prefix < 31
            && (u32::from(address) == bits(address)
                || u32::from(address) == bits(address) | !u32::from(crate::mask(prefix))))
    {
        return Err(format!("{address} can't be used as an address for this PC."));
    }
    let mut gateways = Vec::new();
    if !gateway.trim().is_empty() {
        let gateway: Ipv4Addr = gateway
            .trim()
            .parse()
            .map_err(|_| "Enter a gateway like 192.168.1.1, or leave it empty.")?;
        if gateway == address {
            return Err("The gateway must differ from the IP address.".into());
        }
        if bits(gateway) != bits(address) {
            return Err(format!("The gateway {gateway} is not on the same network as {address}."));
        }
        gateways.push(gateway);
    }
    Ok(Ipv4Setup::Manual { addresses: vec![(address, prefix)], gateways })
}

/// Takes `255.255.255.0`, `24` or `/24`.
fn parse_mask(text: &str) -> Result<u8, String> {
    let text = text.trim().trim_start_matches('/');
    let prefix = match text.parse::<u8>() {
        Ok(prefix) => Some(prefix),
        Err(_) => text.parse::<Ipv4Addr>().ok().and_then(|m| {
            let ones = u32::from(m).leading_ones();
            (u32::from(m) == u32::from(crate::mask(ones as u8))).then_some(ones as u8)
        }),
    };
    prefix
        .filter(|p| (1..=32).contains(p))
        .ok_or_else(|| "Enter a subnet mask like 255.255.255.0.".into())
}

pub fn parse_dns(first: &str, second: &str) -> Result<Vec<IpAddr>, String> {
    let servers = [first, second]
        .into_iter()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| t.parse().map_err(|_| format!("{t} is not a DNS server address like 1.1.1.1.")))
        .collect::<Result<Vec<_>, String>>()?;
    if servers.is_empty() {
        return Err("Enter at least one DNS server, or choose automatic.".into());
    }
    Ok(servers)
}

pub fn parse_mac(text: &str) -> Result<[u8; 6], String> {
    let digits: String = text.chars().filter(|c| !matches!(c, '-' | ':' | ' ')).collect();
    let mut mac = [0; 6];
    if digits.len() != 12 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Enter a MAC address like 02-1A-2B-3C-4D-5E.".into());
    }
    for (i, byte) in mac.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&digits[i * 2..i * 2 + 2], 16).unwrap_or(0);
    }
    if mac[0] & 1 != 0 || mac == [0; 6] {
        return Err("This MAC address is reserved. The second digit must be even.".into());
    }
    Ok(mac)
}

/// True when settings can be read and changed.
pub fn is_on(adapter: &Adapter) -> bool {
    matches!(adapter.state, State::Connected | State::Disconnected)
}

fn join<T: ToString>(items: impl IntoIterator<Item = T>) -> String {
    items.into_iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAN: &str = "{11111111-2222-3333-4444-555555555555}";
    const WIFI: &str = "{66666666-7777-8888-9999-AAAAAAAAAAAA}";

    fn choice(keyword: &str, default: &str, value: &str) -> DriverSetting {
        DriverSetting {
            keyword: keyword.into(),
            label: keyword.trim_start_matches('*').into(),
            range: Range::Choice(vec![
                ("0".into(), "Disabled".into()),
                ("1".into(), "Enabled".into()),
            ]),
            default: Some(default.into()),
            value: Some(value.into()),
        }
    }

    fn settings() -> Settings {
        Settings {
            ipv4: manual("192.168.1.20", "24", "192.168.1.1"),
            dns4: vec![Ipv4Addr::new(1, 1, 1, 1)],
            dns6: vec![],
            v4: Some(Family { metric: None, mtu: 1500 }),
            v6: Some(Family { metric: None, mtu: 1500 }),
            link_mtu: 1500,
            driver: vec![
                choice("*InterruptModeration", "1", "1"),
                choice("*FlowControl", "1", "1"),
                choice("GigaLite", "1", "0"),
                DriverSetting {
                    keyword: MAC_KEYWORD.into(),
                    label: "Network Address".into(),
                    range: Range::Text,
                    default: None,
                    value: None,
                },
            ],
        }
    }

    fn manual(ip: &str, mask: &str, gateway: &str) -> Ipv4Setup {
        parse_ipv4(ip, mask, gateway).unwrap()
    }

    fn target(id: &str, name: &str, kind: &'static str) -> Target {
        let adapter = Adapter {
            id: id.into(),
            name: name.into(),
            kind,
            physical: true,
            ..Adapter::default()
        };
        Target::new(adapter, settings())
    }

    fn metric(t: &Target) -> Option<u32> {
        t.to.v4.as_ref().unwrap().metric
    }

    #[test]
    fn commands_survive_the_command_line() {
        let commands = [
            Command::TurnOff(LAN.into()),
            Command::Order(vec![LAN.into(), WIFI.into()]),
            Command::Order(vec![]),
            Command::Set(
                LAN.into(),
                vec![
                    Edit::Ip(manual("10.0.0.5", "255.255.0.0", "")),
                    Edit::Ip(Ipv4Setup::Automatic),
                    Edit::Dns(vec!["1.1.1.1".parse().unwrap(), "2606:4700::1111".parse().unwrap()]),
                    Edit::Dns(vec![]),
                    Edit::Mtu(1400),
                    Edit::Mac(Some([2, 0, 0, 0, 0, 1])),
                    Edit::Mac(None),
                    Edit::Driver("*FlowControl".into(), "a=b c".into()),
                ],
            ),
        ];
        for command in commands {
            assert_eq!(Command::from_args(&command.to_args()), Some(command));
        }
    }

    #[test]
    fn bad_commands_are_refused() {
        let refused = |args: &[&str]| {
            let args: Vec<_> = args.iter().map(|a| a.to_string()).collect();
            assert_eq!(Command::from_args(&args), None, "{args:?}");
        };
        refused(&[]);
        refused(&["off"]);
        refused(&["off", r"{11111111-2222-3333-4444-55555555\..\}"]);
        refused(&["off", LAN, "extra"]);
        refused(&["set", LAN, "ip=1.2.3.4/40;"]);
        refused(&["set", LAN, "dns=1.1.1.1&calc"]);
    }

    #[test]
    fn no_difference_means_no_steps() {
        assert_eq!(plan(&settings(), &settings(), 5), []);
    }

    #[test]
    fn manual_address_steps() {
        let mut to = settings();
        to.edit(&Edit::Ip(manual("10.0.0.5", "255.255.0.0", ""))).unwrap();
        to.edit(&Edit::Dns(vec!["9.9.9.9".parse().unwrap(), "8.8.8.8".parse().unwrap()])).unwrap();
        let steps = [
            "interface ipv4 set address name=5 source=static address=10.0.0.5 mask=255.255.0.0 gateway=none",
            "interface ipv4 set dnsservers name=5 source=static address=9.9.9.9 validate=no",
            "interface ipv4 add dnsservers name=5 address=8.8.8.8 index=2 validate=no",
        ];
        assert_eq!(plan(&settings(), &to, 5), steps.map(|s| Step::Netsh(s.into())));
    }

    #[test]
    fn undo_restores_every_address() {
        let mut from = settings();
        from.ipv4 = Ipv4Setup::Manual {
            addresses: vec![(Ipv4Addr::new(10, 0, 0, 5), 24), (Ipv4Addr::new(10, 0, 1, 5), 24)],
            gateways: vec![Ipv4Addr::new(10, 0, 0, 1), Ipv4Addr::new(10, 0, 1, 1)],
        };
        let mut changed = from.clone();
        changed.edit(&Edit::Ip(Ipv4Setup::Automatic)).unwrap();
        let steps = [
            "interface ipv4 set address name=5 source=static address=10.0.0.5 mask=255.255.255.0 gateway=10.0.0.1",
            "interface ipv4 add address name=5 address=10.0.1.5 mask=255.255.255.0",
            "interface ipv4 add address name=5 gateway=10.0.1.1",
        ];
        assert_eq!(plan(&changed, &from, 5), steps.map(|s| Step::Netsh(s.into())));
    }

    #[test]
    fn metric_and_mtu_steps() {
        let mut to = settings();
        to.edit(&Edit::Mtu(1000)).unwrap();
        to.set_metric(Some(10));
        let expected = "Set-NetIPInterface -InterfaceIndex 5 -AddressFamily IPv4 -InterfaceMetric 10 -NlMtuBytes 1000; \
             Set-NetIPInterface -InterfaceIndex 5 -AddressFamily IPv6 -InterfaceMetric 10 -NlMtuBytes 1280";
        assert_eq!(plan(&settings(), &to, 5), [Step::PowerShell(expected.into())]);
        assert!(
            plan(&to, &settings(), 5)[0].eq(&Step::PowerShell(
                expected
                    .replace("-InterfaceMetric 10", "-AutomaticMetric Enabled")
                    .replace("1000", "1500")
                    .replace("1280", "1500")
            ))
        );
    }

    #[test]
    fn mtu_limits() {
        assert!(settings().edit(&Edit::Mtu(1501)).is_err());
        assert!(settings().edit(&Edit::Mtu(500)).is_err());
    }

    #[test]
    fn gaming_turns_off_delays_and_puts_the_cable_first() {
        let mut all = [target(WIFI, "Wi-Fi", "Wi-Fi"), target(LAN, "LAN", "Ethernet")];
        change(&Command::Gaming(LAN.into()), &mut all).unwrap();
        assert_eq!((metric(&all[1]), metric(&all[0])), (Some(10), Some(310)));
        assert_eq!(
            describe(&all),
            [
                "LAN, InterruptModeration: Enabled \u{2192} Disabled",
                "Adapter order: LAN, then Wi-Fi"
            ]
        );
        // The other adapter's driver stays as it was.
        assert_eq!(all[0].from.driver, all[0].to.driver);
    }

    #[test]
    fn gaming_checks_show_good_and_bad() {
        let mut all = [target(WIFI, "Wi-Fi", "Wi-Fi"), target(LAN, "LAN", "Ethernet")];
        let rated = |all: &[Target], id| -> Vec<_> {
            check_gaming(id, all).into_iter().map(|c| (c.label, c.good)).collect()
        };
        let row = |label: &str, good| (label.to_string(), good);
        // Automatic addresses on Wi-Fi, a manual gateway on the cable.
        all[0].from.ipv4 = Ipv4Setup::Automatic;
        (all[0].adapter.metric, all[1].adapter.metric) = (Some(55), Some(35));
        assert_eq!(
            rated(&all, LAN),
            [row("InterruptModeration", false), row("Adapter order", false), row("GigaLite", true)]
        );
        assert_eq!(rated(&all, WIFI), [row("InterruptModeration", false), row("GigaLite", true)]);

        // Without the manual gateway the cable already comes first.
        all[1].from.ipv4 = Ipv4Setup::Automatic;
        assert_eq!(rated(&all, LAN)[2], row("Adapter order", true));
        change(&Command::Gaming(LAN.into()), &mut all).unwrap();
        assert_eq!(metric(&all[0]), None);
    }

    #[test]
    fn gaming_leaves_nothing_to_improve() {
        let mut all = [target(WIFI, "Wi-Fi", "Wi-Fi"), target(LAN, "LAN", "Ethernet")];
        change(&Command::Gaming(LAN.into()), &mut all).unwrap();
        for t in &mut all {
            t.from = t.to.clone();
            t.adapter.metric = t.to.v4.as_ref().unwrap().metric;
        }
        assert!(check_gaming(LAN, &all).iter().all(|c| c.good));
        assert!(describe(&all).is_empty());
    }

    #[test]
    fn gaming_on_wifi_leaves_the_order_alone() {
        let mut all = [target(WIFI, "Wi-Fi", "Wi-Fi"), target(LAN, "LAN", "Ethernet")];
        change(&Command::Gaming(WIFI.into()), &mut all).unwrap();
        assert_eq!((metric(&all[1]), metric(&all[0])), (None, None));
    }

    #[test]
    fn reset_undoes_gaming_and_manual_settings() {
        let mut all = [target(WIFI, "Wi-Fi", "Wi-Fi"), target(LAN, "LAN", "Ethernet")];
        change(&Command::Gaming(LAN.into()), &mut all).unwrap();
        all[1].to.edit(&Edit::Mac(Some([2, 0, 0, 0, 0, 1]))).unwrap();
        change(&Command::Reset(LAN.into()), &mut all).unwrap();
        let lan = &all[1].to;
        assert_eq!(lan.ipv4, Ipv4Setup::Automatic);
        assert!(lan.dns4.is_empty());
        let values: Vec<_> = lan.driver.iter().map(|s| s.value.as_deref()).collect();
        assert_eq!(values, [Some("1"), Some("1"), Some("1"), None]);
        assert_eq!((metric(&all[0]), metric(&all[1])), (None, None));
    }

    #[test]
    fn driver_values_are_checked() {
        let mut s = settings();
        assert!(s.edit(&Edit::Driver("*FlowControl".into(), "7".into())).is_err());
        assert!(s.edit(&Edit::Driver("Unknown".into(), "0".into())).is_err());
        s.driver[1].range = Range::Number { min: 32, max: 512, step: 8 };
        assert!(s.edit(&Edit::Driver("*FlowControl".into(), "40".into())).is_ok());
        assert!(s.edit(&Edit::Driver("*FlowControl".into(), "41".into())).is_err());
    }

    #[test]
    fn typed_addresses() {
        assert!(parse_ipv4("192.168.1.20", "255.255.255.0", "192.168.2.1").is_err());
        assert!(parse_ipv4("192.168.1.0", "24", "").is_err());
        assert!(parse_ipv4("192.168.1.255", "24", "").is_err());
        assert!(parse_ipv4("192.168.1.20", "255.0.255.0", "").is_err());
        assert!(parse_ipv4("192.168.1", "24", "").is_err());
        assert_eq!(parse_mac("02:1a:2b:3c:4d:5e"), Ok([2, 0x1a, 0x2b, 0x3c, 0x4d, 0x5e]));
        assert!(parse_mac("01-1a-2b-3c-4d-5e").is_err());
        assert!(parse_dns("", " ").is_err());
    }

    #[test]
    fn quoting() {
        assert_eq!(quote("a b"), r#""a b""#);
        assert_eq!(quote(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quote(r"a\"), r#""a\\""#);
        assert_eq!(quote(r#"a\"b"#), r#""a\\\"b""#);
    }
}
