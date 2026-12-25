//! Schattenkopien mit den VSS-Writern.
//!
//! SQL Server, Exchange, Active Directory und andere schreiben dafür ihre
//! Daten auf die Platte und halten kurz an. Die Art der Sicherung ist
//! „Kopie“: Die Protokollketten anderer Programme bleiben unberührt.

use crate::{check, text_at, wide};
use std::ffi::c_void;
use std::io;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::SysFreeString;
use windows_sys::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoInitializeSecurity};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows_sys::core::GUID;

type Hr = i32;

/// Stellen der Funktionen in `IVssBackupComponents` (vsbackup.h).
mod at {
    pub const RELEASE: usize = 2;
    pub const INITIALIZE_FOR_BACKUP: usize = 5;
    pub const SET_BACKUP_STATE: usize = 6;
    pub const GATHER_WRITER_METADATA: usize = 9;
    pub const FREE_WRITER_METADATA: usize = 12;
    pub const PREPARE_FOR_BACKUP: usize = 14;
    pub const ABORT_BACKUP: usize = 15;
    pub const GATHER_WRITER_STATUS: usize = 16;
    pub const GET_WRITER_STATUS_COUNT: usize = 17;
    pub const FREE_WRITER_STATUS: usize = 18;
    pub const GET_WRITER_STATUS: usize = 19;
    pub const BACKUP_COMPLETE: usize = 27;
    pub const SET_CONTEXT: usize = 35;
    pub const START_SNAPSHOT_SET: usize = 36;
    pub const ADD_TO_SNAPSHOT_SET: usize = 37;
    pub const DO_SNAPSHOT_SET: usize = 38;
    pub const GET_SNAPSHOT_PROPERTIES: usize = 42;
    /// In `IVssAsync`.
    pub const CANCEL: usize = 3;
    pub const WAIT: usize = 4;
    pub const QUERY_STATUS: usize = 5;
}

fn reason(hr: u32) -> &'static str {
    match hr {
        0x8007_0005 => "Zugriff verweigert (Agent muss als SYSTEM/Administrator laufen)",
        0x8004_2301 => "VSS in falschem Zustand",
        0x8004_2306 => "Volume wird von keinem VSS-Anbieter unterstützt",
        0x8004_230C => "Volume wird nicht unterstützt",
        0x8004_230F => "VSS-Anbieter meldet einen unerwarteten Fehler",
        0x8004_2312 => "maximale Anzahl Volumes im Snapshot erreicht",
        0x8004_2313 => "Schreibvorgänge konnten nicht angehalten werden (hohe Last), bitte erneut versuchen",
        0x8004_2314 => "Schreibvorgänge wurden zu lange angehalten",
        0x8004_2316 => "es läuft bereits ein anderer Snapshot (anderes Backup-Programm?)",
        0x8004_2317 => "maximale Anzahl Schattenkopien erreicht",
        0x8004_2318 => "ein VSS-Writer hat einen Fehler gemeldet",
        0x8004_231F => "zu wenig Speicher für die Schattenkopie (Schattenkopie-Speicher vergrößern)",
        0x8004_2326 => "VSS-Writer-Zeitüberschreitung",
        0x8004_232B => "ein VSS-Writer hat nicht rechtzeitig reagiert",
        0x8004_23F0 => "Daten sind in der Schattenkopie nicht zusammenhängend, zum Beispiel auf mehrere Laufwerke verteilt",
        0x8004_23F1 => "zu wenig Arbeitsspeicher oder andere Mittel",
        0x8004_23F2 => "Zeitüberschreitung (hohe Last)",
        0x8004_23F3 => "vorübergehender Fehler",
        0x8004_23F4 => "Fehler, Einzelheiten stehen in der Ereignisanzeige des Rechners",
        _ => "Fehler",
    }
}

fn ok(step: &str, hr: Hr) -> io::Result<()> {
    if hr >= 0 { Ok(()) } else { Err(io::Error::other(format!("{step}: {} (0x{:08X})", reason(hr as u32), hr as u32))) }
}

/// So lange darf ein Schritt dauern. Ein Dienst, der hängt, hielte das Backup
/// sonst für immer auf.
const LIMIT_MS: u32 = 10 * 60 * 1000;

/// COM-Objekt, das uns gehört. `drop` gibt es frei.
struct Object(*mut c_void);

