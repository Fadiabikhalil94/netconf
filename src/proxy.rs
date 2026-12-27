//! A proxy on this PC that sends traffic out through chosen adapters.
//!
//! Each internet connection is called a line. An app that was given a line of
//! its own always uses that one. All others share the lines that are enabled:
//! each site stays on one line, so that it doesn't see the address change, and
//! new sites go to the least busy line. The port understands both SOCKS5 and
//! HTTP proxy requests.

use std::collections::HashMap;
use std::io::{self, ErrorKind, Read, Write};
use std::net::*;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

/// The addresses that lead out through one adapter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Route {
    pub index: u32,
    pub v4: Option<Ipv4Addr>,
    pub v6: Option<Ipv6Addr>,
}

pub struct Line {
    pub id: String,
    /// Whether apps without a line of their own may use it.
    enabled: AtomicBool,
    /// None while the adapter has no internet address.
    route: Mutex<Option<Route>>,
    /// Set while the line seems to have no internet. It is then the last choice.
    resting: Mutex<Option<Instant>>,
    pub active: AtomicU32,
    pub sent: AtomicU64,
    pub received: AtomicU64,
}

impl Line {
    pub fn new(id: String, enabled: bool) -> Line {
        Line {
            id,
            enabled: enabled.into(),
            route: Mutex::default(),
            resting: Mutex::default(),
            active: AtomicU32::new(0),
            sent: AtomicU64::new(0),
            received: AtomicU64::new(0),
        }
    }

    /// Decides about new connections. `Proxy::cut` ends the open ones.
    pub fn enable(&self, on: bool) {
        self.enabled.store(on, Relaxed);
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Relaxed)
    }

    pub fn set_route(&self, route: Option<Route>) {
        *lock(&self.route) = route;
    }

    pub fn connected(&self) -> bool {
        lock(&self.route).is_some()
    }

    pub fn ready(&self) -> bool {
        self.enabled() && self.connected()
    }

    /// True after another line reached a server that this one could not.
    pub fn resting(&self) -> bool {
        lock(&self.resting).is_some_and(|end| Instant::now() < end)
    }

    fn rest(&self, on: bool) {
        *lock(&self.resting) = on.then(|| Instant::now() + REST);
    }
}

/// How long a line without internet is left alone before it is tried again.
const REST: Duration = Duration::from_secs(30);

/// A site stays on its line up to this many connections at once. Apps that
/// open more are downloading, and gain from the other lines.
const PER_SITE: u32 = 6;

/// Where the settings script for Windows is, on the port of the proxy.
pub const SCRIPT: &str = "/proxy.pac";

/// Opens a connection to `SocketAddr` that leaves through `Route`.
pub type Dial = fn(&Route, SocketAddr) -> io::Result<TcpStream>;

/// Names the app that connected from the first port to the second one, by its
/// file, in lower case.
pub type Owner = fn(u16, u16) -> Option<String>;

/// More than any sensible use, and few enough not to exhaust the PC.
const MAX_CONNECTIONS: usize = 1024;

struct Open {
    number: usize,
    line: usize,
    app: Option<String>,
    /// Set when the app has this line for itself.
    own: bool,
    client: Arc<TcpStream>,
    server: Arc<TcpStream>,
}

struct Shared {
    /// Lines are only ever added, so a position keeps its meaning.
    lines: Mutex<Vec<Arc<Line>>>,
    dial: Dial,
    owner: Owner,
    /// Which line, by its id, belongs to an app.
    rules: Mutex<HashMap<String, String>>,
    /// The line that each app used last.
    seen: Mutex<HashMap<String, usize>>,
    stopped: AtomicBool,
    turn: AtomicUsize,
    clients: AtomicUsize,
    open: Mutex<Vec<Open>>,
    sites: Mutex<HashMap<String, Site>>,
}

/// What is remembered about a site.
#[derive(Default)]
struct Site {
    /// The line it stays on.
    home: Option<usize>,
    /// Connections that are open on that line, or being opened.
    busy: u32,
}

/// Counts a connection on a line, from the first attempt until it ends.
struct Use<'a> {
    shared: &'a Shared,
    details: Arc<Line>,
    line: usize,
    /// Set when it counts as one of the connections of a site.
    site: Option<String>,
}

