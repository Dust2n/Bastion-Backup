//! Bedienung des Rettungssystems: Menüs auf dem ganzen Bildschirm oder, wenn
//! es keine Konsole gibt, einfache Zeilen.
//!
//! Die Schrift von WinPE kennt nur die Zeichen der Codepage 437.

use super::os::{self, Console};
use crate::client::clean_fingerprint;
use crate::upload::lock;
use crate::{VERSION, clock};
use crossbeam_channel::{Receiver, RecvTimeoutError};
use serde::Deserialize;
use std::fmt::Write as _;
use std::io::{Write, stdin, stdout};
use std::sync::{Arc, Mutex};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

const RESET: &str = "\x1b[0m";
const BACK: &str = "\x1b[48;5;17m";
const BAR: &str = "\x1b[48;5;24m\x1b[38;5;255m";
const BOX: &str = "\x1b[48;5;236m\x1b[38;5;255m";
const RED: &str = "\x1b[48;5;88m\x1b[38;5;255m";
const FIELD: &str = "\x1b[48;5;255m\x1b[38;5;16m";
const PICKED: &str = "\x1b[48;5;33m\x1b[38;5;255m\x1b[1m";
const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[38;5;249m";
const BLUE: &str = "\x1b[38;5;117m";
const GREEN: &str = "\x1b[38;5;120m";
const PINK: &str = "\x1b[38;5;210m";
const YELLOW: &str = "\x1b[38;5;221m";
const WHITE: &str = "\x1b[38;5;255m";

const PICK: &str = "↑↓ wählen · Enter OK · Esc zurück";
const TICK: &str = "↑↓ wählen · Leertaste an/aus · Enter weiter · Esc zurück";
/// Kästchen in der ersten Spalte von `check`.
pub const ON: &str = "[x]";
pub const OFF: &str = "[ ]";
/// So oft erneuert sich der Bildschirm ohne Tastendruck.
const REFRESH: Duration = Duration::from_secs(2);

#[derive(PartialEq, Debug)]
enum Key {
    Char(char),
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Enter,
    Esc,
    Back,
    Other,
}

/// Adresse des Servers, auf dem Rettungsmedium hinterlegt oder eingegeben.
#[derive(Deserialize, Default, Clone, PartialEq)]
#[serde(default)]
pub struct Server {
    #[serde(rename = "server")]
    pub url: String,
    pub fingerprint: String,
}

impl Server {
    pub fn new(url: &str, fingerprint: &str) -> Self {
        Self { url: url.trim().trim_end_matches('/').into(), fingerprint: clean_fingerprint(fingerprint) }
    }
}

struct Work {
    title: String,
    hint: &'static str,
    percent: f64,
    lines: Vec<String>,
}

#[derive(Default)]
struct View {
    log: Vec<String>,
    work: Option<Work>,
    server: Server,
    reached: Option<bool>,
    english: bool,
}

pub struct Ui {
    /// `None`: Es gibt keine Konsole.
    console: Option<Console>,
    /// Wer zeichnet, hält diese Sperre.
    view: Mutex<View>,
}

/// Sichtbare Zeichen ohne Farben.
fn width(t: &str) -> usize {
    plain(t).chars().count()
}

fn plain(t: &str) -> String {
    let mut esc = false;
    t.chars()
        .filter(|&c| {
            let hide = esc || c == '\x1b';
            esc = hide && c != 'm';
            !hide
        })
        .collect()
}

/// Kürzt oder füllt auf genau `n` Zeichen, Farben bleiben.
fn fit(t: &str, n: usize) -> String {
    let (total, mut seen, mut esc, mut out) = (width(t), 0, false, String::new());
    for c in t.chars() {
        if esc || c == '\x1b' {
            esc = c != 'm';
            out.push(c);
        } else if seen < n {
            out.push(if total > n && seen == n - 1 { '~' } else { c });
            seen += 1;
        }
    }
    out + &" ".repeat(n - seen)
}

/// Bricht zu lange Zeilen an Leerzeichen um. Was unter einer Angabe wie
/// `Ziel:    ` weitergeht, steht auch unter ihr.
fn wrap(lines: &[String], room: usize) -> Vec<String> {
    let mut out = vec![];
    for l in lines.iter().flat_map(|l| l.split('\n')) {
        if width(l) <= room {
            out.push(l.into());
            continue;
        }
        let indent = l.split_once(": ").filter(|(name, _)| width(name) < 10 && !name.contains(' '));
        let indent = indent.map_or(0, |(name, rest)| width(name) + 2 + rest.len() - rest.trim_start().len());
        let mut line = String::new();
        for word in l.split_inclusive(' ') {
            if width(&line) + width(word.trim_end()) > room && !line.trim().is_empty() {
                out.push(std::mem::replace(&mut line, " ".repeat(indent)));
            }
            line += word;
        }
        out.push(line);
    }
    out
}

/// So breit darf ein Text in einem Fenster sein.
fn room() -> usize {
    os::screen_size().0.saturating_sub(8).min(100)
}

/// Rahmen und Abstände um eine Tabelle.
const MARGIN: usize = 6;

/// Macht auf schmalen Konsolen die Spalten mit dem meisten freien Platz
/// schmaler, danach die breitesten.
fn narrow(mut widths: Vec<usize>, rows: &[Vec<String>], screen: usize) -> Vec<usize> {
    let used = |i: usize| rows.iter().filter_map(|r| r.get(i)).map(|c| width(c)).max().unwrap_or(0);
    while widths.iter().map(|w| w + 2).sum::<usize>() + MARGIN > screen.saturating_sub(4) {
        let free = |i: usize| widths[i].saturating_sub(used(i));
        let Some(i) = (0..widths.len()).filter(|i| widths[*i] > 6).max_by_key(|i| (free(*i), widths[*i])) else { break };
        widths[i] -= 1;
    }
    widths
}

fn at(x: usize, y: usize) -> String {
    format!("\x1b[{};{}H", y + 1, x + 1)
}

/// Ein Fenster in der Mitte des Bildschirms.
struct Page {
    out: String,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    style: &'static str,
}

impl Page {
    fn text(&mut self, row: usize, style: &str, t: &str) {
        if row < self.height {
            let _ = write!(self.out, "{}{}{style}{}{RESET}", at(self.x, self.y + row), self.style, fit(t, self.width));
        }
    }

    fn lines(&mut self, style: &str, lines: &[String]) {
        lines.iter().enumerate().for_each(|(i, l)| self.text(i, style, l));
    }

    fn show(self) {
        let mut o = stdout().lock();
        let _ = o.write_all(self.out.as_bytes()).and_then(|()| o.flush());
    }
}

impl View {
    fn log(&self) -> &str {
        self.log.last().map_or("", |l| l)
    }

    fn page(&self, hint: &str, title: &str, style: &'static str, width: usize, height: usize) -> Page {
        let (w, h) = os::screen_size();
        let mut out = format!("{RESET}{BACK}\x1b[2J");
        (1..h - 1).for_each(|y| out += &(at(0, y) + &" ".repeat(w)));
        let head = format!("  {BOLD}▓ BASTION{RESET}{BAR}  {DIM}│{WHITE} Rettungssystem {VERSION}");
        let _ = write!(out, "{}{BAR}{}", at(0, 0), fit(&head, w));
        let state = match self.reached {
            _ if self.server.url.is_empty() => format!("{YELLOW}keine Adresse{WHITE}"),
            None => "wird geprüft".into(),
            Some(true) => format!("{GREEN}erreichbar{WHITE}"),
            Some(false) => format!("{PINK}nicht erreichbar{WHITE}"),
        };
        let server = format!("Server: {} {state}", self.server.url.trim_start_matches("https://"));
        let always = format!("Tastatur: {}   {} ", self.keyboard(), clock::now().strftime("%H:%M"));
        let (net, hint) = (format!("Netz: {}   ", addresses()), if hint.is_empty() { String::new() } else { format!("{hint}   ") });
        // auf schmalen Konsolen ist der Zustand des Servers das Wichtigste
        let room = w.saturating_sub(self::width(&server) + self::width(&always) + 2);
        let (net, hint) = match self::width(&net) {
            n if n + self::width(&hint) <= room => (&*net, &*hint),
            n if n <= room => (&*net, ""),
            _ => ("", ""),
        };
        let (left, right) = (format!(" {net}{server}"), format!(" {hint}{always}"));
        let _ = write!(out, "{}{BAR}{}{right}", at(0, h - 1), fit(&left, w.saturating_sub(right.chars().count())));

        let (bw, bh) = (width.clamp(24, w - 4), height.min(h - 4));
        let (x, y) = ((w - bw) / 2, (h - bh) / 2);
        let line = "─".repeat(bw - 2);
        let _ = write!(out, "{}{style}{BLUE}┌{line}┐{} {WHITE}{BOLD}{title}{RESET}{style} {BLUE}", at(x, y), at(x + 3, y));
        for i in 1..bh - 1 {
            let _ = write!(out, "{}│{}│", at(x, y + i), " ".repeat(bw - 2));
        }
        let _ = write!(out, "{}└{line}┘{RESET}", at(x, y + bh - 1));
        Page { out, x: x + 2, y: y + 1, width: bw - 4, height: bh - 2, style }
    }

    fn keyboard(&self) -> &'static str {
        if self.english { "US" } else { "DE" }
    }

    fn draw_work(&self) {
        let Some(k) = &self.work else { return };
        let (w, h) = os::screen_size();
        let rows = (h.saturating_sub(16)).max(3);
        let mut p = self.page(k.hint, &k.title, BOX, w.saturating_sub(8).min(100), rows + 10);
        p.lines("", &k.lines[..k.lines.len().min(3)]);
        let all = p.width - 8;
        let done = ((all as f64 * k.percent / 100.0) as usize).min(all);
        p.text(4, "", &format!("{GREEN}{}{DIM}{}{WHITE}{BOLD} {:5.1}%", "█".repeat(done), "░".repeat(all - done), k.percent));
        p.text(6, BLUE, "Protokoll");
        for (i, l) in self.log[self.log.len().saturating_sub(rows)..].iter().enumerate() {
            let bad = l.contains("Fehler") || l.contains("fehlgeschlagen");
            p.text(7 + i, if bad { PINK } else { DIM }, l);
        }
        p.show();
    }
}

