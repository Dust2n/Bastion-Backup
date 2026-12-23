//! Sichere Hülle um die Aufrufe von Windows, die der Agent braucht.
#![cfg(windows)]

pub mod console;
pub mod disk;
pub mod file;
pub mod net;
pub mod registry;
pub mod security;
pub mod service;
pub mod system;
pub mod vss;

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use windows_sys::Win32::Foundation::HANDLE;

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// Text bis zur ersten Null.
fn text(b: &[u16]) -> String {
    String::from_utf16_lossy(&b[..b.iter().position(|c| *c == 0).unwrap_or(b.len())])
}

/// Text an einer Adresse, die Windows geliefert hat.
///
/// # Safety
/// `p` ist null oder zeigt auf einen Text mit Null am Ende.
unsafe fn text_at(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    // SAFETY: gelesen wird höchstens bis zur Null am Ende
    unsafe {
        while *p.add(n) != 0 {
            n += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
    }
}

/// Für Aufrufe, die bei einem Fehler 0 liefern.
fn check(r: i32) -> io::Result<()> {
    if r == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Für Aufrufe, die den Fehler selbst liefern.
fn code(r: u32) -> io::Result<()> {
    if r == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(r as i32)) }
}

fn raw(f: &File) -> HANDLE {
    f.as_raw_handle()
}