impl Drop for Use<'_> {
    fn drop(&mut self) {
        self.details.active.fetch_sub(1, Relaxed);
        if let Some(site) = &self.site
            && let Some(site) = lock(&self.shared.sites).get_mut(site)
        {
            site.busy = site.busy.saturating_sub(1);
        }
    }
}

/// Runs until it is dropped.
pub struct Proxy {
    shared: Arc<Shared>,
    address: SocketAddr,
}

impl Proxy {
    /// Listens on this PC only.
    pub fn start(port: u16, lines: Vec<Arc<Line>>, dial: Dial, owner: Owner) -> io::Result<Proxy> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .map_err(|e| io::Error::new(e.kind(), format!("Port {port} is not free: {e}")))?;
        let address = listener.local_addr()?;
        let shared = Arc::new(Shared {
            lines: Mutex::new(lines),
            dial,
            owner,
            rules: Mutex::default(),
            seen: Mutex::default(),
            stopped: AtomicBool::new(false),
            turn: AtomicUsize::new(0),
            clients: AtomicUsize::new(0),
            open: Mutex::default(),
            sites: Mutex::default(),
        });
        let worker = shared.clone();
        spawn(move || accept(&worker, &listener))?;
        Ok(Proxy { shared, address })
    }

    /// Adds a line while running, for an adapter that was just plugged in.
    pub fn add(&self, line: Arc<Line>) {
        lock(&self.shared.lines).push(line);
    }

    /// Gives an app a line of its own, or lets it share again.
    pub fn assign(&self, app: &str, line: Option<&str>) {
        let mut rules = lock(&self.shared.rules);
        match line {
            Some(line) => _ = rules.insert(app.into(), line.into()),
            None => _ = rules.remove(app),
        }
        drop(rules);
        lock(&self.shared.seen).remove(app);
        // It connects again by itself, and then the new way.
        self.shared.close(|open| open.app.as_deref() == Some(app));
    }

    /// The id of the line that an app used last.
    pub fn line_of(&self, app: &str) -> Option<String> {
        let line = *lock(&self.shared.seen).get(app)?;
        Some(self.shared.line(line).id.clone())
    }

    /// Ends the shared traffic on a line. Turning a line off should do this
    /// too, because its traffic may cost money.
    pub fn cut(&self, line: &Arc<Line>) {
        let number = lock(&self.shared.lines).iter().position(|l| Arc::ptr_eq(l, line));
        self.shared.close(|open| Some(open.line) == number && !open.own);
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Relaxed);
        self.shared.close(|_| true);
        // Wake the listener so that it sees the flag and lets go of its port.
        _ = TcpStream::connect_timeout(&self.address, Duration::from_millis(200));
    }
}

impl Shared {
    fn line(&self, number: usize) -> Arc<Line> {
        lock(&self.lines)[number].clone()
    }

    fn close(&self, which: impl Fn(&Open) -> bool) {
        for open in lock(&self.open).iter().filter(|o| which(o)) {
            _ = open.client.shutdown(Shutdown::Both);
            _ = open.server.shutdown(Shutdown::Both);
        }
    }

    /// The lines to try, best first.
    fn candidates(&self, own: Option<&str>) -> Vec<usize> {
        let lines = lock(&self.lines);
        if let Some(id) = own {
            // Never fall back to another line, which could cost money.
            let place = lines.iter().position(|l| l.id == id && l.connected());
            return place.into_iter().collect();
        }
        let count = lines.len().max(1);
        let turn = self.turn.fetch_add(1, Relaxed) % count;
        let mut ready: Vec<_> = (0..lines.len()).filter(|&i| lines[i].ready()).collect();
        ready.sort_by_key(|&i| {
            let busy = lines[i].active.load(Relaxed);
            (lines[i].resting(), busy, (i + count - turn) % count)
        });
        ready
    }

