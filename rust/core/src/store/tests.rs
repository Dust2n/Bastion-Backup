use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

const KEY: [u8; 32] = [7; 32];

/// Eigener Ordner je Test, wird am Ende gelöscht.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!("bastion-store-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir(&p).unwrap();
        Self(p)
    }

    fn open(&self, pack_size: u64) -> Store {
        Store { pack_size, ..Store::open(&self.0, &KEY).unwrap() }
    }

    fn count(&self, dir: &str, ext: &str) -> usize {
        let mut n = 0;
        files(&self.0.join(dir), &mut |e| {
            n += usize::from(e.path().to_str().unwrap().ends_with(ext));
            Ok(())
        })
        .unwrap();
        n
    }

    fn age(&self) {
        files(&self.0, &mut |e| Ok(OpenOptions::new().write(true).open(e.path())?.set_modified(SystemTime::now() - DAY)?)).unwrap();
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Inhalt, der sich nicht verdichten lässt.
fn chunk(i: usize) -> Vec<u8> {
    (0..10 + i % 20).flat_map(|n| Id::of(format!("{i} {n}").as_bytes()).0).collect()
}

fn put(s: &Store, r: std::ops::Range<usize>) -> Vec<Id> {
    r.map(|i| s.put(&chunk(i)).unwrap()).collect()
}

fn loose(s: &Store, data: &[u8]) -> Id {
    let id = Id::of(data);
    let nonce = random::<NONCE_LEN>().unwrap();
    let mut z = zstd::bulk::compress(data, 3).unwrap();
    s.key.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(id.0), &mut z).unwrap();
    write_durable(&s.loose_file(&id), &[&MAGIC[..], &nonce, &z].concat()).unwrap();
    s.write().loose = true;
    id
}

fn place(s: &Store, id: &Id) -> (PathBuf, Loc) {
    let st = s.read();
    let l = st.idx[id];
    (s.pack_file(&st.packs[l.pack as usize].id, "pack"), l)
}

fn damage(s: &Store, id: &Id) {
    let (p, l) = place(s, id);
    let f = OpenOptions::new().read(true).write(true).open(p).unwrap();
    let (mut b, at) = ([0], u64::from(l.off + l.len - 1));
    read_at(&f, &mut b, at).unwrap();
    write_at(&f, &[b[0] ^ 1], at).unwrap();
}

fn six_hours_ago() -> SystemTime {
    SystemTime::now() - DAY / 4
}

#[test]
fn many_chunks_in_few_packs() {
    let d = Dir::new();
    let s = d.open(64 << 10);
    let ids = put(&s, 0..500);
    assert_eq!(put(&s, 0..500), ids);
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(s.get(id).unwrap(), chunk(i)); // auch aus dem offenen Pack
    }
    s.seal().unwrap();
    let packs = d.count("packs", ".pack");
    assert!((2..=20).contains(&packs));
    assert_eq!((d.count("packs", ".idx"), d.count("chunks", "")), (packs, 0));
    let s = d.open(64 << 10);
    let mut seen = HashSet::new();
    s.walk(|c| {
        seen.insert(c.id);
        Ok(())
    })
    .unwrap();
    assert_eq!(seen.len(), 500);
    ids.iter().for_each(|id| s.verify(id).unwrap());
    let unknown = Id::of(b"gibt es nicht");
    assert!(!s.has(&unknown) && s.get(&unknown).unwrap_err().is::<Missing>());
}

#[test]
fn concurrent_writers() {
    let d = Dir::new();
    let s = d.open(32 << 10);
    std::thread::scope(|t| {
        for w in 0..8 {
            let s = &s;
            t.spawn(move || {
                for i in 0..200 {
                    // die Hälfte ist allen gemeinsam
                    let n = if i % 2 == 1 { (w + 1) * 1000 + i } else { i };
                    assert_eq!(s.get(&s.put(&chunk(n)).unwrap()).unwrap(), chunk(n));
                }
            });
        }
    });
    assert_eq!(s.stats().unwrap().0, 100 + 8 * 100);
}