/// Ruft die Funktion an der Stelle `$n` mit diesen Angaben auf.
macro_rules! call {
    ($o:expr, $n:expr $(, $a:expr => $t:ty)*) => {{
        let table = *$o.0.cast::<*const usize>();
        let f: unsafe extern "system" fn(*mut c_void $(, $t)*) -> Hr = std::mem::transmute(*table.add($n));
        f($o.0 $(, $a)*)
    }};
}

impl Drop for Object {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `Release` gibt es in jedem COM-Objekt
            unsafe { call!(self, at::RELEASE) };
        }
    }
}

impl Object {
    /// Startet eine Aufgabe, die im Hintergrund läuft, und wartet auf sie.
    fn wait(&self, step: &str, n: usize) -> io::Result<()> {
        const PENDING: Hr = 0x0004_2309;
        const FINISHED: Hr = 0x0004_230A;
        let mut a = null_mut();
        // SAFETY: Alle diese Funktionen liefern nur ein `IVssAsync`
        unsafe {
            ok(step, call!(self, n, &mut a => *mut *mut c_void))?;
            let (a, mut state) = (Self(a), 0);
            ok(step, call!(a, at::WAIT, LIMIT_MS => u32))?;
            ok(step, call!(a, at::QUERY_STATUS, &mut state => *mut Hr, null_mut() => *mut i32))?;
            if state == FINISHED {
                Ok(())
            } else if state == PENDING {
                call!(a, at::CANCEL);
                Err(io::Error::other(format!("{step}: nach {} Minuten abgebrochen, ein Dienst antwortet nicht", LIMIT_MS / 60_000)))
            } else {
                Err(ok(step, state | i32::MIN).err().unwrap_or_else(|| io::Error::other(step.to_owned())))
            }
        }
    }
}

#[repr(C)]
struct Properties {
    id: GUID,
    set: GUID,
    count: i32,
    device: *const u16,
    /// Name, Rechner, Freigabe …
    names: [*const u16; 5],
    provider: GUID,
    attributes: i32,
    created: i64,
    status: i32,
}

