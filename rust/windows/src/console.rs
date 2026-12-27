//! Konsole: Tasten einzeln lesen, Farben, Tastaturbelegung.

use crate::{check, wide};
use std::io;
use std::mem::zeroed;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Globalization::CP_UTF8;
use windows_sys::Win32::System::Console::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, PostMessageW, WM_INPUTLANGCHANGEREQUEST};

fn input() -> HANDLE {
    // SAFETY: ohne eigene Zeiger
    unsafe { GetStdHandle(STD_INPUT_HANDLE) }
}

fn output() -> HANDLE {
    // SAFETY: ohne eigene Zeiger
    unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }
}

fn mode(h: HANDLE) -> io::Result<u32> {
    let mut m = 0;
    // SAFETY: schreibt nur in `m`
    check(unsafe { GetConsoleMode(h, &mut m) })?;
    Ok(m)
}

/// Einstellungen der Konsole. `drop` stellt die alten wieder her.
pub struct Console {
    modes: (u32, u32),
    pages: (u32, u32),
}

impl Drop for Console {
    fn drop(&mut self) {
        // SAFETY: nur Zahlen
        unsafe {
            SetConsoleMode(input(), self.modes.0);
            SetConsoleMode(output(), self.modes.1);
            SetConsoleCP(self.pages.0);
            SetConsoleOutputCP(self.pages.1);
        }
    }
}

impl Console {
    fn save() -> io::Result<Self> {
        // SAFETY: ohne Angaben
        Ok(Self { modes: (mode(input())?, mode(output())?), pages: unsafe { (GetConsoleCP(), GetConsoleOutputCP()) } })
    }

    /// Ganzer Bildschirm: Farben, Umlaute und jede Taste sofort.
    pub fn full() -> io::Result<Self> {
        let c = Self::save()?;
        // SAFETY: nur Zahlen
        unsafe {
            check(SetConsoleMode(output(), c.modes.1 | ENABLE_VIRTUAL_TERMINAL_PROCESSING | ENABLE_PROCESSED_OUTPUT))?;
            SetConsoleMode(input(), ENABLE_WINDOW_INPUT | ENABLE_EXTENDED_FLAGS);
            SetConsoleCP(CP_UTF8);
            SetConsoleOutputCP(CP_UTF8);
        }
        Ok(c)
    }

    /// Zeigt nicht, was getippt wird.
    pub fn hidden() -> io::Result<Self> {
        let c = Self::save()?;
        // SAFETY: nur Zahlen
        unsafe { SetConsoleMode(input(), c.modes.0 & !ENABLE_ECHO_INPUT) };
        Ok(c)
    }
}

/// Spalten und Zeilen des Fensters.
pub fn size() -> Option<(usize, usize)> {
    // SAFETY: `i` gehört uns
    let i = unsafe {
        let mut i: CONSOLE_SCREEN_BUFFER_INFO = zeroed();
        check(GetConsoleScreenBufferInfo(output(), &mut i)).ok()?;
        i.srWindow
    };
    Some(((i.Right - i.Left + 1).max(0) as usize, (i.Bottom - i.Top + 1).max(0) as usize))
}

/// Gedrückte Taste: ihre Nummer und das Zeichen, das die eingestellte
/// Belegung dafür liefert.
pub struct Key {
    pub code: u16,
    pub char: Option<char>,
}

static CAPS: AtomicBool = AtomicBool::new(false);

/// Feststelltaste beim letzten Tastendruck.
pub fn caps_lock() -> bool {
    CAPS.load(Relaxed)
}

/// Wartet auf eine Taste.
pub fn key() -> io::Result<Key> {
    loop {
        // SAFETY: `r` hat Platz für ein Ereignis, `EventType` sagt, welches es ist
        unsafe {
            let (mut r, mut n): (INPUT_RECORD, _) = (zeroed(), 0);
            check(ReadConsoleInputW(input(), &mut r, 1, &mut n))?;
            if n == 1 && u32::from(r.EventType) == KEY_EVENT && r.Event.KeyEvent.bKeyDown != 0 {
                let k = r.Event.KeyEvent;
                CAPS.store(k.dwControlKeyState & CAPSLOCK_ON != 0, Relaxed);
                let char = char::from_u32(k.uChar.UnicodeChar.into()).filter(|c| !c.is_control());
                return Ok(Key { code: k.wVirtualKeyCode, char });
            }
        }
    }
}

/// Stellt das Fenster auf eine Belegung um (`00000407` für Deutsch).
pub fn set_keyboard(layout: &str) {
    // SAFETY: Der Name endet mit null
    unsafe {
        let l = LoadKeyboardLayoutW(wide(layout).as_ptr(), KLF_ACTIVATE | KLF_SETFORPROCESS);
        let w = GetConsoleWindow();
        if !w.is_null() && !l.is_null() {
            PostMessageW(w, WM_INPUTLANGCHANGEREQUEST, 0, l as isize);
        }
    }
}

/// Sprache der Belegung (0x0407 für Deutsch).
pub fn keyboard() -> u16 {
    // SAFETY: ohne eigene Zeiger
    unsafe {
        let w = GetConsoleWindow();
        let thread = if w.is_null() { 0 } else { GetWindowThreadProcessId(w, std::ptr::null_mut()) };
        let l = GetKeyboardLayout(thread);
        (if l.is_null() { GetKeyboardLayout(0) } else { l }) as usize as u16
    }
}
