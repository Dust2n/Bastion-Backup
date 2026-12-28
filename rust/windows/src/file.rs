//! Dateien mit allem, was NTFS dazu speichert.

use crate::{check, raw, text, wide};
use std::ffi::{OsString, c_void};
use std::fs::File;
use std::io::{self, Read, Write};
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::FromRawHandle;
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{FSCTL_SET_COMPRESSION, FSCTL_SET_SPARSE};

pub const READ: u32 = 0x8000_0000;
pub const WRITE: u32 = 0x4000_0000;
/// Auch Rechte, Besitzer und die Überwachungsliste.
pub const SECURITY: u32 = READ_CONTROL | WRITE_DAC | WRITE_OWNER | AUDIT;
pub const AUDIT: u32 = 0x0100_0000;
pub const CONTROL: u32 = READ_CONTROL;
pub const REMOVE: u32 = DELETE;
pub const ATTRIBUTES: u32 = FILE_READ_ATTRIBUTES;
pub const SET_ATTRIBUTES: u32 = FILE_WRITE_ATTRIBUTES;
pub const LIST: u32 = FILE_LIST_DIRECTORY;

pub const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
/// Solange die Datei offen ist, lässt sie sich nicht umbenennen oder löschen.
pub const SHARE_KEEP: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;
pub const SHARE_READ: u32 = FILE_SHARE_READ;

/// Auch Ordner, und mit dem Recht des Administrators zu sichern.
pub const BACKUP: u32 = FILE_FLAG_BACKUP_SEMANTICS;
/// Die Verknüpfung selbst, nicht ihr Ziel.
pub const NO_FOLLOW: u32 = FILE_FLAG_OPEN_REPARSE_POINT;
pub const SEQUENTIAL: u32 = FILE_FLAG_SEQUENTIAL_SCAN;
pub const WRITE_THROUGH: u32 = FILE_FLAG_WRITE_THROUGH;

pub const EXISTING: u32 = OPEN_EXISTING;
pub const REPLACE: u32 = CREATE_ALWAYS;

pub fn open(p: impl AsRef<Path>, access: u32, share: u32, how: u32, flags: u32) -> io::Result<File> {
    let name = wide(p.as_ref());
    // SAFETY: `name` endet mit null, der Griff gehört danach der Datei
    unsafe {
        let h = CreateFileW(name.as_ptr(), access, share, null(), how, flags, null_mut());
        if h == INVALID_HANDLE_VALUE { Err(io::Error::last_os_error()) } else { Ok(File::from_raw_handle(h)) }
    }
}

/// Zeiten in Nanosekunden seit 1970, 0 für unbekannt.
#[derive(Default, Clone, Debug)]
pub struct Info {
    pub attributes: u32,
    pub size: u64,
    pub links: u32,
    pub id: String,
    pub created: i64,
    pub read: i64,
    pub written: i64,
    pub changed: i64,
}

/// 1970 in der Zählung von Windows (100 ns seit 1601).
const EPOCH: i64 = 116_444_736_000_000_000;

/// Zeit von Windows in Nanosekunden seit 1970.
pub fn to_ns(t: i64) -> i64 {
    if t == 0 { 0 } else { (t - EPOCH).saturating_mul(100) }
}

fn from_ns(t: i64) -> i64 {
    if t == 0 { 0 } else { t / 100 + EPOCH }
}

pub fn info(f: &File) -> io::Result<Info> {
    // SAFETY: Beide Strukturen gehören uns und haben die genannte Größe
    let (a, b) = unsafe {
        let (mut a, mut b): (BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO) = (zeroed(), zeroed());
        check(GetFileInformationByHandle(raw(f), &mut a))?;
        check(GetFileInformationByHandleEx(raw(f), FileBasicInfo, (&raw mut b).cast(), size_of::<FILE_BASIC_INFO>() as u32))?;
        (a, b)
    };
    Ok(Info {
        attributes: b.FileAttributes,
        size: (u64::from(a.nFileSizeHigh) << 32) | u64::from(a.nFileSizeLow),
        links: a.nNumberOfLinks,
        id: format!("{:08x}-{:08x}{:08x}", a.dwVolumeSerialNumber, a.nFileIndexHigh, a.nFileIndexLow),
        created: to_ns(b.CreationTime),
        read: to_ns(b.LastAccessTime),
        written: to_ns(b.LastWriteTime),
        changed: to_ns(b.ChangeTime),
    })
}

/// Setzt Zeiten und Attribute.
pub fn set_info(f: &File, i: &Info) -> io::Result<()> {
    let b = FILE_BASIC_INFO {
        CreationTime: from_ns(i.created),
        LastAccessTime: from_ns(i.read),
        LastWriteTime: from_ns(i.written),
        ChangeTime: from_ns(i.changed),
        FileAttributes: i.attributes,
    };
    // SAFETY: `b` hat die genannte Größe
    check(unsafe { SetFileInformationByHandle(raw(f), FileBasicInfo, (&raw const b).cast(), size_of::<FILE_BASIC_INFO>() as u32) })
}