    /// Puts the line that a site already uses first, and counts the connection.
    fn settle(&self, name: &str, order: &mut [usize]) -> Option<String> {
        let mut sites = lock(&self.sites);
        if sites.len() > 4096 {
            sites.retain(|_, site| site.busy > 0);
        }
        let site = sites.entry(name.into()).or_default();
        match site.home.and_then(|home| order.iter().position(|&l| l == home)) {
            // Its line is gone or has no internet, so it moves for good.
            None => *site = Site { home: Some(*order.first()?), busy: 0 },
            Some(place) if place > 0 && self.line(order[place]).resting() => {
                *site = Site { home: Some(order[0]), busy: 0 };
            }
            Some(_) if site.busy >= PER_SITE => return None,
            Some(place) => order[..=place].rotate_right(1),
        }
        site.busy += 1;
        Some(name.into())
    }

    fn connect(&self, own: Option<&str>, host: &Host) -> io::Result<(Use<'_>, TcpStream)> {
        let addresses = host.resolve()?;
        let mut order = self.candidates(own);
        let mut site = match host {
            Host::Name(name, _) if own.is_none() => self.settle(&site_of(name), &mut order),
            _ => None,
        };
        // On the last line there is nothing to hurry for.
        let tries = if order.len() > 1 { 2 } else { 3 };
        let mut error = io::Error::new(ErrorKind::NetworkDown, "no line is ready");
        let mut failed: Vec<Arc<Line>> = Vec::new();
        for line in order {
            let details = self.line(line);
            details.active.fetch_add(1, Relaxed);
            let used = Use { shared: self, details: details.clone(), line, site: site.take() };
            let Some(route) = *lock(&details.route) else {
                continue;
            };
            let fits = |a: &&SocketAddr| match a {
                SocketAddr::V4(_) => route.v4.is_some(),
                SocketAddr::V6(_) => route.v6.is_some(),
            };
            let mut tried = false;
            for address in addresses.iter().filter(fits).take(tries) {
                tried = true;
                match (self.dial)(&route, *address) {
                    Ok(stream) => {
                        // The server works, so it is the other lines that don't.
                        failed.iter().for_each(|l| l.rest(true));
                        details.rest(false);
                        return Ok((used, stream));
                    }
                    Err(e) => error = e,
                }
            }
            if tried {
                failed.push(details);
            }
        }
        Err(error)
    }
}

/// The part of a host name that its owner registered, more or less.
fn site_of(host: &str) -> String {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let parts: Vec<_> = host.split('.').collect();
    let count = match parts[..] {
        // Such as example.co.uk.
        [.., second, last] if last.len() == 2 && second.len() <= 3 => 3,
        _ => 2,
    };
    parts[parts.len().saturating_sub(count)..].join(".")
}

/// Tells Windows which traffic to send here. Home networks stay out of it, and
/// when nothing answers here, apps connect as usual.
fn script(port: u16) -> String {
    format!(
        r#"function FindProxyForURL(url, host) {{
  if (host.indexOf(".") < 0 && host.indexOf(":") < 0) return "DIRECT";
  if (/^(10|127|169\.254|192\.168|172\.(1[6-9]|2[0-9]|3[01]))\.[0-9.]+$/.test(host)) return "DIRECT";
  if (/^\[?(::1|f[cde][0-9a-f]*:)/i.test(host) || /\.(local|lan|home)$/i.test(host)) return "DIRECT";
  return "PROXY 127.0.0.1:{port}; DIRECT";
}}
"#
    )
}

fn accept(shared: &Arc<Shared>, listener: &TcpListener) {
    loop {
        let client = listener.accept();
        if shared.stopped.load(Relaxed) {
            return;
        }
        let Ok((client, _)) = client else {
            // Out of sockets, most likely. Wait for some to close.
            thread::sleep(Duration::from_millis(100));
            continue;
        };
        if shared.clients.fetch_add(1, Relaxed) >= MAX_CONNECTIONS {
            shared.clients.fetch_sub(1, Relaxed);
            continue;
        }
        let worker = shared.clone();
        let started = spawn(move || {
            _ = serve(&worker, client);
            worker.clients.fetch_sub(1, Relaxed);
        });
        if started.is_err() {
            shared.clients.fetch_sub(1, Relaxed);
        }
    }
}

