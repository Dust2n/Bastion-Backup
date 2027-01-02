//! Dienst von Windows.

use crate::{check, wide};
use std::io;
use std::ptr::{null, null_mut};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::thread::sleep;
use std::time::Duration;
use windows_sys::Win32::Foundation::{ERROR_CALL_NOT_IMPLEMENTED, ERROR_FAILED_SERVICE_CONTROLLER_CONNECT, NO_ERROR};
use windows_sys::Win32::Storage::FileSystem::DELETE;
use windows_sys::Win32::System::Services::*;

type Task = Box<dyn FnOnce() + Send>;

static NAME: OnceLock<String> = OnceLock::new();
static WORK: Mutex<Option<Task>> = Mutex::new(None);
static STOP: Mutex<Option<Task>> = Mutex::new(None);
/// Griff, über den der Dienst seinen Zustand meldet.
static STATUS: Mutex<usize> = Mutex::new(0);

fn take(m: &Mutex<Option<Task>>) -> Option<Task> {
    m.lock().unwrap_or_else(PoisonError::into_inner).take()
}

fn report(state: SERVICE_STATUS_CURRENT_STATE) {
    let running = state == SERVICE_RUNNING;
    let s = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if running { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN } else { 0 },
        dwWin32ExitCode: NO_ERROR,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: if state == SERVICE_STOP_PENDING { 30_000 } else { 0 },
    };
    let h = *STATUS.lock().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: Der Griff kommt von RegisterServiceCtrlHandlerExW
    unsafe { SetServiceStatus(h as _, &s) };
}

unsafe extern "system" fn control(what: u32, _: u32, _: *mut core::ffi::c_void, _: *mut core::ffi::c_void) -> u32 {
    match what {
        SERVICE_CONTROL_INTERROGATE => NO_ERROR,
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            report(SERVICE_STOP_PENDING);
            // Windows erwartet die Antwort sofort
            std::thread::spawn(|| {
                if let Some(stop) = take(&STOP) {
                    stop();
                }
                report(SERVICE_STOPPED);
                std::process::exit(0);
            });
            NO_ERROR
        }
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

unsafe extern "system" fn main(_: u32, _: *mut windows_sys::core::PWSTR) {
    let name = wide(NAME.get().map_or("", String::as_str));
    // SAFETY: Der Name endet mit null, `control` lebt so lange wie das Programm
    let h = unsafe { RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(control), null()) };
    *STATUS.lock().unwrap_or_else(PoisonError::into_inner) = h as usize;
    report(SERVICE_RUNNING);
    if let Some(work) = take(&WORK) {
        work();
    }
    report(SERVICE_STOPPED);
}

/// Führt `work` als Dienst aus. `stop` beendet, was gerade läuft. `false`:
/// Das Programm wurde nicht als Dienst gestartet.
pub fn run(name: &str, work: impl FnOnce() + Send + 'static, stop: impl FnOnce() + Send + 'static) -> io::Result<bool> {
    let _ = NAME.set(name.into());
    *WORK.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(work));
    *STOP.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(stop));
    let mut n = wide(name);
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: n.as_mut_ptr(), lpServiceProc: Some(main) },
        SERVICE_TABLE_ENTRYW { lpServiceName: null_mut(), lpServiceProc: None },
    ];
    // SAFETY: Die Tabelle endet mit einem leeren Eintrag und lebt so lange wie der Aufruf
    match check(unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }) {
        Ok(()) => Ok(true),
        Err(e) if e.raw_os_error() == Some(ERROR_FAILED_SERVICE_CONTROLLER_CONNECT as i32) => Ok(false),
        Err(e) => Err(e),
    }
}

struct Handle(SC_HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: Der Griff gehört uns
        unsafe { CloseServiceHandle(self.0) };
    }
}

fn handle(h: SC_HANDLE) -> io::Result<Handle> {
    if h.is_null() { Err(io::Error::last_os_error()) } else { Ok(Handle(h)) }
}

fn manager() -> io::Result<Handle> {
    // SAFETY: dieser Rechner, Standarddatenbank
    handle(unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE) })
}

fn service(m: &Handle, name: &str, access: u32) -> io::Result<Handle> {
    // SAFETY: Der Name endet mit null
    handle(unsafe { OpenServiceW(m.0, wide(name).as_ptr(), access) })
}

