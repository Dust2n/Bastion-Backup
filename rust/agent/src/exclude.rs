//! Ausschlüsse eines Plans. Die Regeln sind gleich mit `internal/fsx`.

use std::borrow::Cow;

/// Für eine Wiederherstellung nie nötig.
const LINUX: [&str; 11] = [
    "tmp/*",
    "var/tmp/*",
    "var/cache/apt/archives/*.deb",
    "swapfile",
    "swap.img",
    ".bastion-snap*",
    "lost+found/*",
    "boot/bastion",
    "bastion",
    "etc/grub.d/42_bastion",
    "run/bastion",
];

const WINDOWS: [&str; 12] = [
    "pagefile.sys",
    "hiberfil.sys",
    "swapfile.sys",
    "dumpstack.log.tmp",
    "System Volume Information",
    "$WINDOWS.~BT",
    "$WINDOWS.~WS",
    "Windows/SoftwareDistribution/Download/*",
    "Windows/Temp/*",
    "Users/*/AppData/Local/Temp/*",
    "ProgramData/Bastion/cache/*",
    "BastionRecovery",
];

pub fn system(windows: bool) -> &'static [&'static str] {
    if windows { &WINDOWS } else { &LINUX }
}

/// Windows schreibt Dateien der Registrierung, ohne ihre Zeiten zu ändern.
/// Eine alte neben neuen Protokollen passt nicht zusammen, das System startet
/// damit nicht. Sie werden deshalb immer gelesen.
pub fn always_read(windows: bool, rel: &str) -> bool {
    if !windows {
        return false;
    }
    let rel = rel.to_lowercase();
    let name = rel.rsplit('/').next().unwrap_or(&rel);
    rel.starts_with("windows/system32/config/")
        || ["ntuser.dat", "usrclass.dat"].iter().any(|p| name.starts_with(p))
        || [".log1", ".log2", ".blf", ".regtrans-ms", ".hve"].iter().any(|e| name.ends_with(e))
}

/// Windows unterscheidet nicht zwischen Groß und klein.
fn norm(windows: bool, s: &str) -> Cow<'_, str> {
    if windows { s.replace('\\', "/").to_lowercase().into() } else { s.into() }
}

pub struct Excludes {
    windows: bool,
    all: Vec<String>,
}

impl Excludes {
    /// `windows`: Das zu lesende System ist ein Windows.
    pub fn new(windows: bool) -> Self {
        Self { windows, all: vec![] }
    }

    /// Ein vollständiger Pfad gilt nur innerhalb von `root`, alles andere
    /// ist schon relativ dazu.
    pub fn add(&mut self, root: &str, pattern: &str) {
        let p = self.below(root, pattern).filter(|r| !r.is_empty()).unwrap_or_else(|| norm(self.windows, pattern).replace('\\', "/"));
        let p = p.trim_matches('/');
        if !p.is_empty() {
            self.all.push(p.into());
        }
    }

    /// Lässt den Inhalt eines Ordners weg, der Ordner selbst bleibt.
    /// `false`: Er liegt nicht in `root`.
    pub fn add_below(&mut self, root: &str, path: &str) -> bool {
        let Some(r) = self.below(root, path) else { return false };
        self.all.push(if r.is_empty() { "*".into() } else { format!("{r}/*") });
        true
    }

    pub fn matches(&self, rel: &str) -> bool {
        let rel = &*norm(self.windows, rel);
        self.all.iter().any(|p| {
            // `Temp/*` meint auch alles in den Ordnern darunter
            p == rel || p.strip_suffix('*').is_some_and(|d| d.ends_with('/') && rel.starts_with(d)) || glob(p.as_bytes(), rel.as_bytes())
        })
    }

    fn below(&self, root: &str, path: &str) -> Option<String> {
        let (root, path) = (norm(self.windows, root), norm(self.windows, path));
        let r = path.trim_end_matches('/').strip_prefix(root.trim_end_matches('/'))?;
        if r.is_empty() { Some(String::new()) } else { Some(r.strip_prefix('/')?.into()) }
    }
}

/// `*` und `?` gelten innerhalb eines Namens, `[a-z]` für ein Zeichen.
fn glob(p: &[u8], s: &[u8]) -> bool {
    match (p.split_first(), s.split_first()) {
        (None, _) => s.is_empty(),
        (Some((b'*', rest)), _) => glob(rest, s) || s.first().is_some_and(|c| *c != b'/') && glob(p, &s[1..]),
        (_, None) => false,
        (Some((b'?', rest)), Some((c, _))) => *c != b'/' && glob(rest, &s[char_len(*c).min(s.len())..]),
        (Some((b'[', rest)), Some((c, tail))) => match class(rest, *c) {
            Some((hit, rest)) => hit && *c != b'/' && glob(rest, tail),
            None => false,
        },
        (Some((a, rest)), Some((c, tail))) => a == c && glob(rest, tail),
    }
}

fn char_len(first: u8) -> usize {
    match first {
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xff => 4,
        _ => 1,
    }
}

/// Liest eine Klasse nach `[`: trifft sie zu, und was folgt danach?
fn class(p: &[u8], c: u8) -> Option<(bool, &[u8])> {
    let end = 1 + p.get(1..)?.iter().position(|b| *b == b']')?;
    let (mut set, not) = p[..end].strip_prefix(b"^").map_or((&p[..end], false), |s| (s, true));
    let mut hit = false;
    while let Some(&a) = set.first() {
        let to = if set.len() > 2 && set[1] == b'-' { set[2] } else { a };
        hit |= (a..=to).contains(&c);
        set = &set[if set.len() > 2 && set[1] == b'-' { 3 } else { 1 }..];
    }
    Some((hit != not, &p[end + 1..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(root: &str, pattern: &str, rel: &str) -> bool {
        let mut e = Excludes::new(cfg!(windows));
        e.add(root, pattern);
        e.matches(rel)
    }

    #[test]
    fn patterns() {
        for (p, rel) in [
            ("tmp/*", "tmp/a/b"),
            ("*.iso", "x.iso"),
            ("a[1].txt", "a[1].txt"),
            ("a[0-9].txt", "a7.txt"),
            ("a[^0-9]", "ab"),
            ("/srv/daten/alt/*", "alt/x"),
            ("home/*/.cache/*", "home/kim/.cache/x"),
            ("b?ro", "büro"),
            ("\\ordner\\", "ordner"),
        ] {
            assert!(hit("/srv/daten", p, rel), "{p} trifft {rel} nicht");
        }
        for (p, rel) in
            [("*.iso", "a/x.iso"), ("swapfile", "a/swapfile"), ("tmp/*", "tmp"), ("a[1].txt", "a2.txt"), ("a[^0-9]", "a7"), ("", "a")]
        {
            assert!(!hit("/srv/daten", p, rel), "{p} trifft {rel}");
        }
    }

    #[test]
    fn own_storage() {
        let mut e = Excludes::new(cfg!(windows));
        assert!(e.add_below("/", "/srv/speicher"));
        assert!(!e.add_below("/home", "/srv/speicher"));
        assert!(!e.add_below("/srv/spei", "/srv/speicher"));
        assert!(e.matches("srv/speicher/x") && !e.matches("srv/speicher"));
    }
}
