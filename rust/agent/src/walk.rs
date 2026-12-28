//! Durchläuft einen Ordner für die Sicherung.

#[cfg_attr(windows, path = "walk/windows.rs")]
#[cfg_attr(unix, path = "walk/linux.rs")]
mod os;

#[allow(dead_code, reason = "jedes System braucht nur einen Teil")]
pub mod mft;
#[cfg(unix)]
mod ntfs;
#[cfg(windows)]
mod raw;
#[allow(dead_code, reason = "jedes System braucht nur einen Teil")]
mod stream;
mod wof;

#[cfg(unix)]
use os::unicode;
pub use os::{Place, walk};
