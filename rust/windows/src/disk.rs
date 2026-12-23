//! Platten und virtuelle Platten.

use crate::file::{self, EXISTING, READ, SHARE_KEEP};
use crate::{check, code, raw, text, wide};
use std::fs::File;
use std::io;
use std::os::windows::fs::FileExt;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::thread::sleep;
use std::time::Duration;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Storage::Vhd::*;
use windows_sys::Win32::System::IO::DeviceIoControl;

pub use windows_sys::Win32::System::Ioctl::{
    IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, IOCTL_DISK_GET_LENGTH_INFO, IOCTL_STORAGE_GET_DEVICE_NUMBER,
    IOCTL_STORAGE_QUERY_PROPERTY,
};

/// Fragt ein Gerät. Die Antwort hat höchstens `size` Byte.
pub fn ask(f: &File, what: u32, input: &[u8], size: usize) -> io::Result<Vec<u8>> {
    let (mut buf, mut n) = (vec![0_u64; size.div_ceil(8)], 0); // passend ausgerichtet
    // SAFETY: Beide Bereiche haben die genannte Länge
    check(unsafe {
        let from = if input.is_empty() { null() } else { input.as_ptr().cast() };
        DeviceIoControl(raw(f), what, from, input.len() as u32, buf.as_mut_ptr().cast(), size as u32, &mut n, null_mut())
    })?;
    Ok(buf.iter().flat_map(|b| b.to_ne_bytes()).take(n as usize).collect())
}

/// Öffnet ein Gerät nur, um es zu fragen.
pub fn device(path: &str) -> io::Result<File> {
    file::open(path, 0, SHARE_KEEP, EXISTING, 0)
}

/// Schreibt alles, was Windows noch im Speicher hält, auf das Laufwerk.
pub fn flush(letter: char) -> io::Result<()> {
    file::open(format!("\\\\.\\{letter}:"), READ | file::WRITE, SHARE_KEEP, EXISTING, 0)?.sync_all()
}

/// Virtuelle Platte (VHDX, VHD), nur zum Lesen eingebunden und ohne
/// Laufwerksbuchstaben. Vorgänger einer differenzierenden Platte findet
/// Windows selbst.
pub struct Virtual {
    h: HANDLE,
    f: Option<File>,
    size: u64,
}

// SAFETY: Der Griff ist an keinen Thread gebunden
unsafe impl Send for Virtual {}

impl Drop for Virtual {
    fn drop(&mut self) {
        self.f = None;
        // SAFETY: Der Griff gehört uns
        unsafe {
            DetachVirtualDisk(self.h, DETACH_VIRTUAL_DISK_FLAG_NONE, 0);
            CloseHandle(self.h);
        }
    }
}

/// Das Gerät erscheint kurz nach dem Einbinden.
fn retry<T>(mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 0..50 {
        if let Ok(x) = f() {
            return Ok(x);
        }
        sleep(Duration::from_millis(100));
    }
    f()
}

impl Virtual {
    pub fn open(path: &Path) -> io::Result<Self> {
        let mut h = null_mut();
        // SAFETY: Alle Strukturen leben länger als die Aufrufe
        unsafe {
            let kind: VIRTUAL_STORAGE_TYPE = std::mem::zeroed(); // erkennt Windows an der Datei
            let mut p: OPEN_VIRTUAL_DISK_PARAMETERS = std::mem::zeroed();
            p.Version = OPEN_VIRTUAL_DISK_VERSION_2;
            p.Anonymous.Version2.ReadOnly = 1;
            code(OpenVirtualDisk(&kind, wide(path).as_ptr(), VIRTUAL_DISK_ACCESS_NONE, OPEN_VIRTUAL_DISK_FLAG_NONE, &p, &mut h))?;
            let mut a: ATTACH_VIRTUAL_DISK_PARAMETERS = std::mem::zeroed();
            a.Version = ATTACH_VIRTUAL_DISK_VERSION_1;
            let how = ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY | ATTACH_VIRTUAL_DISK_FLAG_NO_DRIVE_LETTER;
            if let Err(e) = code(AttachVirtualDisk(h, null_mut(), how, 0, &a, null())) {
                CloseHandle(h);
                return Err(e);
            }
        }
        let mut v = Self { h, f: None, size: 0 };
        let device = retry(|| {
            let mut buf = [0_u16; 512];
            let mut n = size_of_val(&buf) as u32;
            // SAFETY: `buf` fasst `n` Byte
            code(unsafe { GetVirtualDiskPhysicalPath(h, &mut n, buf.as_mut_ptr()) })?;
            Ok(text(&buf))
        })?;
        let f = retry(|| file::open(&device, READ, SHARE_KEEP, EXISTING, 0))?;
        let size = ask(&f, IOCTL_DISK_GET_LENGTH_INFO, &[], 8)?;
        v.size = size.try_into().map(u64::from_le_bytes).map_err(|_| io::Error::other("Größe der Platte unbekannt"))?;
        v.f = Some(f);
        Ok(v)
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn read_at(&self, b: &mut [u8], at: u64) -> io::Result<()> {
        let (f, mut done) = (self.f.as_ref().ok_or(io::ErrorKind::NotConnected)?, 0);
        while done < b.len() {
            match f.seek_read(&mut b[done..], at + done as u64)? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                n => done += n,
            }
        }
        Ok(())
    }
}
