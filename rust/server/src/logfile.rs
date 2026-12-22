//! Meldungen des Servers: auf den Bildschirm und in `server.log`.

use std::fmt::Arguments;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::OnceLock;

static FILE: OnceLock<File> = OnceLock::new();

macro_rules! log {
    ($($a:tt)*) => { $crate::logfile::write(format_args!($($a)*)) };
}

pub fn open(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let f = OpenOptions::new().create(true).append(true).mode(0o600).open(dir.join("server.log"))?;
    let _ = FILE.set(f);
    Ok(())
}

pub fn write(text: Arguments) {
    let Some(mut f) = FILE.get() else { return eprintln!("{text}") };
    // In einem Stück, damit sich gleichzeitige Meldungen nicht mischen
    let line = format!("{} {text}\n", jiff::ZonedDateTime::now().strftime("%Y/%m/%d %H:%M:%S"));
    let _ = f.write_all(line.as_bytes());
    let _ = std::io::stderr().write_all(line.as_bytes());
}
