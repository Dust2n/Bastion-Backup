//! Datenformate und Blockspeicher von Bastion, gleich mit dem Go-Code.

pub mod bundle;
pub mod chunker;
pub mod layout;
pub mod model;
pub mod regf;
pub mod store;
pub mod winstream;

use anyhow::{Context, Result, ensure};
use ring::aead::{AES_256_GCM, LessSafeKey, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};

/// Größter Inhalt eines Blocks nach dem Entpacken.
const MAX_PLAIN: usize = 64 << 20;

fn key(k: &[u8]) -> LessSafeKey {
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, k).expect("Schlüssel hat 32 Byte"))
}

pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut b = [0; N];
    SystemRandom::new().fill(&mut b).ok().context("Zufallszahlen nicht verfügbar")?;
    Ok(b)
}

pub fn decompress(z: &[u8]) -> Result<Vec<u8>> {
    let size = match zstd::zstd_safe::get_frame_content_size(z) {
        Ok(Some(n)) => usize::try_from(n)?,
        _ => MAX_PLAIN,
    };
    ensure!(size <= MAX_PLAIN, "Datenblock ist zu groß");
    Ok(zstd::bulk::decompress(z, size)?)
}

pub fn hex(b: &[u8]) -> String {
    b.iter().fold(String::new(), |s, b| s + &format!("{b:02x}"))
}

/// Kennung aus 16 Byte. Windows legt ihre ersten drei Zahlen verkehrt herum
/// ab.
pub fn guid(b: &[u8], windows: bool) -> String {
    let part = |r: std::ops::Range<usize>| {
        let mut p = b[r.clone()].to_vec();
        if windows && r.end <= 8 {
            p.reverse();
        }
        hex(&p)
    };
    [part(0..4), part(4..6), part(6..8), part(8..10), part(10..16)].join("-")
}

/// Datenmenge wie in der Weboberfläche: Schritte von 1000, Komma, ab 100
/// ohne Nachkommastelle.
pub fn human(n: i64) -> String {
    scaled(n, 1000.0)
}

/// Arbeitsspeicher, wie üblich in Schritten von 1024.
pub fn memory(n: i64) -> String {
    scaled(n, 1024.0)
}

fn scaled(n: i64, step: f64) -> String {
    let (mut f, mut i) = (n as f64, 0);
    while f >= step && i < 4 {
        f /= step;
        i += 1;
    }
    let digits = usize::from(f < 100.0);
    format!("{f:.digits$} {}", ["B", "KB", "MB", "GB", "TB"][i]).replace(".0 ", " ").replace('.', ",")
}

#[cfg(test)]
mod tests {
    use super::{human, memory};

    #[test]
    fn sizes_read_like_the_web_ui() {
        assert_eq!(human(0), "0 B");
        assert_eq!(human(999), "999 B");
        assert_eq!(human(14_761_914_073), "14,8 GB");
        assert_eq!(human(50_000_000), "50 MB");
        assert_eq!(human(128_900_000_000), "129 GB");
        assert_eq!(memory(4 << 30), "4 GB");
        assert_eq!(memory(3 << 29), "1,5 GB");
    }
}