/// Eintrag eines Ordners.
pub struct Found {
    pub name: OsString,
    /// Kurzer Name (`PROGRA~1`), wenn es einen gibt.
    pub short: String,
    pub attributes: u32,
    /// Art der Verknüpfung.
    pub tag: u32,
    /// Nummer auf dem Volume, 0 für unbekannt.
    pub id: u64,
}

const NO_MORE_FILES: i32 = 18;

/// Inhalt des Ordners, ohne Reihenfolge.
pub fn list(dir: &Path) -> io::Result<Vec<Found>> {
    let mut out = vec![];
    // SAFETY: `d` gehört uns, der Griff wird genau einmal geschlossen
    unsafe {
        let mut d: WIN32_FIND_DATAW = zeroed();
        let h = FindFirstFileW(wide(dir.join("*")).as_ptr(), &mut d);
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        loop {
            let n = d.cFileName.iter().position(|c| *c == 0).unwrap_or(d.cFileName.len());
            let name = OsString::from_wide(&d.cFileName[..n]);
            if name != "." && name != ".." {
                out.push(Found { name, short: text(&d.cAlternateFileName), attributes: d.dwFileAttributes, tag: d.dwReserved0, id: 0 });
            }
            if FindNextFileW(h, &mut d) == 0 {
                let e = io::Error::last_os_error();
                FindClose(h);
                return if e.raw_os_error() == Some(NO_MORE_FILES) { Ok(out) } else { Err(e) };
            }
        }
    }
}

/// Wie `list`, mit der Nummer jeder Datei. Nicht jedes Dateisystem kennt sie.
pub fn list_ids(dir: &Path) -> io::Result<Vec<Found>> {
    let f = open(dir, LIST, SHARE_ALL, EXISTING, BACKUP)?;
    let (mut out, mut buf) = (vec![], vec![0_u64; 8 << 10]); // passend ausgerichtet
    let at = std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
    loop {
        // SAFETY: `buf` hat die genannte Größe
        let r = check(unsafe {
            GetFileInformationByHandleEx(raw(&f), FileIdBothDirectoryInfo, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32)
        });
        match r {
            Err(e) if e.raw_os_error() == Some(NO_MORE_FILES) => return Ok(out),
            r => r?,
        }
        let mut p: *const u8 = buf.as_ptr().cast();
        loop {
            // SAFETY: Windows reiht vollständige Einträge aneinander, jeder auf 8 Byte ausgerichtet
            let (d, name) = unsafe {
                let d = &*p.cast::<FILE_ID_BOTH_DIR_INFO>();
                (d, std::slice::from_raw_parts(p.add(at).cast::<u16>(), d.FileNameLength as usize / 2))
            };
            let name = OsString::from_wide(name);
            if name != "." && name != ".." {
                let short = String::from_utf16_lossy(&d.ShortName[..(d.ShortNameLength.max(0) as usize / 2).min(12)]);
                let tag = if d.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 { 0 } else { d.EaSize };
                out.push(Found { name, short, attributes: d.FileAttributes, tag, id: d.FileId as u64 });
            }
            if d.NextEntryOffset == 0 {
                break;
            }
            // SAFETY: Der nächste Eintrag liegt noch in `buf`
            p = unsafe { p.add(d.NextEntryOffset as usize) };
        }
    }
}

const PART: usize = 1 << 20;

/// Liest Rechte, Inhalt und weitere Ströme einer Datei hintereinander.
pub struct BackupReader {
    f: File,
    context: *mut c_void,
}

impl BackupReader {
    pub fn new(f: File) -> Self {
        Self { f, context: null_mut() }
    }
}

impl Read for BackupReader {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let (mut n, len) = (0, b.len().min(4 * PART) as u32);
        // SAFETY: `b` fasst `len` Byte
        check(unsafe { BackupRead(raw(&self.f), b.as_mut_ptr(), len, &mut n, 0, 1, &mut self.context) })?;
        Ok(n as usize)
    }
}

impl Drop for BackupReader {
    fn drop(&mut self) {
        if !self.context.is_null() {
            // SAFETY: gibt nur den Speicher frei, den BackupRead angelegt hat
            unsafe { BackupRead(raw(&self.f), null_mut(), 0, &mut 0, 1, 1, &mut self.context) };
        }
    }
}

/// Gegenstück zu `BackupReader`. `finish` schreibt den Rest.
pub struct BackupWriter<'a> {
    f: &'a File,
    context: *mut c_void,
    buf: Vec<u8>,
}

impl<'a> BackupWriter<'a> {
    pub fn new(f: &'a File) -> Self {
        Self { f, context: null_mut(), buf: vec![] }
    }

