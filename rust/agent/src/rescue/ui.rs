//! Bedienung des Rettungssystems: Menüs auf dem ganzen Bildschirm oder, wenn
//! es keine Konsole gibt, einfache Zeilen.
//!
//! Die Schrift von WinPE kennt nur die Zeichen der Codepage 437.

use super::os::{self, Console};
use crate::client::clean_fingerprint;
use crate::upload::lock;
use crate::{VERSION, clock};
use anyhow::Result;
use crossbeam_channel::{Receiver, RecvTimeoutError};
use serde::Deserialize;
use std::collections::HashMap;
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
/// Die Konsole von Linux kennt nur 8 Hintergrundfarben, Grau wird dort schwarz.
const MARKED: &str = "\x1b[48;5;44m\x1b[38;5;16m";
const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[38;5;249m";
const BLUE: &str = "\x1b[38;5;117m";
const GREEN: &str = "\x1b[38;5;120m";
const PINK: &str = "\x1b[38;5;210m";
const YELLOW: &str = "\x1b[38;5;221m";
const WHITE: &str = "\x1b[38;5;255m";

const PICK: &str = "↑↓ wählen · Enter OK · Esc zurück";
const FIND: &str = "Tippen sucht · ↑↓ wählen · Enter OK · Esc zurück";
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
    Left,
    Right,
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
    let used: Vec<_> = (0..widths.len()).map(|i| rows.iter().filter_map(|r| r.get(i)).map(|c| width(c)).max().unwrap_or(0)).collect();
    while widths.iter().map(|w| w + 2).sum::<usize>() + MARGIN > screen.saturating_sub(4) {
        let free = |i: usize| widths[i].saturating_sub(used[i]);
        let Some(i) = (0..widths.len()).filter(|i| widths[*i] > 6).max_by_key(|i| (free(*i), widths[*i])) else { break };
        widths[i] -= 1;
    }
    widths
}

fn at(x: usize, y: usize) -> String {
    format!("\x1b[{};{}H", y + 1, x + 1)
}

struct Table<'a> {
    cols: &'a [(&'a str, usize)],
    widths: Vec<usize>,
    rows: &'a [Vec<String>],
}

/// Suchtext und Auswahl in einer Tabelle.
#[derive(Default)]
struct Cursor {
    find: String,
    /// Platz in den gefundenen Zeilen.
    sel: usize,
    top: usize,
}

impl Cursor {
    /// Zeilen, in denen jedes Wort des Suchtextes vorkommt.
    fn hits(&self, rows: &[Vec<String>]) -> Vec<usize> {
        let find = self.find.to_lowercase();
        let fits = |r: &[String]| {
            let line = r.join(" ").to_lowercase();
            find.split_whitespace().all(|w| line.contains(w))
        };
        (0..rows.len()).filter(|i| find.is_empty() || fits(&rows[*i])).collect()
    }

    fn picked(&self, rows: &[Vec<String>]) -> Option<usize> {
        self.hits(rows).get(self.sel).copied()
    }

    /// Hält die Auswahl im sichtbaren Teil.
    fn scroll(&mut self, count: usize, seen: usize) {
        self.sel = self.sel.min(count.saturating_sub(1));
        self.top = self.top.clamp((self.sel + 1).saturating_sub(seen), self.sel).min(count.saturating_sub(seen));
    }

    fn step(&mut self, k: &Key, seen: usize) {
        self.sel = match k {
            Key::Up => self.sel.saturating_sub(1),
            Key::Down => self.sel + 1,
            Key::PageUp => self.sel.saturating_sub(seen),
            Key::PageDown => self.sel + seen,
            Key::Home => 0,
            Key::End => usize::MAX - seen,
            _ => self.sel,
        };
    }

    /// Ändert den Suchtext. Esc leert ihn. `false`: Die Taste gehört nicht dazu.
    fn search(&mut self, k: &Key) -> bool {
        match k {
            Key::Char(c) if *c != '\t' => self.find.push(*c),
            Key::Back => _ = self.find.pop(),
            Key::Esc if !self.find.is_empty() => self.find.clear(),
            _ => return false,
        }
        (self.sel, self.top) = (0, 0);
        true
    }