pub fn addresses() -> String {
    let ips: Vec<_> = super::cards().iter().flat_map(crate::system::Nic::v4).collect();
    if ips.is_empty() { "keine IP-Adresse".into() } else { ips.join(", ") }
}

/// Zeigt einen Fortschritt, bis er endet.
pub struct Progress<'a>(&'a Ui);

impl Progress<'_> {
    /// Wartet höchstens so lange auf Esc.
    pub fn escaped(&self, wait: Duration) -> bool {
        let Some(c) = &self.0.console else {
            sleep(wait);
            return false;
        };
        if let Some(w) = &mut lock(&self.0.view).work {
            w.hint = "Esc abbrechen";
        }
        self.0.key(c, wait) == Some(Key::Esc)
    }

    pub fn set(&self, percent: f64, lines: &[&str]) {
        if let Some(w) = &mut lock(&self.0.view).work {
            (w.percent, w.lines) = (percent, lines.iter().map(|l| (*l).to_owned()).collect());
        }
    }
}

impl Drop for Progress<'_> {
    fn drop(&mut self) {
        lock(&self.0.view).work = None;
    }
}

impl Ui {
    pub fn open() -> Arc<Self> {
        let console = Console::open();
        if console.is_some() {
            print!("\x1b[?1049h\x1b[?25l"); // eigener Bildschirm ohne Cursor
        }
        let ui = Arc::new(Self { console, view: Mutex::default() });
        let u = ui.clone();
        thread::spawn(move || {
            let mut last = String::new();
            loop {
                let v = lock(&u.view);
                if u.console.is_some() {
                    v.draw_work();
                } else if let Some(w) = v.work.as_ref().filter(|w| !w.lines.is_empty()) {
                    let l = format!("{:5.1} % {}", w.percent, w.lines.join(" · "));
                    if l != last {
                        println!("{l}");
                        last = l;
                    }
                }
                drop(v);
                sleep(Duration::from_secs(if u.console.is_some() { 1 } else { 5 }));
            }
        });
        let u = ui.clone();
        thread::spawn(move || u.watch_server());
        ui
    }

