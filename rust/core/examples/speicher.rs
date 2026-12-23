//! Gegenstück zu `vergleich/speicher/main.go` für den Kreuztest.

use bastion_core::{model::Id, store::Store};
use std::{collections::HashSet, path::Path, time::SystemTime};

fn chunk(i: u32) -> Vec<u8> {
    let mut b: Vec<u8> = (0..i % 90).flat_map(|n| Id::of(format!("{i} {n}").as_bytes()).0).collect();
    b.resize(b.len() + i as usize % 5000, b'x');
    b
}

fn main() -> anyhow::Result<()> {
    let a: Vec<_> = std::env::args().skip(1).collect();
    let (from, to) = (a[2].parse::<u32>()?, a[3].parse::<u32>()?);
    let s = Store::open(Path::new(&a[1]), &[7; 32])?;
    match a[0].as_str() {
        "schreiben" => (from..to).try_for_each(|i| s.put(&chunk(i)).map(|_| ()))?,
        "abbrechen" => {
            (from..to).try_for_each(|i| s.put(&chunk(i)).map(|_| ()))?;
            s.flush()?;
            std::process::exit(0);
        }
        "prüfen" => {
            for i in from..to {
                anyhow::ensure!(s.get(&Id::of(&chunk(i)))? == chunk(i), "Block {i}");
            }
        }
        _ => {
            let live: HashSet<_> = (from..to).map(|i| Id::of(&chunk(i))).collect();
            println!("{:?}", s.compact(&live, SystemTime::now())?);
        }
    }
    println!("{:?}", s.stats()?);
    s.seal()?;
    if a.len() > 4 { s.save_cache() } else { Ok(()) }
}
