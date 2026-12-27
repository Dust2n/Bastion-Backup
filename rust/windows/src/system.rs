//! Angaben über den Rechner und das eigene Programm.

use crate::{check, library, text, wide};
use std::io;
use std::mem::{transmute, zeroed};
use std::ptr::{null, null_mut};
use std::sync::Once;
use windows_sys::Wdk::Foundation::{NtClose, OBJECT_ATTRIBUTES};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, OBJ_CASE_INSENSITIVE, UNICODE_STRING};
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::FileSystem::{
    FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetDriveTypeW, GetLogicalDrives, GetVolumePathNamesForVolumeNameW,
    SetVolumeMountPointW,
};
use windows_sys::Win32::System::Performance::{PDH_FMT, PDH_FMT_COUNTERVALUE, PDH_FMT_LARGE, PDH_HCOUNTER, PDH_HQUERY};
use windows_sys::Win32::System::SystemInformation::*;
use windows_sys::Win32::System::Threading::*;

/// Rechte, die ein Administrator hat, aber erst einschalten muss: jede Datei
/// samt Rechten lesen und schreiben, ohne Rücksicht auf ihre Zugriffsliste.
const PRIVILEGES: [&str; 6] = [
    "SeBackupPrivilege",
    "SeRestorePrivilege",
    "SeSecurityPrivilege",
    "SeTakeOwnershipPrivilege",
    "SeManageVolumePrivilege",
    "SeCreateSymbolicLinkPrivilege",
];

pub fn enable_privileges() {
    static ONCE: Once = Once::new();
    // SAFETY: `t` hat Platz für genau ein Recht
    ONCE.call_once(|| unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) == 0 {
            return;
        }
        for p in PRIVILEGES {
            let mut t: TOKEN_PRIVILEGES = zeroed();
            t.PrivilegeCount = 1;
            t.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
            if LookupPrivilegeValueW(null(), wide(p).as_ptr(), &mut t.Privileges[0].Luid) != 0 {
                AdjustTokenPrivileges(token, 0, &t, 0, null_mut(), null_mut());
            }
        }
        CloseHandle(token);
    });
}

/// Lässt anderen Programmen den Vortritt, solange `true`.
pub fn low_priority(on: bool) {
    // SAFETY: betrifft nur dieses Programm
    unsafe { SetPriorityClass(GetCurrentProcess(), if on { BELOW_NORMAL_PRIORITY_CLASS } else { NORMAL_PRIORITY_CLASS }) };
}

pub fn hostname() -> String {
    let mut b = [0; 256];
    let mut n = b.len() as u32;
    // SAFETY: `b` fasst `n` Zeichen
    unsafe { GetComputerNameExW(ComputerNamePhysicalDnsHostname, b.as_mut_ptr(), &mut n) };
    text(&b)
}

/// Text in der Zeichentabelle, die Programme in der Eingabeaufforderung nutzen.
pub fn from_dos(b: &[u8]) -> String {
    use windows_sys::Win32::Globalization::{CP_OEMCP, MultiByteToWideChar};
    let mut out = vec![0; b.len()]; // mehr Zeichen als Byte gibt es nicht
    // SAFETY: beide Bereiche haben die genannte Länge
    let n = unsafe { MultiByteToWideChar(CP_OEMCP, 0, b.as_ptr(), b.len() as i32, out.as_mut_ptr(), out.len() as i32) };
    String::from_utf16_lossy(&out[..n.max(0) as usize])
}

/// Startet der Rechner mit UEFI?
pub fn uefi() -> bool {
    let mut t = FirmwareTypeUnknown;
    // SAFETY: schreibt nur in `t`
    unsafe { GetFirmwareType(&mut t) != 0 && t == FirmwareTypeUefi }
}

/// Arbeitsspeicher, den Hyper-V noch an VMs vergibt, in Byte. Es hält mehr
/// für den Host zurück, als dieser braucht: Was Windows frei nennt, reicht nicht.
pub fn hyperv_memory() -> Option<u64> {
    type Open = unsafe extern "system" fn(*const u16, usize, *mut PDH_HQUERY) -> u32;
    type Add = unsafe extern "system" fn(PDH_HQUERY, *const u16, usize, *mut PDH_HCOUNTER) -> u32;
    type OnQuery = unsafe extern "system" fn(PDH_HQUERY) -> u32;
    type Value = unsafe extern "system" fn(PDH_HCOUNTER, PDH_FMT, *mut u32, *mut PDH_FMT_COUNTERVALUE) -> u32;
    let get = |name| library("pdh.dll", name).ok();
    let name = wide(r"\Hyper-V Dynamic Memory Balancer(System Balancer)\Available Memory");
    // SAFETY: Die Typen entsprechen den Funktionen. Die Abfrage wird immer
    // geschlossen, `v` ist nur nach Erfolg gefüllt
    unsafe {
        let open: Open = transmute(get(c"PdhOpenQueryW")?);
        let add: Add = transmute(get(c"PdhAddEnglishCounterW")?);
        let collect: OnQuery = transmute(get(c"PdhCollectQueryData")?);
        let value: Value = transmute(get(c"PdhGetFormattedCounterValue")?);
        let close: OnQuery = transmute(get(c"PdhCloseQuery")?);
        let (mut query, mut counter, mut v) = (zeroed(), zeroed(), zeroed::<PDH_FMT_COUNTERVALUE>());
        if open(null(), 0, &mut query) != 0 {
            return None;
        }
        let ok = add(query, name.as_ptr(), 0, &mut counter) == 0
            && collect(query) == 0
            && value(counter, PDH_FMT_LARGE, null_mut(), &mut v) == 0;
        close(query);
        ok.then(|| (v.Anonymous.largeValue.max(0) as u64) << 20)
    }
}