    pub fn close(&self) {
        // Nach dem Schließen zeichnet nichts mehr
        lock(&self.view).work = None;
        if let Some(c) = &self.console {
            print!("{RESET}\x1b[2J\x1b[H\x1b[?25h\x1b[?1049l");
            let _ = stdout().flush();
            c.close();
        }
    }

    /// Zeile für das Protokoll auf dem Bildschirm.
    pub fn log(&self, line: &str) {
        let mut v = lock(&self.view);
        if self.console.is_none() {
            println!("{line}");
        }
        v.log.push(line.into());
        if v.log.len() > 200 {
            v.log.remove(0);
        }
    }

    pub fn last_line(&self) -> String {
        lock(&self.view).log().into()
    }

    // ---------- Server und Tastatur ----------

    pub fn server(&self) -> Server {
        lock(&self.view).server.clone()
    }

    pub fn set_server(&self, s: Server) {
        let mut v = lock(&self.view);
        (v.server, v.reached) = (s, None);
    }

    /// Prüft im Hintergrund, ob der Server antwortet.
    fn watch_server(&self) {
        let (mut checked, mut at) = (Server::default(), Instant::now());
        loop {
            let s = self.server();
            if !s.url.is_empty() && (s != checked || at.elapsed() > Duration::from_secs(10)) {
                let ok = super::sync_clock(&s);
                let mut v = lock(&self.view);
                if v.server == s {
                    v.reached = Some(ok);
                }
                (checked, at) = (s, Instant::now());
            }
            sleep(Duration::from_millis(500));
        }
    }

