//! Überträgt Blöcke, die das Ziel noch nicht hat.
//!
//! Ein Thread fragt für viele Blöcke auf einmal, welche fehlen, acht
//! verdichten sie und schicken sie gebündelt.

use crate::client::{Store, status};
use anyhow::{Context, Result, bail};
use bastion_core::model::Id;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{Scope, sleep};
use std::time::{Duration, Instant};

const WORKERS: usize = 8;
/// So viele Blöcke stehen in einer Frage an den Server. Sie liegen bis zur
/// Antwort im Speicher.
const BATCH: usize = 256;
const BATCH_BYTES: usize = 32 << 20;
/// Unverdichtete Größe eines Bündels. Ist die Bandbreite begrenzt, sind sie
/// kleiner, damit die Leitung zwischendurch frei wird.
const BUNDLE: usize = 4 << 20;
const SMALL_BUNDLE: usize = 1 << 20;

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Was alle Teile eines Auftrags beachten: abbrechen, pausieren, bremsen.
#[derive(Clone, Default)]
pub struct Cancel(Arc<Control>);

struct Control {
    cancel: AtomicBool,
    paused: AtomicBool,
    /// KiB/s aus dem Plan, 0: ohne Grenze.
    planned: AtomicI64,
    /// Während des Auftrags geändert, -1: es gilt der Plan.
    changed: AtomicI64,
    /// Zeitpunkt, ab dem die Bandbreite wieder frei ist.
    next: Mutex<Instant>,
}

impl Default for Control {
    fn default() -> Self {
        let (cancel, paused) = (AtomicBool::default(), AtomicBool::default());
        Self { cancel, paused, planned: AtomicI64::new(0), changed: AtomicI64::new(-1), next: Mutex::new(Instant::now()) }
    }
}

impl Cancel {
    pub fn set(&self) {
        self.0.cancel.store(true, Relaxed);
    }

    pub fn is_set(&self) -> bool {
        self.0.cancel.load(Relaxed)
    }

    /// Liefert, ob sich etwas geändert hat.
    pub fn pause(&self, on: bool) -> bool {
        self.0.paused.swap(on, Relaxed) != on
    }

    pub fn is_paused(&self) -> bool {
        self.0.paused.load(Relaxed)
    }

    pub fn plan_limit(&self, kbps: i64) {
        self.0.planned.store(kbps.max(0), Relaxed);
    }

    /// `None`: Es gilt wieder der Plan.
    pub fn limit(&self, kbps: Option<i64>) {
        let new = kbps.unwrap_or(-1);
        if self.0.changed.swap(new, Relaxed) != new {
            *lock(&self.0.next) = Instant::now();
        }
    }

    fn kbps(&self) -> i64 {
        let changed = self.0.changed.load(Relaxed);
        if changed < 0 { self.0.planned.load(Relaxed) } else { changed }
    }

    /// Vor jeder Übertragung von `n` Bytes: wartet, solange der Auftrag
    /// pausiert ist und bis die Bandbreite reicht.
    pub fn pass(&self, n: usize) -> Result<()> {
        const STEP: Duration = Duration::from_millis(100);
        while self.is_paused() {
            self.sleep(STEP)?;
        }
        let kbps = self.kbps();
        if kbps == 0 || n == 0 {
            return self.check();
        }
        let at = {
            let mut next = lock(&self.0.next);
            let at = (*next).max(Instant::now());
            *next = at + Duration::from_secs_f64(n as f64 / (kbps as f64 * 1024.0));
            at
        };
        // Eine neue Grenze gilt sofort, auch für den, der schon wartet
        while Instant::now() < at && self.kbps() == kbps {
            self.sleep(STEP.min(at - Instant::now().min(at)))?;
        }
        self.check()
    }

    pub fn check(&self) -> Result<()> {
        if self.is_set() { bail!("abgebrochen") } else { Ok(()) }
    }

    /// Wartet, aber nicht über einen Abbruch hinaus.
    pub fn sleep(&self, d: Duration) -> Result<()> {
        let end = Instant::now() + d;
        while Instant::now() < end {
            self.check()?;
            sleep(Duration::from_millis(100).min(end - Instant::now().min(end)));
        }
        self.check()
    }
}