fn serve(shared: &Arc<Shared>, client: TcpStream) -> io::Result<()> {
    client.set_nodelay(true)?;
    // Only for the request. An open connection may stay silent for hours.
    client.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut first = [0];
    (&client).read_exact(&mut first)?;
    let request =
        if first[0] == 5 { socks_request(&client)? } else { http_request(&client, first[0])? };

    let app = (shared.owner)(client.peer_addr()?.port(), client.local_addr()?.port());
    let rule = || app.as_ref().and_then(|app| lock(&shared.rules).get(app).cloned());
    let own = rule();
    let (used, server) = match shared.connect(own.as_deref(), &request.host) {
        Ok(connected) => connected,
        Err(error) => {
            (&client).write_all(match request.kind {
                Kind::Socks => &[5, 4, 0, 1, 0, 0, 0, 0, 0, 0],
                _ => b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            })?;
            return Err(error);
        }
    };
    server.set_nodelay(true)?;
    client.set_read_timeout(None)?;
    match request.kind {
        Kind::Socks => (&client).write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])?,
        Kind::Connect => (&client).write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?,
        Kind::Plain => {}
    }
    (&server).write_all(&request.forward)?;

    let (client, server) = (Arc::new(client), Arc::new(server));
    let number = shared.turn.fetch_add(1, Relaxed);
    let details = &used.details;
    details.sent.fetch_add(request.forward.len() as u64, Relaxed);
    let line = used.line;
    if let Some(app) = &app {
        lock(&shared.seen).insert(app.clone(), line);
    }
    lock(&shared.open).push(Open {
        number,
        line,
        app: app.clone(),
        own: own.is_some(),
        client: client.clone(),
        server: server.clone(),
    });
    // The person may have changed something while this one connected.
    let unwanted = own.is_none() && !details.enabled();
    if unwanted || rule() != own || shared.stopped.load(Relaxed) {
        shared.close(|o| o.number == number);
    }

    let upload = {
        let (from, to, line) = (client.clone(), server.clone(), details.clone());
        spawn(move || pump(&from, &to, &line.sent))
    };
    match upload {
        Ok(upload) => {
            pump(&server, &client, &details.received);
            _ = upload.join();
        }
        Err(_) => shared.close(|o| o.number == number),
    }
    lock(&shared.open).retain(|o| o.number != number);
    Ok(())
}