#[test]
fn recovers_after_crash() {
    let d = Dir::new();
    let s = d.open(1 << 30);
    let ids = put(&s, 0..20);
    s.flush().unwrap();
    // ohne Abschluss: kein Verzeichnis, am Ende ein halber Block
    let (p, _) = place(&s, &ids[0]);
    let size = fs::metadata(&p).unwrap().len();
    let torn = Id::of(b"abgerissen");
    let mut f = OpenOptions::new().append(true).open(&p).unwrap();
    f.write_all(&[&torn.0[..], &[0xff, 0, 0, 0], b"BS"].concat()).unwrap();
    let s = d.open(1 << 30);
    ids.iter().for_each(|id| s.verify(id).unwrap());
    assert!(!s.has(&torn));
    assert_eq!((fs::metadata(&p).unwrap().len(), d.count("packs", ".idx")), (size, 1));

    // ein beschädigter Block kostet nur sich selbst
    damage(&s, &ids[5]);
    assert!(s.get(&ids[5]).is_err());
    for broken in [None, Some("BPI1 kaputt")] {
        let idx = p.with_extension("idx");
        match broken {
            None => fs::remove_file(idx).unwrap(),
            Some(t) => fs::write(idx, t).unwrap(),
        }
        let s = d.open(1 << 30);
        for (i, id) in ids.iter().enumerate() {
            assert_eq!(s.verify(id).is_ok(), i != 5);
            assert_eq!(s.has(id), i != 5);
        }
    }
}

#[test]
fn old_format_moves_into_packs() {
    let d = Dir::new();
    let s = d.open(16 << 10);
    let ids: Vec<_> = (0..120).map(|i| loose(&s, &chunk(i))).collect();
    let s = d.open(16 << 10);
    ids.iter().for_each(|id| s.verify(id).unwrap());
    s.put(&chunk(1)).unwrap();
    assert_eq!((d.count("packs", ".pack"), s.stats().unwrap().0), (0, 120));
    d.age();
    let live: HashSet<_> = ids.iter().copied().enumerate().filter(|(i, _)| i % 3 != 0).map(|(_, id)| id).collect();
    let r = s.compact(&live, six_hours_ago()).unwrap();
    assert!(r.migrated == 80 && r.chunks == 80 && r.freed > 0, "{r:?}");
    assert!(!has_entries(&d.0.join("chunks")));
    for s in [s, d.open(16 << 10)] {
        ids.iter().for_each(|id| assert_eq!(s.verify(id).is_ok(), live.contains(id)));
    }
    // Junges ohne Verweis bleibt, es kann zu einer laufenden Sicherung gehören
    let s = d.open(16 << 10);
    let young = loose(&s, b"gerade hochgeladen");
    s.compact(&live, six_hours_ago()).unwrap();
    s.verify(&young).unwrap();
}

#[test]
fn compact_rewrites_sparse_packs() {
    let d = Dir::new();
    let s = d.open(1 << 30);
    let pack = |r| {
        let ids = put(&s, r);
        s.seal().unwrap();
        ids
    };
    let (dead, sparse, full) = (pack(0..50), pack(100..150), pack(200..250));
    let live: HashSet<_> = sparse[..5].iter().chain(&full).copied().collect();
    let before = place(&s, &full[0]).0;
    d.age();
    let young = pack(300..320);
    let r = s.compact(&live, six_hours_ago()).unwrap();
    assert!(r.repacked == 5 && r.freed > 0 && r.chunks == 75, "{r:?}");
    assert_eq!(d.count("packs", ".pack"), 3);
    assert_eq!(place(&s, &full[0]).0, before);
    for s in [s, d.open(1 << 30)] {
        live.iter().chain(&young).for_each(|id| s.verify(id).unwrap());
        assert!(!dead.iter().chain(&sparse[5..]).any(|id| s.has(id)));
    }
}