    fn line(&self, active: bool) -> String {
        format!(" Suche: {}{}", self.find, if active { "█" } else { "" })
    }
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
        self.part((0, self.width), row, style, t);
    }

    /// Schreibt nur in die Spalten ab `x` mit der Breite `w`.
    fn part(&mut self, (x, w): (usize, usize), row: usize, style: &str, t: &str) {
        if row < self.height {
            let _ = write!(self.out, "{}{}{style}{}{RESET}", at(self.x + x, self.y + row), self.style, fit(t, w));
        }
    }

    /// Tabelle ab der Zeile `first` mit `seen` Einträgen.
    fn list(&mut self, area: (usize, usize), first: usize, seen: usize, t: &Table, c: &Cursor, active: bool) {
        let row = |cells: Vec<&str>| cells.iter().zip(&t.widths).fold(" ".to_owned(), |s, (t, w)| s + &fit(t, *w) + "  ");
        self.part(area, first, &(BLUE.to_owned() + BOLD), &row(t.cols.iter().map(|(n, _)| *n).collect()));
        let hits = c.hits(t.rows);
        for (i, r) in hits.iter().enumerate().skip(c.top).take(seen) {
            let style = match i == c.sel {
                true if active => PICKED,
                true => MARKED,
                false => "",
            };
            self.part(area, first + 1 + i - c.top, style, &row(t.rows[*r].iter().map(|c| &**c).collect()));
        }
        let end = match hits.len() {
            0 if !c.find.is_empty() => " Nichts gefunden".into(),
            n if n > seen => format!(" {}–{} von {n}", c.top + 1, (c.top + seen).min(n)),
            _ => return,
        };
        self.part(area, first + 1 + seen, DIM, &end);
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
        let wide = widths.iter().map(|w| w + 2).sum::<usize>() + MARGIN;
        let lines = &wrap(lines, wide.saturating_sub(4).min(room()));
        // Kurze Listen überblickt man auch ohne Suche
        let search = hint == PICK && rows.len() > 8;
        let hint = if search { FIND } else { hint };
        let mut cur = Cursor::default();
        loop {
            let first = lines.len() + 1 + usize::from(search) * 2;
            let seen = rows.len().min((os::screen_size().1).saturating_sub(9 + first)).max(1);
            cur.scroll(cur.hits(rows).len(), seen);
            let mut p = lock(&self.view).page(hint, title, BOX, wide, seen + first + 5);
            p.lines(DIM, lines);
            if search {
                p.text(first - 2, "", &cur.line(true));
            }
            p.list((0, p.width), first, seen, &Table { cols, widths: widths.clone(), rows }, &cur, true);
            p.show();
            match self.key(c, REFRESH) {
                Some(Key::Char(' ')) if hint == TICK => tick(&mut rows[cur.sel]),
                Some(k) if search && cur.search(&k) => {}
                Some(Key::Enter) => {
                    if let Some(i) = cur.picked(rows) {
                        return Some(i);
                    }
                }
                Some(Key::Esc) => return None,
                Some(k) => cur.step(&k, seen),
                None => {}
            }
        }
    }

    /// Zwei Tabellen nebeneinander: `load` liefert zu einer Zeile links die
    /// Zeilen rechts. Auf schmalen Konsolen ist nur eine davon zu sehen.
    pub fn explore(
        &self,
        title: &str,
        left: &Side,
        rows: &[Vec<String>],
        right: &Side,
        mut load: impl FnMut(usize) -> Result<Vec<Vec<String>>>,
    ) -> Option<(usize, usize)> {
        let Some(c) = &self.console else {
            loop {
                let i = self.choose(left.title, &[], left.cols, rows)?;
                match load(i) {
                    Ok(r) if r.is_empty() => println!("  {}", right.empty),
                    Ok(r) => {
                        if let Some(j) = self.choose(right.title, &[], right.cols, &r) {
                            return Some((i, j));
                        }
                    }
                    Err(e) => println!("  {e:#}"),
                }
            }
        };
        let mut loaded: HashMap<usize, Result<Vec<Vec<String>>, String>> = HashMap::new();
        let (mut a, mut b, mut inside) = (Cursor::default(), Cursor::default(), false);
        let total = |s: &Side| s.cols.iter().map(|(_, w)| w + 2).sum::<usize>() + 1;
        loop {
            let (w, h) = os::screen_size();
            let both = w >= 120;
            let wide = if both { total(left) + 3 + total(right) } else { total(left).max(total(right)) };
            let mut p = lock(&self.view).page(FIND, title, BOX, wide + 4, h - 4);
            let split = if both { p.width * total(left) / wide } else { p.width };
            let areas = if both { [(0, split), (split + 3, p.width - split - 3)] } else { [(0, split); 2] };
            let seen = p.height.saturating_sub(5).max(1);
            a.scroll(a.hits(rows).len(), seen);
            let at = a.picked(rows);
            if both || !inside {
                p.part(areas[0], 0, BOLD, &format!(" {}", left.title));
                p.part(areas[0], 1, if inside { DIM } else { "" }, &a.line(!inside));
                p.list(areas[0], 3, seen, &left.table(areas[0].1, rows), &a, !inside);
            }
            if both {
                (0..p.height).for_each(|y| p.part((split + 1, 1), y, BLUE, "│"));
            }
            let found = at.and_then(|i| loaded.get(&i));
            if let Some(i) = at.filter(|_| both || inside) {
                p.part(areas[1], 0, BOLD, &format!(" {} {}", right.title, rows[i][0]));
                match found {
                    None => p.part(areas[1], 3, DIM, " wird geladen"),
                    Some(Err(e)) => {
                        for (y, l) in wrap(std::slice::from_ref(e), areas[1].1 - 2).iter().enumerate() {
                            p.part(areas[1], 3 + y, PINK, &format!(" {l}"));
                        }
                    }
                    Some(Ok(r)) if r.is_empty() => p.part(areas[1], 3, DIM, &format!(" {}", right.empty)),
                    Some(Ok(r)) => {
                        b.scroll(b.hits(r).len(), seen);
                        p.part(areas[1], 1, if inside { "" } else { DIM }, &b.line(inside));
                        p.list(areas[1], 3, seen, &right.table(areas[1].1, r), &b, inside);
                    }
                }
            }
            p.show();
            // Erst laden, wenn die Auswahl kurz stehen bleibt
            let missing = at.filter(|i| !loaded.contains_key(i));
            let k = self.key(c, if missing.is_some() { Duration::from_millis(200) } else { REFRESH });
            let mut fetch = |all: &mut HashMap<_, _>, i| _ = all.insert(i, load(i).map_err(|e| format!("{e:#}")));
            if inside {
                let picked = at.zip(loaded.get(&at.unwrap_or(0)).and_then(|r| b.picked(r.as_ref().ok()?)));
                match k {
                    Some(k) if b.search(&k) => {}
                    Some(Key::Enter) if picked.is_some() => return picked,
                    Some(Key::Esc | Key::Left | Key::Char('\t')) => inside = false,
                    Some(k) => b.step(&k, seen),
                    None => {}
                }
                continue;
            }
            match (k, at) {
                (None, _) => missing.into_iter().for_each(|i| fetch(&mut loaded, i)),
                (Some(Key::Enter | Key::Right | Key::Char('\t')), Some(i)) => {
                    if !matches!(loaded.get(&i), Some(Ok(_))) {
                        fetch(&mut loaded, i);
                    }
                    inside = loaded[&i].as_ref().is_ok_and(|r| !r.is_empty());
                }
                (Some(k), _) => {
                    if !a.search(&k) {
                        if k == Key::Esc {
                            return None;
                        }
                        a.step(&k, seen);
                    }
                    b = Cursor::default();
                }
            }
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
            let caps = os::caps_lock();
            if caps {
                p.text(lines.len() + 4, YELLOW, "Feststelltaste ist an");
            }
            p.show();
            let end = Instant::now() + REFRESH;
            let key = loop {
                match self.key(c, Duration::from_millis(100)) {
                    None if os::caps_lock() == caps && Instant::now() < end => {}
                    k => break k,
                }
            };
            match key {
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

/// Eine Seite von `explore`.
pub struct Side<'a> {
    pub title: &'a str,
    pub cols: &'a [(&'a str, usize)],
    /// Steht da, wenn es keine Zeilen gibt.
    pub empty: &'a str,
}

