#![windows_subsystem = "windows"]

#[cfg(windows)]
mod cards;
#[cfg(windows)]
mod connections;
#[cfg(windows)]
mod dialog;
#[cfg(windows)]
mod forms;
#[cfg(windows)]
mod helper;
#[cfg(windows)]
mod installer;
#[cfg(windows)]
mod look;
#[cfg(windows)]
mod window;

#[cfg(windows)]
use netconf::{setup, winproxy};

fn main() {
    #[cfg(windows)]
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        match args.first().map(String::as_str) {
            Some(winproxy::GUARD_FLAG) => {
                return winproxy::guard(args.get(1).and_then(|p| p.parse().ok()).unwrap_or(0));
            }
            Some(winproxy::RESTORE_FLAG) => {
                _ = winproxy::restore();
                return;
            }
            _ => {}
        }
        look::update_theme();
        look::start_drawing();
        match args.split_first() {
            Some((first, rest)) if first == helper::FLAG => {
                std::process::exit(helper::run(rest) as i32);
            }
            Some((first, rest)) if first == setup::INSTALL_FLAG => {
                std::process::exit(installer::install(rest) as i32);
            }
            Some((first, _)) if first == setup::REMOVE_FLAG => {
                std::process::exit(installer::remove() as i32);
            }
            Some((first, _)) if first == setup::UNINSTALL_FLAG => installer::uninstall(),
            Some((first, _)) if first == setup::WELCOME_FLAG => window::run(true),
            _ => {
                if !installer::offer_update() {
                    window::run(false);
                }
            }
        }
    }
}