    pub fn keyboard(&self) -> &'static str {
        lock(&self.view).keyboard()
    }

    pub fn set_keyboard(&self, english: bool) {
        if os::set_keyboard(english) {
            lock(&self.view).english = english;
        }
    }

    // ---------- Tasten ----------

    fn key(&self, c: &Console, wait: Duration) -> Option<Key> {
        read_key(&c.keys, wait)
    }

    /// Fragt in einer Zeile. Ohne Eingabe geht es nicht weiter.
    fn ask(&self, question: &str, hidden: bool) -> String {
        print!("{question} ");
        let _ = stdout().flush();
        let echo = hidden.then(os::hide_input);
        let mut l = String::new();
        if stdin().read_line(&mut l).unwrap_or(0) == 0 {
            println!("\nKeine Eingabe mehr möglich, Abbruch.");
            std::process::exit(1);
        }
        if echo.is_some() {
            println!();
        }
        l.trim_start_matches('\u{feff}').trim().into()
    }

    fn number(&self, max: usize, empty: &str) -> Option<usize> {
        loop {
            let v = self.ask(&format!("Auswahl (Enter = {empty}):"), false);
            match v.parse::<usize>() {
                _ if v.is_empty() => return None,
                Ok(n) if (1..=max).contains(&n) => return Some(n - 1),
                _ => println!("  Bitte eine Zahl von 1 bis {max} eingeben."),
            }
        }
    }

    // ---------- Fenster ----------

    pub fn menu(&self, title: &str, lines: &[String], items: &[(&str, String)]) -> Option<usize> {
        let Some(c) = &self.console else {
            header(title, lines);
            items.iter().enumerate().for_each(|(i, (l, _))| println!("  {}) {l}", i + 1));
            return self.number(items.len(), "zurück");
        };
        let mut sel = 0;
        loop {
            let lines = &wrap(lines, room());
            let about = items.iter().map(|(_, a)| width(a) + 8);
            let widest = lines.iter().map(|l| width(l)).chain(about).max().unwrap_or(0) + 6;
            // Auf einem kleinen Bildschirm steht nur die Erklärung zur Auswahl
            let tall = lines.len() + items.len() * 2 + 5;
            let roomy = tall <= os::screen_size().1 - 4;
            let (step, height) = if roomy { (2, tall) } else { (1, lines.len() + items.len() + 6) };
            let mut p = lock(&self.view).page(PICK, title, BOX, widest.max(64), height);
            p.lines(DIM, lines);
            let top = lines.len() + 1;
            for (i, (label, about)) in items.iter().enumerate() {
                let (style, mark) = if i == sel { (PICKED, "►") } else { ("", " ") };
                p.text(top + i * step, style, &format!(" {mark} {}  {label}", i + 1));
                if roomy {
                    p.text(top + i * step + 1, DIM, &format!("        {about}"));
                } else if i == sel {
                    p.text(top + items.len() + 1, DIM, &format!("      {about}"));
                }
            }
            p.show();
            match self.key(c, REFRESH) {
                Some(Key::Up) => sel = (sel + items.len() - 1) % items.len(),
                Some(Key::Down | Key::Char('\t')) => sel = (sel + 1) % items.len(),
                Some(Key::Enter) => return Some(sel),
                Some(Key::Esc) => return None,
                Some(Key::Char(k)) => {
                    let n = k.to_digit(10).unwrap_or(0) as usize;
                    if (1..=items.len()).contains(&n) {
                        return Some(n - 1);
                    }
                }
                _ => {}
            }
        }
    }

    /// Tabelle zum Auswählen. Zu jeder Spalte gehören Name und Breite.
    pub fn choose(&self, title: &str, lines: &[String], cols: &[(&str, usize)], rows: &[Vec<String>]) -> Option<usize> {
        self.table(title, lines, cols, &mut rows.to_vec(), PICK)
    }

    /// Tabelle zum Ankreuzen. Zeilen, die nicht mit `ON` oder `OFF` anfangen,
    /// stehen fest. `false`: zurück.
    pub fn check(&self, title: &str, lines: &[String], cols: &[(&str, usize)], rows: &mut [Vec<String>]) -> bool {
        if self.console.is_some() {
            return self.table(title, lines, cols, rows, TICK).is_some();
        }
        println!("Nummer eingeben, um eine Zeile an- oder abzuwählen.");
        while let Some(i) = self.table(title, lines, cols, rows, TICK) {
            tick(&mut rows[i]);
        }
        true
    }

    fn table(&self, title: &str, lines: &[String], cols: &[(&str, usize)], rows: &mut [Vec<String>], hint: &str) -> Option<usize> {
        let Some(c) = &self.console else {
            header(title, lines);
            rows.iter().enumerate().for_each(|(i, r)| println!("  [{}] {}", i + 1, r.join("  ")));
            return self.number(rows.len(), if hint == TICK { "weiter" } else { "zurück" });
        };
        let widths = narrow(cols.iter().map(|(_, w)| *w).collect(), rows, os::screen_size().0);
        let row = |cells: Vec<&str>| cells.iter().zip(&widths).fold(" ".to_owned(), |s, (t, w)| s + &fit(t, *w) + "  ");
        let lines = &wrap(lines, (widths.iter().map(|w| w + 2).sum::<usize>() + MARGIN).saturating_sub(4).min(room()));
        let (mut sel, mut top) = (0usize, 0usize);
        loop {
            let seen = rows.len().min((os::screen_size().1).saturating_sub(10 + lines.len())).max(1);
            top = top.clamp((sel + 1).saturating_sub(seen), sel);
            let wide = widths.iter().map(|w| w + 2).sum::<usize>() + MARGIN;
            let mut p = lock(&self.view).page(hint, title, BOX, wide, seen + lines.len() + 6);
            p.lines(DIM, lines);
            let first = lines.len() + 1;
            p.text(first, &(BLUE.to_owned() + BOLD), &row(cols.iter().map(|(n, _)| *n).collect()));
            for (i, r) in rows.iter().enumerate().skip(top).take(seen) {
                p.text(first + 1 + i - top, if i == sel { PICKED } else { "" }, &row(r.iter().map(|c| &**c).collect()));
            }
            if rows.len() > seen {
                p.text(first + 1 + seen, DIM, &format!(" {}–{} von {}", top + 1, top + seen, rows.len()));
            }
            p.show();
            sel = match self.key(c, REFRESH) {
                Some(Key::Up) => sel.saturating_sub(1),
                Some(Key::Down) => sel + 1,
                Some(Key::PageUp) => sel.saturating_sub(seen),
                Some(Key::PageDown) => sel + seen,
                Some(Key::Home) => 0,
                Some(Key::End) => rows.len(),
                Some(Key::Char(' ')) if hint == TICK => {
                    tick(&mut rows[sel]);
                    sel
                }
                Some(Key::Enter) => return Some(sel),
                Some(Key::Esc) => return None,
                _ => sel,
            }
            .min(rows.len() - 1);
        }
    }

    fn field(&self, c: &Console, title: &str, lines: &[String], label: &str, value: &str, kind: Kind) -> Option<String> {
        let (style, hint) = match kind {
            Kind::Warning => (RED, "Enter bestätigen · Esc abbrechen"),
            _ => (BOX, "Enter OK · Esc zurück"),
        };
        let mut v: Vec<char> = value.chars().collect();
        let lines = &wrap(lines, room());
        loop {
            let widest = lines.iter().map(|l| width(l) + 6).max().unwrap_or(0);
            let mut p = lock(&self.view).page(hint, title, style, widest.max(70), lines.len() + 7);
            p.lines(if kind == Kind::Warning { "" } else { DIM }, lines);
            p.text(lines.len() + 1, BOLD, label);
            let shown: String = if kind == Kind::Hidden { "*".repeat(v.len()) } else { v.iter().collect() };
            let cut = v.len().saturating_sub(p.width - 3);
            p.text(lines.len() + 3, FIELD, &format!(" {}█", shown.chars().skip(cut).collect::<String>()));
            p.show();
            match self.key(c, REFRESH) {
                Some(Key::Enter) => return Some(v.iter().collect::<String>().trim().into()),
                Some(Key::Esc) => return None,
                Some(Key::Back) => _ = v.pop(),
                Some(Key::Char(k)) if k != '\t' => v.push(k),
                _ => {}
            }
        }
    }

    pub fn input(&self, title: &str, lines: &[String], label: &str, value: &str) -> Option<String> {
        if let Some(c) = &self.console {
            return self.field(c, title, lines, label, value, Kind::Text);
        }
        header(title, lines);
        let old = if value.is_empty() { String::new() } else { format!(" [{value}]") };
        let v = self.ask(&format!("{label}{old}"), false);
        Some(if v.is_empty() { value.into() } else { v }).filter(|v| !v.is_empty())
    }

    pub fn password(&self, title: &str, label: &str) -> Option<String> {
        match &self.console {
            Some(c) => self.field(c, title, &[], label, "", Kind::Hidden),
            // Ohne Konsole gibt es kein Esc, dort heißt leer zurück
            None => Some(self.ask(label, true)).filter(|v| !v.is_empty()),
        }
    }

    /// Warnung, die man mit JA bestätigen muss.
    pub fn confirm(&self, title: &str, lines: &[String]) -> bool {
        const LABEL: &str = "Zum Fortfahren JA eingeben:";
        let v = if let Some(c) = &self.console {
            self.field(c, title, lines, LABEL, "", Kind::Warning)
        } else {
            header(title, lines);
            Some(self.ask(LABEL, false))
        };
        v.is_some_and(|v| v == "JA")
    }

    /// Zeigt einen Text bis zu einem Tastendruck oder höchstens so lange wie
    /// angegeben.
    pub fn message(&self, title: &str, lines: &[String], bad: bool, limit: Option<Duration>) {
        let Some(c) = &self.console else {
            header(title, lines);
            return sleep(limit.unwrap_or_default());
        };
        let end = limit.map(|l| Instant::now() + l);
        let lines = &wrap(lines, room());
        loop {
            let widest = lines.iter().map(|l| width(l) + 6).max().unwrap_or(0);
            let mut p = lock(&self.view).page("beliebige Taste", title, if bad { RED } else { BOX }, widest.max(60), lines.len() + 4);
            p.y += 1;
            p.lines("", lines);
            p.show();
            let left = end.map_or(REFRESH, |e| e.saturating_duration_since(Instant::now()));
            if left.is_zero() || self.key(c, left.min(REFRESH)).is_some() {
                return;
            }
        }
    }

    pub fn progress(&self, title: &str) -> Progress<'_> {
        if self.console.is_none() {
            println!("\n== {title} ==");
        }
        lock(&self.view).work = Some(Work { title: title.into(), hint: "", percent: 0.0, lines: vec![] });
        Progress(self)
    }
}

