//! Ersetzt Benutzernamen in den Diagnosedaten durch `Benutzer-1`, `Benutzer-2`
//! und so weiter. Derselbe Name bekommt in allen Dateien denselben Platzhalter,
//! damit Zusammenhänge erkennbar bleiben. Die Zuordnung steht nirgends.

use serde_json::Value;
use std::collections::HashMap;

/// Keine Personen: eingebaute Konten, der Server selbst und Wörter, ohne die
/// ein Protokoll unlesbar wäre.
const GENERIC: &[&str] = &[
    "-",
    "admin",
    "administrator",
    "all users",
    "automatik",
    "backup",
    "bastion",
    "bastion-server",
    "benutzer",
    "bereinigung",
    "default",
    "default user",
    "gast",
    "guest",
    "localsystem",
    "public",
    "root",
    "server",
    "server-update",
    "system",
    "user",
    "zeitplan",
];
const LABEL: &str = "Benutzer-";
/// Der Ordner danach heißt wie ein Benutzer.
const HOMES: &[&str] = &["users", "benutzer", "home", "documents and settings"];
/// Felder, deren ganzer Inhalt ein Benutzername ist.
const FIELDS: &[&str] = &["user", "username", "share_user", "smtp_user", "created_by", "decided_by"];
/// `getty@tty1.service` ist keine Adresse.
const UNITS: &[&str] = &["service", "socket", "slice", "scope", "mount", "timer", "target", "path", "device"];

#[derive(Default)]
pub struct Names {
    /// Kleingeschriebener Name und seine Nummer.
    all: HashMap<String, usize>,
    /// Dieselben nach ihrem ersten Zeichen, lange zuerst.
    first: HashMap<char, Vec<(String, usize)>>,
}

fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `FIRMA\max` und `max@firma.de` sind derselbe Benutzer wie `max`.
fn account(name: &str) -> &str {
    let name = name.trim();
    let name = name.rsplit_once('\\').map_or(name, |n| n.1);
    name.split_once('@').map_or(name, |n| n.0)
}

fn labeled(name: &str) -> bool {
    name.strip_prefix(LABEL).is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// Länge des Anfangs von `text`, der ohne Groß und Klein `name` ist.
fn starts(text: &str, name: &str) -> Option<usize> {
    let mut want = name.chars().peekable();
    for (i, c) in text.char_indices() {
        if want.peek().is_none() {
            return Some(i);
        }
        for l in c.to_lowercase() {
            if want.next() != Some(l) {
                return None;
            }
        }
    }
    want.peek().is_none().then_some(text.len())
}

impl Names {
    /// Ein Konto, es wird überall ersetzt.
    pub fn add(&mut self, name: &str) {
        self.account(account(name));
    }

    fn account(&mut self, name: &str) -> Option<usize> {
        let n = self.number(name)?;
        let low = name.to_lowercase();
        // Ein einzelnes Zeichen oder eine kleine Zahl steht überall
        let digits = low.chars().all(|c| c.is_ascii_digit());
        // und `/dev/sda` ist kein Benutzer
        if low != "dev"
            && low.chars().count() >= if digits { 4 } else { 2 }
            && let Some(c) = low.chars().next()
        {
            let list = self.first.entry(c).or_default();
            if !list.iter().any(|x| x.0 == low) {
                list.push((low, n));
                list.sort_by_key(|x| std::cmp::Reverse(x.0.len()));
            }
        }
        Some(n)
    }

    /// Ein Name aus einem Pfad oder einer Adresse gilt nur dort: Der Ordner
    /// `/home/daten` soll nicht jedes Wort „Daten“ ersetzen.
    fn number(&mut self, name: &str) -> Option<usize> {
        let low = name.to_lowercase();
        if low.is_empty() || GENERIC.contains(&&*low) || labeled(name) {
            return None;
        }
        if let Some(n) = self.all.get(&low) {
            return Some(*n);
        }
        let n = self.all.len() + 1;
        self.all.insert(low, n);
        Some(n)
    }

    /// Merkt sich, wer im Protokoll des Servers etwas getan hat. Im
    /// Audit-Protokoll selbst fehlen ältere Einträge.
    pub fn learn(&mut self, log: &str) {
        for line in log.lines() {
            for mark in ["[audit] ", "Anmeldung von "] {
                if let Some((name, _)) = line.split_once(mark).and_then(|l| l.1.split_once(": ")) {
                    self.add(name);
                }
            }
        }
    }

    /// Ein Feld, das nur den Namen enthält.
    fn field(&mut self, text: &str) -> String {
        let name = account(text);
        match self.account(name) {
            Some(n) => {
                let (domain, rest) = text.split_at(text.rfind('\\').map_or(0, |i| i + 1));
                format!("{domain}{}", rest.replacen(name, &format!("{LABEL}{n}"), 1))
            }
            None => self.text(text),
        }
    }

    pub fn value(&mut self, v: &mut Value) {
        match v {
            Value::String(t) => *t = self.text(t),
            Value::Array(a) => a.iter_mut().for_each(|v| self.value(v)),
            Value::Object(o) => {
                for (k, v) in o {
                    match v {
                        Value::String(t) if FIELDS.contains(&&**k) => *t = self.field(t),
                        v => self.value(v),
                    }
                }
            }
            _ => {}
        }
    }

    pub fn text(&mut self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let (mut i, mut before) = (0, None);
        while let Some(c) = text[i..].chars().next() {
            let found = if before.is_none_or(|b| !word(b)) { self.at(text, i) } else { None };
            let (len, last) = match found {
                Some((len, n)) => {
                    out += &format!("{LABEL}{n}");
                    (len, '0')
                }
                None => {
                    out.push(c);
                    (c.len_utf8(), c)
                }
            };
            i += len;
            before = Some(last);
        }
        out
    }

    /// Beginnt hier ein Benutzername? Liefert seine Länge und Nummer.
    fn at(&mut self, text: &str, i: usize) -> Option<(usize, usize)> {
        let rest = &text[i..];
        let c = rest.chars().next().filter(|c| word(*c))?;
        if let Some(name) = home(&text[..i], rest) {
            return self.number(name).map(|n| (name.len(), n));
        }
        if !text[..i].ends_with(['.', '-', '%', '+'])
            && let Some(name) = mail(rest)
        {
            return self.number(name).map(|n| (name.len(), n));
        }
        let list = self.first.get(&c.to_lowercase().next()?)?;
        list.iter().find_map(|(name, n)| {
            let len = starts(rest, name)?;
            rest[len..].chars().next().is_none_or(|c| !word(c)).then_some((len, *n))
        })
    }
}

/// Der Ordner eines Benutzers, wenn `before` auf `\Users\` oder `/home/` endet.
fn home<'a>(before: &str, rest: &'a str) -> Option<&'a str> {
    let parent = before.trim_end_matches(['/', '\\']);
    if parent.len() == before.len() {
        return None;
    }
    let bytes = parent.as_bytes();
    HOMES.iter().find(|h| {
        let Some(at) = bytes.len().checked_sub(h.len()) else { return false };
        bytes[at..].eq_ignore_ascii_case(h.as_bytes()) && at > 0 && matches!(bytes[at - 1], b'/' | b'\\')
    })?;
    let end = rest.find(['/', '\\', '"', '\'', '<', '>', '|', ':', '*', '?', '\n', '\r', ',', ';', ')', ']']).unwrap_or(rest.len());
    // Mit Leerzeichen nur, wenn danach sicher ein Trenner kommt
    let name = if rest[end..].starts_with(['/', '\\']) { &rest[..end] } else { rest[..end].split_whitespace().next()? };
    Some(name).filter(|n| !n.is_empty())
}

