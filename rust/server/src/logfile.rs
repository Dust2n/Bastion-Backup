//! Meldungen des Servers: auf den Bildschirm und in `server.log`.

use std::fmt::Arguments;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::sync::OnceLock;

static FILE: OnceLock<File> = OnceLock::new();

macro_rules! log {
    ($($a:tt)*) => { $crate::logfile::write(format_args!($($a)*)) };
}

pub fn open(dir: &Path) -> std::io::Result<()> {
    // Hier liegen Schlüssel und Datenbank
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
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