#[derive(PartialEq, Clone, Copy)]
enum Kind {
    Text,
    Hidden,
    Warning,
}

fn tick(row: &mut [String]) {
    match &*row[0] {
        ON => row[0] = OFF.into(),
        OFF => row[0] = ON.into(),
        _ => {}
    }
}

fn header(title: &str, lines: &[String]) {
    println!("\n== {title} ==");
    lines.iter().for_each(|l| println!("  {}", plain(l)));
}

/// Setzt eine Taste aus den Bytes der Konsole zusammen.
fn read_key(bytes: &Receiver<u8>, wait: Duration) -> Option<Key> {
    let soon = || bytes.recv_timeout(Duration::from_millis(50)).ok();
    let b = match bytes.recv_timeout(wait) {
        Ok(b) => b,
        Err(RecvTimeoutError::Timeout) => return None,
        Err(RecvTimeoutError::Disconnected) => {
            sleep(wait);
            return None;
        }
    };
    Some(match b {
        0x1b => match soon() {
            Some(b'[' | b'O') => match soon() {
                Some(b'A') => Key::Up,
                Some(b'B') => Key::Down,
                Some(b'H') => Key::Home,
                Some(b'F') => Key::End,
                Some(n @ b'0'..=b'9') => {
                    // `ESC [ 5 ~`, auch mehrstellig wie bei F5
                    let mut code = u32::from(n - b'0');
                    while let Some(d @ b'0'..=b'9') = soon() {
                        code = (code * 10 + u32::from(d - b'0')).min(999);
                    }
                    match code {
                        1 | 7 => Key::Home,
                        4 | 8 => Key::End,
                        5 => Key::PageUp,
                        6 => Key::PageDown,
                        _ => Key::Other,
                    }
                }
                _ => Key::Other,
            },
            _ => Key::Esc,
        },
        b'\r' | b'\n' => Key::Enter,
        0x08 | 0x7f => Key::Back,
        b'\t' => Key::Char('\t'),
        0..32 => Key::Other,
        32..0x80 => Key::Char(b.into()),
        _ => {
            let mut c = vec![b];
            while std::str::from_utf8(&c).is_err() && c.len() < 4 {
                let Some(b) = soon() else { break };
                c.push(b);
            }
            std::str::from_utf8(&c).ok().and_then(|s| s.chars().next()).map_or(Key::Other, Key::Char)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        let (tx, rx) = crossbeam_channel::unbounded();
        "a\x1b[A\x1b[15~\x1b[6~ä\r\x7f\x1b".bytes().for_each(|b| tx.send(b).unwrap());
        let mut next = || read_key(&rx, Duration::from_millis(10));
        let all: Vec<_> = std::iter::from_fn(&mut next).collect();
        assert_eq!(all, [Key::Char('a'), Key::Up, Key::Other, Key::PageDown, Key::Char('ä'), Key::Enter, Key::Back, Key::Esc]);
    }

    #[test]
    fn ticks() {
        let after = |t: &str| {
            let mut r = [t.to_owned()];
            tick(&mut r);
            r[0].clone()
        };
        assert_eq!((&*after(ON), &*after(OFF), &*after("immer")), (OFF, ON, "immer"));
    }

    #[test]
    fn widths() {
        assert_eq!(fit("Größe", 7), "Größe  ");
        assert_eq!(fit("Seriennummer", 6), "Serie~");
        assert_eq!(fit(&format!("{GREEN}gut{WHITE}"), 2), format!("{GREEN}g~{WHITE}"));
        assert_eq!(width(&format!("{GREEN}gut{WHITE}")), 3);
        let t = ["Hinweis: eins zwei drei".to_owned(), "kurz".into(), "ein sehr langes Wort".into()];
        assert_eq!(wrap(&["eins\nzwei".into()], 14), ["eins", "zwei"]);
        assert_eq!(wrap(&t, 14), ["Hinweis: eins ", "         zwei ", "         drei", "kurz", "ein sehr ", "langes Wort"]);
        let rows = [vec!["pc".to_owned(), "x".repeat(28), "23.12.2026 07:58".into()]];
        assert_eq!(narrow(vec![20, 40, 16], &rows, 200), [20, 40, 16]);
        let n = narrow(vec![20, 40, 16], &rows, 80);
        assert!(n[1] >= 28 && n[2] == 16 && n.iter().sum::<usize>() == 80 - 4 - MARGIN - 6, "{n:?}");
    }
}