/// Der vordere Teil einer E-Mail-Adresse.
fn mail(rest: &str) -> Option<&str> {
    let local = |c: char| c.is_alphanumeric() || "._%+-".contains(c);
    let name = &rest[..rest.find(|c| !local(c))?];
    let domain = rest[name.len()..].strip_prefix('@')?;
    let domain = &domain[..domain.find(|c: char| !c.is_alphanumeric() && c != '.' && c != '-').unwrap_or(domain.len())];
    let top = domain.trim_end_matches('.').rsplit_once('.')?.1;
    (top.len() >= 2 && top.chars().all(char::is_alphabetic) && !UNITS.contains(&top)).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn users() {
        let mut n = Names::default();
        ["FIRMA\\Max", "max.muster", "Jörg", "admin", "Zeitplan", "x", "12"].iter().for_each(|u| n.add(u));
        n.learn("2027/01/02 11:37:23 [audit] eva: login 10.0.0.1\n2027/01/02 Anmeldung von tom: Zeitüberschreitung\n");
        let cases = [
            ("max: login, MAX.MUSTER@firma.de, Maximum max_jobs", "Benutzer-1: login, Benutzer-2@firma.de, Maximum max_jobs"),
            ("FIRMA\\max und JÖRG", "FIRMA\\Benutzer-1 und Benutzer-3"),
            ("admin startet x mit 12 als Eva, tom", "admin startet x mit 12 als Benutzer-6, Benutzer-7"),
            (r"C:\Users\Max Huber\Desktop C:\Users\Public\x", r"C:\Users\Benutzer-8\Desktop C:\Users\Public\x"),
            (r#"{"p":"C:\\Users\\max\\x"}"#, r#"{"p":"C:\\Users\\Benutzer-1\\x"}"#),
            ("/home/lena: kein Zugriff, /home/lena/a, NB-LENA", "/home/Benutzer-9: kein Zugriff, /home/Benutzer-9/a, NB-LENA"),
            ("getty@tty1.service an pia@firma.de", "getty@tty1.service an Benutzer-10@firma.de"),
            (r"C:\Users\Benutzer-1\x", r"C:\Users\Benutzer-1\x"),
        ];
        for (text, want) in cases {
            assert_eq!(n.text(text), want);
            assert_eq!(n.text(want), want);
        }
        let mut v = json!({"created_by": "neu", "user": "admin", "status": "ok", "message": "von neu", "path": "D:\\neu"});
        n.value(&mut v);
        let b = "Benutzer-11";
        assert_eq!(v, json!({"created_by": b, "user": "admin", "status": "ok", "message": format!("von {b}"), "path": format!("D:\\{b}")}));
    }
}