type Item = (Id, Vec<u8>);

struct Shared {
    store: Arc<dyn Store>,
    cancel: Cancel,
    known: Mutex<HashSet<Id>>,
    error: Mutex<Option<anyhow::Error>>,
    failed: AtomicBool,
    new_bytes: AtomicI64,
}

impl Shared {
    fn fail(&self, e: anyhow::Error) {
        lock(&self.error).get_or_insert(e);
        self.failed.store(true, Relaxed);
    }

    fn stopped(&self) -> bool {
        self.failed.load(Relaxed) || self.cancel.is_set()
    }

    /// Wiederholt, was am Netz oder am Server liegen kann. Ein voller
    /// Speicher (507) und abgelehnte Anfragen beenden die Sicherung sofort.
    fn retry<T>(&self, mut f: impl FnMut() -> Result<T>) -> Result<T> {
        for n in 1.. {
            match f() {
                Err(e) => match status(&e) {
                    Some(507) => return Err(e),
                    Some(s) if s < 500 && s != 429 => return Err(e),
                    _ if n == 5 => return Err(e),
                    _ => self.cancel.sleep(Duration::from_secs(2 * n))?,
                },
                r => return r,
            }
        }
        unreachable!()
    }

    fn send(&self, z: &mut zstd::bulk::Compressor, bundle: Vec<Item>) -> Result<()> {
        let blocks = bundle.into_iter().map(|(id, b)| Ok((id, z.compress(&b)?))).collect::<Result<Vec<_>>>()?;
        let n = blocks.iter().map(|b| b.1.len()).sum();
        self.cancel.pass(n)?;
        self.retry(|| self.store.put_all(&blocks))?;
        self.new_bytes.fetch_add(n as i64, Relaxed);
        Ok(())
    }

    fn flush(&self, batch: &mut Vec<Item>, to: &Sender<Vec<Item>>) {
        let batch = std::mem::take(batch);
        if batch.is_empty() || self.stopped() {
            return;
        }
        let ids: Vec<_> = batch.iter().map(|i| i.0).collect();
        match self.retry(|| self.store.missing(&ids)) {
            Ok(m) => {
                let m: HashSet<_> = m.into_iter().collect();
                let most = if self.cancel.kbps() == 0 { BUNDLE } else { SMALL_BUNDLE };
                let new = batch.into_iter().filter(|i| m.contains(&i.0));
                bundles(new, most).into_iter().for_each(|b| _ = to.send(b));
            }
            Err(e) => self.fail(e),
        }
    }

