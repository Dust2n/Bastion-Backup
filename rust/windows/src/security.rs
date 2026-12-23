//! Ordner für Geheimnisse: nur das System und Administratoren kommen hinein.

use crate::{check, code, wide};
use std::io;
use std::mem::{size_of, size_of_val};
use std::path::Path;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
use windows_sys::Win32::Security::Authorization::*;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// Besitzer sind die Administratoren, voller Zugriff nur für sie und das
/// System, nichts geerbt.
const RIGHTS: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

/// Von Windows angelegte Beschreibung der Rechte.
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: Windows hat den Speicher mit LocalAlloc angelegt
        unsafe { LocalFree(self.0) };
    }
}

fn wanted() -> io::Result<Descriptor> {
    let mut d = null_mut();
    // SAFETY: Der Text endet mit null
    check(unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(wide(RIGHTS).as_ptr(), SDDL_REVISION_1, &mut d, null_mut()) })?;
    Ok(Descriptor(d))
}

/// Legt einen neuen Ordner mit diesen Rechten an.
pub fn create_dir(p: &Path) -> io::Result<()> {
    let d = wanted()?;
    let a = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: d.0, bInheritHandle: 0 };
    // SAFETY: `a` und die Beschreibung leben länger als der Aufruf
    check(unsafe { CreateDirectoryW(wide(p).as_ptr(), &a) })
}

/// Gibt einem Ordner diese Rechte. Sein Inhalt erbt sie.
pub fn protect(p: &Path) -> io::Result<()> {
    let (d, name) = (wanted()?, wide(p));
    let what = if trusted(p) { 0 } else { OWNER_SECURITY_INFORMATION }; // sonst könnte der Besitzer sie zurückändern
    // SAFETY: `owner` und `acl` zeigen in die Beschreibung, die hier noch lebt
    unsafe {
        let (mut owner, mut acl, mut some, mut x) = (null_mut(), null_mut(), 0, 0);
        check(GetSecurityDescriptorOwner(d.0, &mut owner, &mut x))?;
        check(GetSecurityDescriptorDacl(d.0, &mut some, &mut acl, &mut x))?;
        let what = what | DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
        code(SetNamedSecurityInfoW(name.as_ptr(), SE_FILE_OBJECT, what, owner, null_mut(), acl, null_mut()))
    }
}

/// Hat der Ordner eigene Rechte und einen vertrauenswürdigen Besitzer?
pub fn is_protected(p: &Path) -> bool {
    let Ok((d, _)) = owner(p) else { return false };
    let (mut control, mut x) = (0, 0);
    // SAFETY: Die Beschreibung lebt noch
    let ok = unsafe { GetSecurityDescriptorControl(d.0, &mut control, &mut x) } != 0;
    ok && control & SE_DACL_PROTECTED != 0 && trusted(p)
}

fn owner(p: &Path) -> io::Result<(Descriptor, PSID)> {
    let (mut sid, mut d) = (null_mut(), null_mut());
    let what = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    // SAFETY: Windows legt die Beschreibung an, `sid` zeigt hinein
    code(unsafe { GetNamedSecurityInfoW(wide(p).as_ptr(), SE_FILE_OBJECT, what, &mut sid, null_mut(), null_mut(), null_mut(), &mut d) })?;
    Ok((Descriptor(d), sid))
}

/// Gehört der Ordner dem System, den Administratoren oder dem Konto, unter
/// dem das Programm läuft?
pub fn trusted(p: &Path) -> bool {
    let Ok((_d, sid)) = owner(p) else { return false };
    if sid.is_null() {
        return false;
    }
    // SAFETY: `sid` zeigt in `_d`. `buf` ist groß genug und ausgerichtet
    unsafe {
        if IsWellKnownSid(sid, WinLocalSystemSid) != 0 || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0 {
            return true;
        }
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut buf = [0_u64; 32];
        let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), size_of_val(&buf) as u32, &mut 0) != 0;
        CloseHandle(token);
        ok && EqualSid(sid, (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid) != 0
    }
}
