//! Prints every adapter and its stored settings, and changes nothing:
//! `cargo run --example list`. Add `--ping` to measure each connection too.

#[cfg(windows)]
fn main() -> std::io::Result<()> {
    use netconf::settings::{Command, Target, change, check_gaming, describe, is_on};
    use netconf::system::{PING_TARGET, dial, ping, read_settings, route};

    // Opening any socket this way also starts Windows networking for `dial`.
    let _network = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    let adapters = netconf::adapters()?;
    for adapter in &adapters {
        for (label, value) in adapter.details() {
            println!("{label:<16}{value}");
        }
        if is_on(adapter) {
            let s = read_settings(adapter);
            println!("Stored          {:?}, DNS {:?} {:?}", s.ipv4, s.dns4, s.dns6);
            println!("                IPv4 {:?}, IPv6 {:?}, link MTU {}", s.v4, s.v6, s.link_mtu);
            println!("Way out         {:?}", route(adapter));
            for d in &s.driver {
                println!("  {} = {}", d.label, d.show(d.value.as_deref()));
            }
            if std::env::args().any(|a| a == "--ping") {
                println!("Ping            {:?}", ping(adapter));
                if let Some(route) = route(adapter) {
                    let result = dial(&route, (PING_TARGET, 443).into());
                    println!("Connection from {:?}", result.and_then(|s| s.local_addr()));
                }
            }
        }
        println!();
    }
    for adapter in adapters.iter().filter(|a| is_on(a)) {
        for command in [Command::Gaming(adapter.id.clone()), Command::Reset(adapter.id.clone())] {
            let on = adapters.iter().filter(|a| is_on(a));
            let mut all: Vec<_> = on.map(|a| Target::new(a.clone(), read_settings(a))).collect();
            if let Command::Gaming(id) = &command {
                println!("{:#?}", check_gaming(id, &all));
            }
            let result = change(&command, &mut all);
            println!("{:?} would change {result:?}: {:#?}", command, describe(&all));
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn main() {
    eprintln!("This only works on Windows.");
}
