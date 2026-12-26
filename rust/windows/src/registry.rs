//! Registrierung.

use crate::{code, text, wide};
use std::io;
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::ERROR_NO_MORE_ITEMS;
use windows_sys::Win32::System::Registry::*;

/// Offener Schlüssel.
pub struct Key {
    h: HKEY,
    /// Name, unter dem eine fremde Registrierung eingehängt ist.
    mounted: Option<String>,
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: Der Griff gehört uns und wird nur hier geschlossen
        unsafe {
            RegCloseKey(self.h);
            if let Some(n) = &self.mounted {
                RegUnLoadKeyW(HKEY_LOCAL_MACHINE, wide(n).as_ptr());
            }
        }
    }
}

fn open(root: HKEY, path: &str, access: u32) -> io::Result<Key> {
    let mut h = null_mut();
    // SAFETY: Der Name endet mit null
    code(unsafe { RegOpenKeyExW(root, wide(path).as_ptr(), 0, access, &mut h) })?;
    Ok(Key { h, mounted: None })
}

fn create(root: HKEY, path: &str) -> io::Result<Key> {
    let mut h = null_mut();
    // SAFETY: Der Name endet mit null
    code(unsafe { RegCreateKeyExW(root, wide(path).as_ptr(), 0, null(), 0, KEY_ALL_ACCESS, null(), &mut h, null_mut()) })?;
    Ok(Key { h, mounted: None })
}

/// Schlüssel dieses Rechners zum Lesen.
pub fn machine(path: &str) -> io::Result<Key> {
    open(HKEY_LOCAL_MACHINE, path, KEY_READ)
}

pub fn create_machine(path: &str) -> io::Result<Key> {
    create(HKEY_LOCAL_MACHINE, path)
}

pub fn delete_machine(path: &str) -> io::Result<()> {
    // SAFETY: Der Name endet mit null
    code(unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, wide(path).as_ptr()) })
}

/// Hängt die Registrierung eines anderen Windows ein, bis der Schlüssel
/// wegfällt. Windows holt dabei nach, was in ihren Protokollen steht.
pub fn load(file: &Path) -> io::Result<Key> {
    crate::system::enable_privileges();
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = format!("BastionOffline-{}-{n}", std::process::id());
    // SAFETY: beide Namen enden mit null
    code(unsafe { RegLoadKeyW(HKEY_LOCAL_MACHINE, wide(&name).as_ptr(), wide(file).as_ptr()) })?;
    match open(HKEY_LOCAL_MACHINE, &name, KEY_ALL_ACCESS) {
        Ok(mut k) => {
            k.mounted = Some(name);
            Ok(k)
        }
        Err(e) => {
            // SAFETY: wie oben
            unsafe { RegUnLoadKeyW(HKEY_LOCAL_MACHINE, wide(&name).as_ptr()) };
            Err(e)
        }
    }
}

impl Key {
    pub fn open(&self, path: &str) -> io::Result<Self> {
        open(self.h, path, KEY_READ)
    }

    pub fn create(&self, path: &str) -> io::Result<Self> {
        create(self.h, path)
    }

    /// Öffnet zum Schreiben, was es schon gibt.
    pub fn change(&self, path: &str) -> io::Result<Self> {
        open(self.h, path, KEY_READ | KEY_SET_VALUE)
    }

    fn value(&self, name: &str) -> Option<(u32, Vec<u8>)> {
        let (name, mut kind, mut n) = (wide(name), 0, 0);
        // SAFETY: Erst die Größe, dann höchstens so viele Byte
        unsafe {
            code(RegQueryValueExW(self.h, name.as_ptr(), null(), &mut kind, null_mut(), &mut n)).ok()?;
            let mut b = vec![0; n as usize];
            code(RegQueryValueExW(self.h, name.as_ptr(), null(), &mut kind, b.as_mut_ptr(), &mut n)).ok()?;
            b.truncate(n as usize);
            Some((kind, b))
        }
    }

    pub fn text(&self, name: &str) -> Option<String> {
        let (kind, b) = self.value(name)?;
        let w: Vec<_> = b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        (kind == REG_SZ || kind == REG_EXPAND_SZ).then(|| text(&w))
    }

    pub fn number(&self, name: &str) -> Option<u64> {
        let (_, b) = self.value(name)?;
        match b.len() {
            4 => Some(u32::from_le_bytes(b.try_into().ok()?).into()),
            8 => Some(u64::from_le_bytes(b.try_into().ok()?)),
            _ => None,
        }
    }

    pub fn bytes(&self, name: &str) -> Option<Vec<u8>> {
        self.value(name).map(|(_, b)| b)
    }

    /// Namen aller Unterschlüssel.
    pub fn keys(&self) -> Vec<String> {
        let mut out = vec![];
        for i in 0.. {
            let mut b = [0; 256]; // länger darf ein Name nicht sein
            let mut n = b.len() as u32;
            // SAFETY: `b` fasst `n` Zeichen
            match unsafe { RegEnumKeyExW(self.h, i, b.as_mut_ptr(), &mut n, null(), null_mut(), null_mut(), null_mut()) } {
                0 => out.push(text(&b[..n as usize])),
                _ => break,
            }
        }
        out
    }

    /// Namen aller Werte.
    pub fn names(&self) -> Vec<String> {
        let mut out = vec![];
        for i in 0.. {
            let mut b = vec![0; 16384]; // länger darf ein Name nicht sein
            let mut n = b.len() as u32;
            // SAFETY: `b` fasst `n` Zeichen
            match unsafe { RegEnumValueW(self.h, i, b.as_mut_ptr(), &mut n, null(), null_mut(), null_mut(), null_mut()) } {
                0 => out.push(text(&b[..n as usize])),
                ERROR_NO_MORE_ITEMS => break,
                _ => break,
            }
        }
        out
    }

    fn set(&self, name: &str, kind: u32, b: &[u8]) -> io::Result<()> {
        // SAFETY: `b` hat die genannte Länge
        code(unsafe { RegSetValueExW(self.h, wide(name).as_ptr(), 0, kind, b.as_ptr(), b.len() as u32) })
    }

    pub fn set_text(&self, name: &str, v: &str) -> io::Result<()> {
        self.set(name, REG_SZ, &wide(v).iter().flat_map(|c| c.to_le_bytes()).collect::<Vec<_>>())
    }

    pub fn set_number(&self, name: &str, v: u32) -> io::Result<()> {
        self.set(name, REG_DWORD, &v.to_le_bytes())
    }

    pub fn set_bytes(&self, name: &str, v: &[u8]) -> io::Result<()> {
        self.set(name, REG_BINARY, v)
    }

    pub fn delete(&self, name: &str) -> io::Result<()> {
        // SAFETY: Der Name endet mit null
        code(unsafe { RegDeleteValueW(self.h, wide(name).as_ptr()) })
    }
}