/// Copies until one side ends.
fn pump(mut from: &TcpStream, mut to: &TcpStream, count: &AtomicU64) {
    let mut buffer = vec![0; 32 * 1024];
    loop {
        match from.read(&mut buffer) {
            // A clean end. The other direction may still be busy.
            Ok(0) => {
                _ = to.shutdown(Shutdown::Write);
                return;
            }
            Ok(n) => {
                if to.write_all(&buffer[..n]).is_err() {
                    break;
                }
                count.fetch_add(n as u64, Relaxed);
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    _ = from.shutdown(Shutdown::Both);
    _ = to.shutdown(Shutdown::Both);
}

#[derive(Debug, PartialEq, Eq)]
enum Host {
    Address(SocketAddr),
    Name(String, u16),
}

impl Host {
    fn parse(host: &str, port: u16) -> Host {
        match host.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>() {
            Ok(ip) => Host::Address((ip, port).into()),
            Err(_) => Host::Name(host.into(), port),
        }
    }

    fn resolve(&self) -> io::Result<Vec<SocketAddr>> {
        match self {
            Host::Address(address) => Ok(vec![*address]),
            Host::Name(name, port) => Ok((name.as_str(), *port).to_socket_addrs()?.collect()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Socks,
    Connect,
    Plain,
}

struct Request {
    kind: Kind,
    host: Host,
    /// What the server should get first.
    forward: Vec<u8>,
}

fn bad(text: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, text)
}

/// Reads a SOCKS5 request whose first byte is already gone.
fn socks_request(mut client: &TcpStream) -> io::Result<Request> {
    let mut byte = || {
        let mut b = [0];
        client.read_exact(&mut b).map(|()| b[0])
    };
    let count = byte()?;
    let mut open = false;
    for _ in 0..count {
        open |= byte()? == 0;
    }
    client.write_all(&[5, if open { 0 } else { 0xff }])?;
    if !open {
        return Err(bad("the app insists on a password"));
    }
    let mut head = [0; 4];
    client.read_exact(&mut head)?;
    let host = match head[3] {
        1 => {
            let mut ip = [0; 4];
            client.read_exact(&mut ip)?;
            Ipv4Addr::from(ip).to_string()
        }
        3 => {
            let mut length = [0];
            client.read_exact(&mut length)?;
            let mut name = vec![0; length[0] as usize];
            client.read_exact(&mut name)?;
            String::from_utf8(name).map_err(|_| bad("bad host name"))?
        }
        4 => {
            let mut ip = [0; 16];
            client.read_exact(&mut ip)?;
            Ipv6Addr::from(ip).to_string()
        }
        _ => return Err(bad("bad address type")),
    };
    let mut port = [0; 2];
    client.read_exact(&mut port)?;
    if head[0] != 5 || head[1] != 1 {
        client.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0])?;
        return Err(bad("only outgoing TCP connections are supported"));
    }
    let host = Host::parse(&host, u16::from_be_bytes(port));
    Ok(Request { kind: Kind::Socks, host, forward: vec![] })
}

fn http_request(mut client: &TcpStream, first: u8) -> io::Result<Request> {
    let mut data = vec![first];
    let mut buffer = [0; 4096];
    let end = loop {
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break end + 4;
        }
        let n = client.read(&mut buffer)?;
        if n == 0 || data.len() > 64 * 1024 {
            return Err(bad("incomplete request"));
        }
        data.extend_from_slice(&buffer[..n]);
    };
    match parse_http(&data[..end], &data[end..]) {
        Some(request) => Ok(request),
        None if data.starts_with(format!("GET {SCRIPT}").as_bytes()) => {
            let script = script(client.local_addr()?.port());
            let length = script.len();
            write!(
                client,
                "HTTP/1.1 200 OK\r\nContent-Type: application/x-ns-proxy-autoconfig\r\n\
                 Content-Length: {length}\r\nCache-Control: no-store\r\n\
                 Connection: close\r\n\r\n{script}"
            )?;
            Err(bad("only wanted the script"))
        }
        None => {
            // Also what a web page gets when it tries to talk to this port.
            client.write_all(
                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )?;
            Err(bad("not a proxy request"))
        }
    }
}

fn parse_http(head: &[u8], body: &[u8]) -> Option<Request> {
    let head = std::str::from_utf8(head).ok()?;
    let (line, headers) = head.split_once("\r\n")?;
    let mut parts = line.split(' ');
    let (method, target, version) = (parts.next()?, parts.next()?, parts.next()?);

    if method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = target.rsplit_once(':')?;
        let host = Host::parse(host, port.parse().ok()?);
        return Some(Request { kind: Kind::Connect, host, forward: body.to_vec() });
    }

    let scheme = target.get(..7)?;
    if !scheme.eq_ignore_ascii_case("http://") {
        return None;
    }
    let rest = &target[7..];
    let (authority, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
    let authority = authority.rsplit_once('@').map_or(authority, |a| a.1);
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !port.ends_with(']') => (host, port.parse().ok()?),
        _ => (authority, 80),
    };
    if host.is_empty() {
        return None;
    }
    let slash = if path.starts_with('/') { "" } else { "/" };
    let mut forward = format!("{method} {slash}{path} {version}\r\n");
    for header in headers.split("\r\n").filter(|h| !h.is_empty()) {
        let name = header.split(':').next().unwrap_or_default();
        let ours = ["Connection", "Proxy-Connection", "Proxy-Authorization"];
        if !ours.iter().any(|o| name.eq_ignore_ascii_case(o)) {
            forward += header;
            forward += "\r\n";
        }
    }
    // One request per connection, because the next may be for another server.
    forward += "Connection: close\r\n\r\n";
    let mut forward = forward.into_bytes();
    forward.extend_from_slice(body);
    Some(Request { kind: Kind::Plain, host: Host::parse(host, port), forward })
}

/// These threads need little stack, and there can be many.
fn spawn(work: impl FnOnce() + Send + 'static) -> io::Result<thread::JoinHandle<()>> {
    thread::Builder::new().stack_size(128 * 1024).spawn(work)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Answers each connection with the name of the line it came through.
    fn dial(route: &Route, address: SocketAddr) -> io::Result<TcpStream> {
        if route.index == 9 {
            return Err(ErrorKind::ConnectionRefused.into());
        }
        let stream = TcpStream::connect(address)?;
        (&stream).write_all(&[b'0' + route.index as u8])?;
        Ok(stream)
    }

    fn echo_server() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                thread::spawn(move || io::copy(&mut &stream, &mut &stream));
            }
        });
        address
    }

    fn proxy(indexes: &[u32]) -> Proxy {
        let lines = indexes.iter().map(|&index| {
            let line = Line::new(index.to_string(), true);
            line.set_route(Some(Route { index, v4: Some(Ipv4Addr::LOCALHOST), v6: None }));
            Arc::new(line)
        });
        Proxy::start(0, lines.collect(), dial, |_, _| Some("app.exe".into())).unwrap()
    }

    fn socks(proxy: &Proxy, to: SocketAddr) -> (TcpStream, u8) {
        let mut stream = TcpStream::connect(proxy.address).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        stream.write_all(&[5, 1, 0, 5, 1, 0, 1, 127, 0, 0, 1]).unwrap();
        stream.write_all(&to.port().to_be_bytes()).unwrap();
        let mut reply = [0; 12];
        stream.read_exact(&mut reply).unwrap();
        (stream, reply[3])
    }

    fn line_of(stream: &mut TcpStream) -> u8 {
        let mut name = [0];
        stream.read_exact(&mut name).unwrap();
        name[0] - b'0'
    }

    #[test]
    fn data_passes_both_ways() {
        let (server, proxy) = (echo_server(), proxy(&[1]));
        let (mut stream, status) = socks(&proxy, server);
        assert_eq!((status, line_of(&mut stream)), (0, 1));
        stream.write_all(b"hello").unwrap();
        let mut back = [0; 5];
        stream.read_exact(&mut back).unwrap();
        assert_eq!(&back, b"hello");
    }

    #[test]
    fn an_app_keeps_to_its_own_line() {
        let (server, proxy) = (echo_server(), proxy(&[1, 2, 3]));
        proxy.assign("app.exe", Some("2"));
        // Sharing is a separate choice.
        proxy.shared.line(1).enable(false);
        let mut open: Vec<_> = (0..4).map(|_| socks(&proxy, server).0).collect();
        assert!(open.iter_mut().all(|s| line_of(s) == 2));
        assert_eq!(proxy.line_of("app.exe").as_deref(), Some("2"));
        proxy.cut(&proxy.shared.line(1));
        open[0].write_all(b"x").unwrap();
        assert_eq!(open[0].read(&mut [0]).unwrap(), 1);

        // A new choice ends what is open, and counts from then on.
        proxy.assign("app.exe", Some("3"));
        assert!(!matches!(open[0].read(&mut [0]), Ok(1..)));
        assert_eq!(proxy.line_of("app.exe"), None);
        assert_eq!(line_of(&mut socks(&proxy, server).0), 3);

        // It never moves to another line, not even when its own is gone.
        proxy.shared.line(2).set_route(None);
        assert_eq!(socks(&proxy, server).1, 4);
        proxy.assign("app.exe", None);
        assert_eq!(line_of(&mut socks(&proxy, server).0), 1);
    }

    #[test]
    fn connections_are_spread() {
        let (server, proxy) = (echo_server(), proxy(&[1, 2, 3]));
        let mut open: Vec<_> = (0..6).map(|_| socks(&proxy, server).0).collect();
        let mut used: Vec<_> = open.iter_mut().map(line_of).collect();
        used.sort();
        assert_eq!(used, [1, 1, 2, 2, 3, 3]);
    }

    #[test]
    fn a_site_stays_on_one_line_until_it_is_busy() {
        let (server, proxy) = (echo_server(), proxy(&[1, 2]));
        let connect = || {
            let mut stream = TcpStream::connect(proxy.address).unwrap();
            write!(stream, "CONNECT localhost:{} HTTP/1.1\r\n\r\n", server.port()).unwrap();
            let mut reply = [0; 39];
            stream.read_exact(&mut reply).unwrap();
            let line = line_of(&mut stream);
            (stream, line)
        };
        let open: Vec<_> = (0..8).map(|_| connect()).collect();
        let home = open[0].1;
        assert!(open[..6].iter().all(|o| o.1 == home));
        assert!(open[6..].iter().any(|o| o.1 != home));
        drop(open);
        thread::sleep(Duration::from_millis(200));
        assert_eq!(connect().1, home);
        // It moves when its line goes away.
        proxy.shared.line(home as usize - 1).enable(false);
        assert_ne!(connect().1, home);
    }

    #[test]
    fn a_line_without_internet_rests() {
        let (server, proxy) = (echo_server(), proxy(&[9, 2]));
        for _ in 0..3 {
            socks(&proxy, server);
        }
        assert!(proxy.shared.line(0).resting());
        assert!(!proxy.shared.line(1).resting());
        assert_eq!(proxy.shared.candidates(None), [1, 0]);
    }

    #[test]
    fn sites() {
        assert_eq!(site_of("a.b.Example.com"), "example.com");
        assert_eq!(site_of("www.example.co.uk"), "example.co.uk");
        assert_eq!(site_of("localhost"), "localhost");
    }

    #[test]
    fn windows_gets_its_script() {
        let proxy = proxy(&[1]);
        let mut stream = TcpStream::connect(proxy.address).unwrap();
        write!(stream, "GET /proxy.pac?1 HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        assert!(reply.contains("FindProxyForURL"));
        assert!(reply.contains(&format!("127.0.0.1:{};", proxy.address.port())));
    }

    #[test]
    fn a_failing_line_is_skipped_only_when_shared() {
        let (server, proxy) = (echo_server(), proxy(&[9, 2]));
        let (mut stream, status) = socks(&proxy, server);
        assert_eq!((status, line_of(&mut stream)), (0, 2));
        proxy.assign("app.exe", Some("9"));
        assert_eq!(socks(&proxy, server).1, 4);
    }

    #[test]
    fn turning_a_line_off_ends_its_traffic() {
        let (server, proxy) = (echo_server(), proxy(&[1, 2]));
        let (mut stream, _) = socks(&proxy, server);
        let first = proxy.shared.line(line_of(&mut stream) as usize - 1);
        first.enable(false);
        proxy.cut(&first);
        assert!(!matches!(stream.read(&mut [0]), Ok(1..)));
        for _ in 0..3 {
            let (mut stream, _) = socks(&proxy, server);
            assert_ne!(line_of(&mut stream).to_string(), first.id);
        }
    }

    #[test]
    fn a_line_can_join_later() {
        let (server, proxy) = (echo_server(), proxy(&[1]));
        let line = Line::new("2".into(), true);
        line.set_route(Some(Route { index: 2, v4: Some(Ipv4Addr::LOCALHOST), v6: None }));
        proxy.add(Arc::new(line));
        proxy.shared.line(0).enable(false);
        let (mut stream, _) = socks(&proxy, server);
        assert_eq!(line_of(&mut stream), 2);
    }

    #[test]
    fn stopping_frees_the_port() {
        let proxy = proxy(&[1]);
        let port = proxy.address;
        drop(proxy);
        thread::sleep(Duration::from_millis(100));
        assert!(TcpListener::bind(port).is_ok());
    }

    #[test]
    fn http_connect() {
        let (server, proxy) = (echo_server(), proxy(&[1]));
        let mut stream = TcpStream::connect(proxy.address).unwrap();
        write!(stream, "CONNECT {server} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let mut reply = [0; 40];
        stream.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"HTTP/1.1 200 Connection established\r\n\r\n1");
    }

    #[test]
    fn http_requests_are_rewritten() {
        let head = b"GET http://example.com:8080/a?b HTTP/1.1\r\nHost: example.com\r\nProxy-Connection: keep-alive\r\n\r\n";
        let request = parse_http(head, b"body").unwrap();
        assert_eq!(request.host, Host::Name("example.com".into(), 8080));
        assert_eq!(
            String::from_utf8(request.forward).unwrap(),
            "GET /a?b HTTP/1.1\r\nHost: example.com\r\nConnection: close\r\n\r\nbody"
        );
        let request = parse_http(b"CONNECT [::1]:443 HTTP/1.1\r\n\r\n", b"").unwrap();
        assert_eq!(request.host, Host::Address("[::1]:443".parse().unwrap()));
    }

    #[test]
    fn web_pages_cannot_use_the_port() {
        assert!(parse_http(b"GET / HTTP/1.1\r\nHost: 127.0.0.1:1080\r\n\r\n", b"").is_none());
        assert!(parse_http("GET htt\u{e9}://x HTTP/1.1\r\n\r\n".as_bytes(), b"").is_none());
    }
}
