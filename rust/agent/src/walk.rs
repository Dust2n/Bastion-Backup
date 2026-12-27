//! Durchläuft einen Ordner für die Sicherung.

#[cfg_attr(windows, path = "walk/windows.rs")]
#[cfg_attr(unix, path = "walk/linux.rs")]
mod os;

#[cfg(unix)]
pub mod mft;
#[cfg(unix)]
mod ntfs;
#[cfg(unix)]
mod wof;

#[cfg(unix)]
use os::unicode;
pub use os::{Place, walk};
