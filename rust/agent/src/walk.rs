//! Durchläuft einen Ordner für die Sicherung.

#[cfg_attr(windows, path = "walk/windows.rs")]
#[cfg_attr(unix, path = "walk/linux.rs")]
mod os;

pub use os::{Place, Walk};