    fn ask(&self, pending: &Receiver<Item>, to: &Sender<Vec<Item>>) {
        let (mut batch, mut bytes, mut since) = (vec![], 0, Instant::now());
        const WAIT: Duration = Duration::from_millis(200);
        loop {
            let left = if batch.is_empty() { Duration::from_secs(3600) } else { WAIT.saturating_sub(since.elapsed()) };
            match pending.recv_timeout(left) {
                Ok(i) => {
                    if batch.is_empty() {
                        since = Instant::now();
                    }
                    bytes += i.1.len();
                    batch.push(i);
                    if batch.len() < BATCH && bytes < BATCH_BYTES {
                        continue;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return self.flush(&mut batch, to),
            }
            self.flush(&mut batch, to);
            bytes = 0;
        }
    }
}

/// Fasst Blöcke zu Bündeln zusammen. Ein größerer Block bleibt allein.
fn bundles(all: impl Iterator<Item = Item>, most: usize) -> Vec<Vec<Item>> {
    let (mut out, mut size) = (vec![], usize::MAX);
    for i in all {
        size = size.saturating_add(i.1.len());
        if size > most {
            size = i.1.len();
            out.push(vec![]);
        }
        out.last_mut().expect("gerade angelegt").push(i);
    }
    out
}

pub struct Uploader {
    shared: Arc<Shared>,
    pending: Sender<Item>,
    done: Receiver<()>,
}

impl Uploader {
    /// `kbps` 0: ohne Grenze.
    pub fn start<'s>(scope: &'s Scope<'s, '_>, store: Arc<dyn Store>, cancel: &Cancel, kbps: i64) -> Self {
        cancel.plan_limit(kbps);
        let shared = Arc::new(Shared {
            store,
            cancel: cancel.clone(),
            known: Mutex::default(),
            error: Mutex::default(),
            failed: AtomicBool::new(false),
            new_bytes: AtomicI64::new(0),
        });
        let (pending, asked) = bounded(16);
        let (to, work) = bounded::<Vec<Item>>(2);
        let (alive, done) = bounded::<()>(0);
        let s = shared.clone();
        scope.spawn(move || s.ask(&asked, &to));
        for _ in 0..WORKERS {
            let (s, work, alive) = (shared.clone(), work.clone(), alive.clone());
            scope.spawn(move || {
                let _alive = alive;
                let mut z = match zstd::bulk::Compressor::new(3) {
                    Ok(z) => z,
                    Err(e) => return s.fail(e.into()),
                };
                for bundle in work {
                    // nach einem Fehler nur noch leeren, damit niemand wartet
                    if !s.stopped() {
                        s.send(&mut z, bundle).unwrap_or_else(|e| s.fail(e));
                    }
                }
            });
        }
        Self { shared, pending, done }
    }

    /// Diese Blöcke hat das Ziel schon.
    pub fn mark_known(&self, ids: &[Id]) {
        lock(&self.shared.known).extend(ids);
    }

    pub fn failed(&self) -> bool {
        self.shared.stopped()
    }

    pub fn add(&self, b: &[u8]) -> Result<Id> {
        let id = Id::of(b);
        if self.failed() {
            bail!("abgebrochen");
        }
        self.shared.cancel.pass(0)?; // auch Bekanntes nicht weiter lesen
        if lock(&self.shared.known).insert(id) {
            self.pending.send((id, b.to_vec())).ok().context("abgebrochen")?;
        }
        Ok(id)
    }

    /// Wartet, bis alles übertragen ist, und liefert die Bytes.
    pub fn finish(self) -> Result<i64> {
        drop(self.pending);
        let _ = self.done.recv(); // endet, wenn der letzte Arbeiter fertig ist
        if let Some(e) = lock(&self.shared.error).take() {
            return Err(e);
        }
        self.shared.cancel.check()?;
        Ok(self.shared.new_bytes.load(Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread::spawn;

    #[test]
    fn bundled() {
        let sizes = |all: &[usize]| {
            let all = all.iter().map(|n| (Id([0; 32]), vec![0; *n]));
            bundles(all, 10).iter().map(|b| b.iter().map(|i| i.1.len()).collect()).collect::<Vec<Vec<_>>>()
        };
        assert_eq!(sizes(&[4, 6, 1, 30, 0, 10, 2]), [vec![4, 6], vec![1], vec![30], vec![0, 10], vec![2]]);
        assert!(sizes(&[]).is_empty());
    }

    #[test]
    fn pause_and_limit() {
        let c = Cancel::default();
        let took = |c: &Cancel, n| {
            let t = Instant::now();
            c.pass(n).unwrap();
            t.elapsed().as_millis()
        };
        assert!(took(&c, 1 << 30) < 50);
        c.plan_limit(1024);
        c.pass(512 << 10).unwrap();
        assert!((400..700).contains(&took(&c, 0x7fff_ffff)), "Grenze aus dem Plan");
        // Wer schon lange wartet, erfährt sofort von der neuen Grenze
        let (a, b) = (
            c.clone(),
            spawn({
                let c = c.clone();
                move || took(&c, 1)
            }),
        );
        sleep(Duration::from_millis(150));
        a.limit(Some(0));
        assert!((100..500).contains(&b.join().unwrap()));
        assert!(c.pause(true) && !c.pause(true));
        let b = spawn({
            let c = c.clone();
            move || took(&c, 0)
        });
        sleep(Duration::from_millis(300));
        a.pause(false);
        assert!((250..600).contains(&b.join().unwrap()));
        c.pause(true);
        c.set();
        assert!(c.pass(0).is_err(), "Abbruch geht auch in der Pause");
    }
}