/// Eingebauter Arbeitsspeicher in Byte.
pub fn memory() -> u64 {
    let mut kib = 0;
    // SAFETY: schreibt nur in die beiden Strukturen
    unsafe {
        if GetPhysicallyInstalledSystemMemory(&mut kib) != 0 {
            return kib << 10;
        }
        let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..zeroed() };
        GlobalMemoryStatusEx(&mut m);
        m.ullTotalPhys
    }
}

/// Tabelle des BIOS über die Hardware, mit einem Kopf aus 8 Byte.
pub fn smbios() -> Option<Vec<u8>> {
    const RSMB: u32 = u32::from_be_bytes(*b"RSMB");
    // SAFETY: Erst die Größe, dann höchstens so viele Byte
    unsafe {
        let n = GetSystemFirmwareTable(RSMB, 0, null_mut(), 0);
        let mut b = vec![0; n as usize];
        (n > 8 && GetSystemFirmwareTable(RSMB, 0, b.as_mut_ptr(), n) == n).then_some(b)
    }
}

/// Buchstaben, die gerade vergeben sind.
pub fn letters() -> Vec<char> {
    // SAFETY: ohne Angaben
    let mask = unsafe { GetLogicalDrives() };
    ('A'..='Z').enumerate().filter(|(i, _)| mask & (1 << i) != 0).map(|(_, c)| c).collect()
}

/// Volumes (`\\\\?\\Volume{…}\\`), die weder Buchstaben noch Ordner haben.
pub fn hidden_volumes() -> Vec<String> {
    let (mut out, mut name) = (vec![], [0; 64]);
    // SAFETY: Die Puffer haben die genannte Länge, der Griff wird geschlossen
    unsafe {
        let h = FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32);
        if h == INVALID_HANDLE_VALUE {
            return out;
        }
        loop {
            let (mut paths, mut n) = ([0; 1024], 0);
            // Zu viele Pfade für den Puffer: dann hat es welche
            if GetVolumePathNamesForVolumeNameW(name.as_ptr(), paths.as_mut_ptr(), paths.len() as u32, &mut n) != 0 && paths[0] == 0 {
                out.push(text(&name));
            }
            if FindNextVolumeW(h, name.as_mut_ptr(), name.len() as u32) == 0 {
                break;
            }
        }
        FindVolumeClose(h);
    }
    out
}

/// Gibt einem Volume einen Buchstaben.
pub fn set_letter(l: char, volume: &str) -> io::Result<()> {
    // SAFETY: Beide Namen enden mit null
    check(unsafe { SetVolumeMountPointW(wide(format!("{l}:\\")).as_ptr(), wide(volume).as_ptr()) })
}

/// Feste und wechselbare Laufwerke, ohne CD und Netzwerk.
pub fn drives() -> Vec<char> {
    const REMOVABLE: u32 = 2;
    const FIXED: u32 = 3;
    // SAFETY: Der Name endet mit null
    let kind = |c: &char| unsafe { GetDriveTypeW(wide(format!("{c}:\\")).as_ptr()) };
    letters().into_iter().filter(|c| [REMOVABLE, FIXED].contains(&kind(c))).collect()
}

fn unicode(s: &mut [u16]) -> UNICODE_STRING {
    let n = (s.len() as u16 - 1) * 2; // ohne die Null am Ende
    UNICODE_STRING { Length: n, MaximumLength: n + 2, Buffer: s.as_mut_ptr() }
}

/// Namen aller Geräte (`\Device\…`).
pub fn devices() -> Vec<String> {
    const QUERY: u32 = 1;
    #[repr(C)]
    struct Entry {
        name: UNICODE_STRING,
        kind: UNICODE_STRING,
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtOpenDirectoryObject(h: *mut *mut core::ffi::c_void, access: u32, a: *const OBJECT_ATTRIBUTES) -> i32;
        fn NtQueryDirectoryObject(
            h: *mut core::ffi::c_void,
            buf: *mut core::ffi::c_void,
            len: u32,
            single: u8,
            restart: u8,
            context: *mut u32,
            out: *mut u32,
        ) -> i32;
    }
    let mut out = vec![];
    // SAFETY: `name` und `buf` leben länger als die Aufrufe. Windows schreibt
    // Einträge, deren Texte ebenfalls in `buf` stehen
    unsafe {
        let mut path = wide("\\Device");
        let name = unicode(&mut path);
        let a = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            ObjectName: &name,
            Attributes: OBJ_CASE_INSENSITIVE,
            ..zeroed()
        };
        let mut h = null_mut();
        if NtOpenDirectoryObject(&mut h, QUERY, &a) != 0 {
            return out;
        }
        let (mut buf, mut context, mut first) = ([0_u64; 512], 0, 1);
        while NtQueryDirectoryObject(h, buf.as_mut_ptr().cast(), size_of_val(&buf) as u32, 1, first, &mut context, null_mut()) == 0 {
            first = 0;
            let e = &*buf.as_ptr().cast::<Entry>();
            out.push(String::from_utf16_lossy(std::slice::from_raw_parts(e.name.Buffer, e.name.Length as usize / 2)));
        }
        NtClose(h);
    }
    out
}