/// Funktion aus `vssapi.dll`. In WinPE fehlt sie.
fn library(name: &std::ffi::CStr) -> io::Result<unsafe extern "system" fn() -> isize> {
    // SAFETY: Die Bibliothek bleibt bis zum Ende des Programms geladen
    unsafe {
        let lib = LoadLibraryExW(wide("vssapi.dll").as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        check((!lib.is_null()).into())?;
        GetProcAddress(lib, name.as_ptr().cast()).ok_or_else(io::Error::last_os_error)
    }
}

/// Schattenkopie eines Volumes. Verschwindet mit `drop`.
pub struct Shadow {
    vss: Object,
    pub id: String,
    /// `\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy1`, leer wenn unbekannt.
    pub device: String,
    /// Writer, deren Daten in der Kopie nicht sauber sind, mit Grund.
    pub failed: Vec<String>,
    done: bool,
}

// SAFETY: Das Objekt lebt im gemeinsamen Bereich aller Threads (MTA)
unsafe impl Send for Shadow {}

impl Drop for Shadow {
    fn drop(&mut self) {
        // Sagt den Writern, wie es ausging. Mit dem Objekt endet die Kopie
        if self.done {
            let _ = self.vss.wait("Backup abschließen", at::BACKUP_COMPLETE);
        } else {
            // SAFETY: ohne Angaben
            unsafe { call!(self.vss, at::ABORT_BACKUP) };
        }
    }
}

fn guid(g: &GUID) -> String {
    let [a, b, rest @ ..] = g.data4;
    let rest = rest.iter().fold(String::new(), |s, b| s + &format!("{b:02X}"));
    format!("{{{:08X}-{:04X}-{:04X}-{a:02X}{b:02X}-{rest}}}", g.data1, g.data2, g.data3)
}

/// Ab hier melden die Zustände (`VSS_WRITER_STATE`) einen Fehler.
const FAILED_AT_IDENTIFY: i32 = 6;

fn writer_failed(state: i32, hr: Hr) -> bool {
    hr < 0 || state >= FAILED_AT_IDENTIFY
}

impl Shadow {
    /// Die Kopie gelingt auch dann, wenn ein einzelner Writer scheitert. Das
    /// steht nur in dessen Zustand.
    fn failed_writers(&self) -> io::Result<Vec<String>> {
        const STEP: &str = "Zustand der Writer abfragen";
        let mut failed = Vec::new();
        self.vss.wait(STEP, at::GATHER_WRITER_STATUS)?;
        // SAFETY: Alle Zeiger zeigen auf eigene Variablen, den Namen geben wir frei
        unsafe {
            let mut count = 0u32;
            ok(STEP, call!(self.vss, at::GET_WRITER_STATUS_COUNT, &mut count => *mut u32))?;
            for i in 0..count {
                let (mut instance, mut writer) = (GUID::from_u128(0), GUID::from_u128(0));
                let (mut name, mut state, mut hr) = (null_mut::<u16>(), 0, 0);
                let got = call!(self.vss, at::GET_WRITER_STATUS, i => u32, &mut instance => *mut GUID, &mut writer => *mut GUID,
                    &mut name => *mut *mut u16, &mut state => *mut i32, &mut hr => *mut Hr);
                ok(STEP, got)?;
                if writer_failed(state, hr) {
                    failed.push(format!("{}: {} (0x{hr:08X}, Zustand {state})", text_at(name), reason(hr as u32)));
                }
                SysFreeString(name);
            }
            call!(self.vss, at::FREE_WRITER_STATUS);
        }
        Ok(failed)
    }

    /// `volume` ist ein Laufwerk: `C:\`
    pub fn create(volume: &str) -> io::Result<Self> {
        const COPY: i32 = 5;
        type Create = unsafe extern "system" fn(*mut *mut c_void) -> Hr;
        let volume = wide(volume);
        // SAFETY: Stellen und Angaben der Funktionen stehen so in vsbackup.h.
        // Kennungen (16 Byte) übergibt C++ auf x64 als Zeiger
        unsafe {
            let create =
                std::mem::transmute::<unsafe extern "system" fn() -> isize, Create>(library(c"CreateVssBackupComponentsInternal")?);
            // Beides darf schon eingestellt sein
            CoInitializeEx(null_mut(), COINIT_MULTITHREADED as u32);
            const PRIVACY: u32 = 6;
            const IDENTIFY: u32 = 2;
            const DYNAMIC_CLOAKING: u32 = 0x40;
            CoInitializeSecurity(null_mut(), -1, null_mut(), null_mut(), PRIVACY, IDENTIFY, null_mut(), DYNAMIC_CLOAKING, null_mut());

            let mut p = null_mut();
            ok("VSS starten", create(&mut p))?;
            let vss = Object(p);
            ok("VSS vorbereiten", call!(vss, at::INITIALIZE_FOR_BACKUP, null_mut() => *mut u16))?;
            ok("VSS vorbereiten", call!(vss, at::SET_CONTEXT, 0 => i32))?;
            ok("VSS vorbereiten", call!(vss, at::SET_BACKUP_STATE, 0 => u8, 0 => u8, COPY => i32, 0 => u8))?;
            vss.wait("Writer abfragen", at::GATHER_WRITER_METADATA)?;
            call!(vss, at::FREE_WRITER_METADATA);
            let (zero, mut set, mut id) = (GUID::from_u128(0), GUID::from_u128(0), GUID::from_u128(0));
            ok("Snapshot beginnen", call!(vss, at::START_SNAPSHOT_SET, &mut set => *mut GUID))?;
            let add = call!(vss, at::ADD_TO_SNAPSHOT_SET, volume.as_ptr() => *const u16, &zero => *const GUID, &mut id => *mut GUID);
            ok("Volume hinzufügen", add)?;
            let mut s = Self { vss, id: guid(&id), device: String::new(), failed: Vec::new(), done: false };
            s.vss.wait("Writer vorbereiten", at::PREPARE_FOR_BACKUP)?;
            s.vss.wait("Schattenkopie erstellen", at::DO_SNAPSHOT_SET)?;
            s.done = true;
            s.failed = s.failed_writers().unwrap_or_else(|e| vec![e.to_string()]);
            let mut x: Properties = std::mem::zeroed();
            if call!(s.vss, at::GET_SNAPSHOT_PROPERTIES, &id => *const GUID, &mut x => *mut Properties) >= 0 {
                s.device = text_at(x.device);
                if let Ok(free) = library(c"VssFreeSnapshotPropertiesInternal") {
                    let free: unsafe extern "system" fn(*mut Properties) = std::mem::transmute(free);
                    free(&mut x);
                }
            }
            Ok(s)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writer_state() {
        assert!(!writer_failed(1, 0), "stabil");
        assert!(!writer_failed(5, 0), "wartet auf das Ende des Backups");
        assert!(writer_failed(9, 0), "beim Anhalten gescheitert");
        assert!(writer_failed(5, 0x8004_23F2_u32 as i32), "Zeitüberschreitung");
        assert!(reason(0x8004_23F2).starts_with("Zeitüberschreitung"));
    }
}