#[test]
fn deleted_stays_deleted() {
    let d = Dir::new();
    let s = d.open(1 << 30);
    let ids = put(&s, 1..4);
    s.delete(&ids[0]).unwrap();
    s.seal().unwrap();
    s.quarantine(&ids[1]).unwrap();
    assert_eq!(d.count("quarantine", ""), 1);
    let s = d.open(1 << 30);
    assert_eq!(ids.iter().map(|id| s.has(id)).collect::<Vec<_>>(), [false, false, true]);
    assert_eq!(put(&s, 1..4), ids);
    ids.iter().for_each(|id| s.verify(id).unwrap());
}

#[test]
fn copy_between_stores() {
    let (a, b) = (Dir::new(), Dir::new());
    let (from, to) = (a.open(1 << 30), b.open(1 << 30));
    for id in [loose(&from, &chunk(1)), from.put(&chunk(2)).unwrap()] {
        assert!(from.copy_to(&to, &id).unwrap() > 0);
        assert_eq!(from.copy_to(&to, &id).unwrap(), 0);
        to.verify(&id).unwrap();
    }
    let c = Dir::new();
    let other = Store::open(&c.0, &[8; 32]).unwrap();
    let id = Id::of(&chunk(1));
    from.copy_to(&other, &id).unwrap();
    assert!(other.verify(&id).is_err());
}

#[test]
fn rejects_wrong_content() {
    let d = Dir::new();
    let s = d.open(1 << 30);
    assert!(s.put_compressed(Id::of(b"a"), &zstd::bulk::compress(b"b", 3).unwrap()).is_err());
    assert!(s.put_compressed(Id::of(b"a"), b"kein zstd").is_err());
    assert_eq!(s.stats().unwrap(), (0, 0));
}

#[test]
fn cache_is_used_once() {
    let d = Dir::new();
    let s = d.open(4096);
    let ids = put(&s, 0..40);
    s.delete(&ids[3]).unwrap();
    s.seal().unwrap();
    let want = d.open(4096).stats().unwrap();
    s.save_cache().unwrap();
    // die einzelnen Verzeichnisse werden mit der Datei nicht gebraucht
    let idx: Vec<_> = s.read().packs.iter().map(|p| s.pack_file(&p.id, "idx")).collect();
    let saved: Vec<_> = idx.iter().map(|p| fs::read(p).unwrap()).collect();
    idx.iter().for_each(|p| fs::remove_file(p).unwrap());
    let c = d.open(4096);
    assert!(!c.cache_file().exists() && d.count("packs", ".idx") == 0);
    assert_eq!(c.stats().unwrap(), want);
    assert!(!c.has(&ids[3]));
    c.verify(&ids[4]).unwrap();
    idx.iter().zip(saved).for_each(|(p, b)| fs::write(p, b).unwrap());
    fs::write(c.cache_file(), "BIC1kaputt-----").unwrap();
    assert_eq!(d.open(4096).stats().unwrap(), want);
}

#[test]
fn foreign_store() {
    let other = [8; 32];
    let d = Dir::new();
    assert!(!Store::foreign(&d.0, &KEY).unwrap(), "leerer Ordner");
    let s = d.open(1 << 20);
    let ids = put(&s, 0..5);
    drop(s);
    assert!(!Store::foreign(&d.0, &KEY).unwrap());
    assert!(Store::foreign(&d.0, &other).unwrap(), "Pack ohne Verzeichnis");
    // Die Frage hat das Pack nicht angefasst
    let s = d.open(1 << 20);
    assert!(ids.iter().all(|id| s.get(id).is_ok()));

    let d = Dir::new();
    loose(&d.open(1 << 20), b"alt");
    assert!(!Store::foreign(&d.0, &KEY).unwrap());
    assert!(Store::foreign(&d.0, &other).unwrap(), "altes Format");
}

#[test]
fn blocks_in_disk_order() {
    let d = Dir::new();
    let s = d.open(2000);
    let ids = put(&s, 0..40);
    assert!(s.read().packs.len() > 2);
    let gone = Id::of(b"fehlt");
    let mixed: HashSet<_> = ids.iter().copied().chain([gone]).collect();
    // Was fehlt, steht vorn und fällt dem Aufrufer beim Lesen auf
    assert_eq!(s.in_order(mixed), [&[gone][..], &ids].concat());
}