    /// Windows möchte die Köpfe der Ströme am Stück, deshalb große Teile.
    fn part(&mut self, n: usize) -> io::Result<()> {
        let mut done = 0;
        // SAFETY: `buf` enthält mindestens `n` Byte
        check(unsafe { BackupWrite(raw(self.f), self.buf.as_ptr(), n as u32, &mut done, 0, 1, &mut self.context) })?;
        if done as usize != n {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "unvollständig geschrieben"));
        }
        self.buf.drain(..n);
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<()> {
        if self.buf.is_empty() { Ok(()) } else { self.part(self.buf.len()) }
    }
}

impl Write for BackupWriter<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(b);
        while self.buf.len() >= 2 * PART {
            self.part(PART)?;
        }
        Ok(b.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for BackupWriter<'_> {
    fn drop(&mut self) {
        if !self.context.is_null() {
            // SAFETY: gibt nur den Speicher frei, den BackupWrite angelegt hat
            unsafe { BackupWrite(raw(self.f), null(), 0, &mut 0, 1, 1, &mut self.context) };
        }
    }
}

/// Wo eine geöffnete Datei wirklich liegt, durch alle Verknüpfungen hindurch.
/// Mit `volume` beginnt der Pfad mit dem Gerät.
pub fn real_path(f: &File, volume: bool) -> io::Result<String> {
    let flags = if volume { VOLUME_NAME_NT } else { VOLUME_NAME_NONE };
    let mut buf = vec![0; 1024];
    loop {
        // SAFETY: `buf` hat die genannte Länge
        let n = unsafe { GetFinalPathNameByHandleW(raw(f), buf.as_mut_ptr(), buf.len() as u32, flags) } as usize;
        match n {
            0 => return Err(io::Error::last_os_error()),
            n if n < buf.len() => return Ok(text(&buf[..n])),
            n => buf = vec![0; n + 1],
        }
    }
}

pub fn set_short_name(f: &File, name: &str) -> io::Result<()> {
    // SAFETY: der Name endet mit null
    check(unsafe { SetFileShortNameW(raw(f), wide(name).as_ptr()) })
}

/// Übersprungene Bereiche belegen danach keinen Platz.
pub fn set_sparse(f: &File) -> io::Result<()> {
    // SAFETY: ohne Ein- und Ausgabe
    check(unsafe { DeviceIoControl(raw(f), FSCTL_SET_SPARSE, null(), 0, null_mut(), 0, &mut 0, null_mut()) })
}

/// Komprimiert den Inhalt, bei Ordnern den aller neuen Dateien.
pub fn set_compressed(f: &File, on: bool) -> io::Result<()> {
    crate::disk::ask(f, FSCTL_SET_COMPRESSION, &u16::from(on).to_le_bytes(), 0).map(drop)
}

/// Benennt eine offene Datei um und ersetzt dabei eine vorhandene.
pub fn rename(f: &File, to: &Path) -> io::Result<()> {
    let name = wide(to);
    let at = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let bytes = at + name.len() * 2;
    let mut buf = vec![0_u64; bytes.div_ceil(8) + 1]; // passend ausgerichtet
    // SAFETY: `buf` fasst den Kopf und den Namen
    unsafe {
        let r: *mut FILE_RENAME_INFO = buf.as_mut_ptr().cast();
        (*r).Anonymous.ReplaceIfExists = 1;
        (*r).FileNameLength = (name.len() as u32 - 1) * 2;
        std::ptr::copy_nonoverlapping(name.as_ptr(), buf.as_mut_ptr().cast::<u8>().add(at).cast(), name.len());
        check(SetFileInformationByHandle(raw(f), FileRenameInfo, buf.as_ptr().cast(), (buf.len() * 8) as u32))
    }
}

/// Ersetzt `to` beim nächsten Neustart, wenn die Datei gerade benutzt wird.
pub fn replace_at_reboot(from: &Path, to: &Path) -> io::Result<()> {
    // SAFETY: beide Namen enden mit null
    check(unsafe { MoveFileExW(wide(from).as_ptr(), wide(to).as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_DELAY_UNTIL_REBOOT) })
}

/// Dateisystem und Name eines Volumes.
pub fn volume(root: &Path) -> io::Result<(String, String)> {
    let (mut label, mut fs) = ([0_u16; 261], [0_u16; 261]);
    // SAFETY: Beide Puffer haben die genannte Länge
    check(unsafe {
        GetVolumeInformationW(wide(root).as_ptr(), label.as_mut_ptr(), 261, null_mut(), null_mut(), null_mut(), fs.as_mut_ptr(), 261)
    })?;
    Ok((text(&fs), text(&label)))
}

/// Größe und freier Platz eines Volumes.
pub fn space(root: &Path) -> io::Result<(u64, u64)> {
    let (mut total, mut free) = (0, 0);
    // SAFETY: schreibt nur in die beiden Zahlen
    check(unsafe { GetDiskFreeSpaceExW(wide(root).as_ptr(), null_mut(), &mut total, &mut free) })?;
    Ok((total, free))
}