impl Side<'_> {
    fn table<'a>(&'a self, width: usize, rows: &'a [Vec<String>]) -> Table<'a> {
        let widths = self.cols.iter().map(|(_, w)| *w).collect();
        // `narrow` zieht 4 Zeichen für den Rand des Bildschirms ab
        Table { cols: self.cols, widths: narrow(widths, rows, width + 3 + MARGIN), rows }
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
                Some(b'C') => Key::Right,
                Some(b'D') => Key::Left,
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
    fn search() {
        let rows = ["PC-01 Windows", "Büro Linux", "pc-02 Linux"].map(|r| vec![r.to_owned()]);
        let mut c = Cursor { sel: 2, ..Cursor::default() };
        assert_eq!(c.picked(&rows), Some(2));
        "PC lin".chars().for_each(|k| assert!(c.search(&Key::Char(k))));
        assert_eq!((c.hits(&rows), c.picked(&rows)), (vec![2], Some(2)));
        assert!(c.search(&Key::Esc) && c.find.is_empty() && !c.search(&Key::Esc));
        "BÜRO".chars().for_each(|k| assert!(c.search(&Key::Char(k))));
        assert_eq!(c.hits(&rows), [1]);
        c.step(&Key::End, 10);
        c.scroll(100, 10);
        assert_eq!((c.sel, c.top), (99, 90));
        c.scroll(0, 10);
        assert_eq!((c.sel, c.top), (0, 0));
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