fn state(s: &Handle) -> io::Result<u32> {
    // SAFETY: `x` gehört uns
    unsafe {
        let mut x: SERVICE_STATUS = std::mem::zeroed();
        check(QueryServiceStatus(s.0, &mut x))?;
        Ok(x.dwCurrentState)
    }
}

/// Läuft dieser Dienst? Fehlt er, ist das ein Fehler.
pub fn running(name: &str) -> io::Result<bool> {
    // SAFETY: dieser Rechner, Standarddatenbank
    let m = handle(unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT) })?;
    Ok(state(&service(&m, name, SERVICE_QUERY_STATUS)?)? == SERVICE_RUNNING)
}

/// Richtet den Dienst ein und startet ihn. Er startet mit Windows und nach
/// einem Absturz von selbst.
pub fn install(name: &str, title: &str, about: &str, command: &str) -> io::Result<()> {
    let m = manager()?;
    let (cmd, title) = (wide(command), wide(title));
    // SAFETY: Alle Texte enden mit null und leben länger als die Aufrufe
    unsafe {
        let s = match service(&m, name, SERVICE_ALL_ACCESS) {
            Ok(s) => {
                let keep = SERVICE_NO_CHANGE;
                check(ChangeServiceConfigW(
                    s.0,
                    keep,
                    SERVICE_AUTO_START,
                    keep,
                    cmd.as_ptr(),
                    null(),
                    null_mut(),
                    null(),
                    null(),
                    null(),
                    null(),
                ))?;
                s
            }
            Err(_) => handle(CreateServiceW(
                m.0,
                wide(name).as_ptr(),
                title.as_ptr(),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                cmd.as_ptr(),
                null(),
                null_mut(),
                null(),
                null(),
                null(),
            ))?,
        };
        let mut about = wide(about);
        let d = SERVICE_DESCRIPTIONW { lpDescription: about.as_mut_ptr() };
        check(ChangeServiceConfig2W(s.0, SERVICE_CONFIG_DESCRIPTION, (&raw const d).cast()))?;
        let late = SERVICE_DELAYED_AUTO_START_INFO { fDelayedAutostart: 1 };
        check(ChangeServiceConfig2W(s.0, SERVICE_CONFIG_DELAYED_AUTO_START_INFO, (&raw const late).cast()))?;
        let mut again = [5, 10, 60].map(|s| SC_ACTION { Type: SC_ACTION_RESTART, Delay: s * 1000 });
        let f = SERVICE_FAILURE_ACTIONSW {
            dwResetPeriod: 86400,
            lpRebootMsg: null_mut(),
            lpCommand: null_mut(),
            cActions: again.len() as u32,
            lpsaActions: again.as_mut_ptr(),
        };
        check(ChangeServiceConfig2W(s.0, SERVICE_CONFIG_FAILURE_ACTIONS, (&raw const f).cast()))?;
        let any = SERVICE_FAILURE_ACTIONS_FLAG { fFailureActionsOnNonCrashFailures: 1 };
        check(ChangeServiceConfig2W(s.0, SERVICE_CONFIG_FAILURE_ACTIONS_FLAG, (&raw const any).cast()))?;
        if state(&s)? == SERVICE_RUNNING { Ok(()) } else { check(StartServiceW(s.0, 0, null())) }
    }
}

/// Hält den Dienst an und wartet darauf.
pub fn stop(name: &str) -> io::Result<()> {
    let s = service(&manager()?, name, SERVICE_STOP | SERVICE_QUERY_STATUS)?;
    // SAFETY: `x` gehört uns
    unsafe { ControlService(s.0, SERVICE_CONTROL_STOP, &mut std::mem::zeroed()) };
    // etwas länger, als ein laufender Auftrag zum Beenden bekommt
    for _ in 0..60 {
        if state(&s)? == SERVICE_STOPPED {
            return Ok(());
        }
        sleep(Duration::from_millis(500));
    }
    Err(io::Error::new(io::ErrorKind::TimedOut, "der Dienst beendet sich nicht"))
}

pub fn remove(name: &str) -> io::Result<()> {
    let s = service(&manager()?, name, DELETE)?;
    // SAFETY: Der Griff ist offen
    check(unsafe { DeleteService(s.0) })
}
