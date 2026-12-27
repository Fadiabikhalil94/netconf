//! Reads and changes the network adapters of a Windows PC. No interface code
//! lives here.

mod model;
pub mod proxy;
pub mod settings;
pub use model::*;

#[cfg(windows)]
mod adapters;
#[cfg(windows)]
pub mod apps;
#[cfg(windows)]
pub mod setup;
#[cfg(windows)]
pub mod system;
#[cfg(windows)]
pub mod winproxy;
#[cfg(windows)]
pub use adapters::{Watcher, adapters};

/// Text as Windows takes it, with a zero at the end.
pub fn to_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
