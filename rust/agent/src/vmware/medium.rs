//! Eine kleine CD mit einer Datei: Sie bringt dem Rettungssystem in der neuen
//! VM seinen Auftrag.

const SECTOR: usize = 2048;
/// Hier beginnt die Datei. Davor stehen die Beschreibungen, je zwei
/// Verzeichnisse in kurzer und in langer Schreibweise.
const DATA: u32 = 25;

fn both16(n: u16) -> [u8; 4] {
    let (l, b) = (n.to_le_bytes(), n.to_be_bytes());
    [l[0], l[1], b[0], b[1]]
}

fn both32(n: u32) -> Vec<u8> {
    [n.to_le_bytes(), n.to_be_bytes()].concat()
}

fn entry(name: &[u8], at: u32, size: usize, folder: bool) -> Vec<u8> {
    let mut e = vec![0, 0];
    e.extend(both32(at));
    e.extend(both32(size as u32));
    e.extend([126, 1, 1, 0, 0, 0, 0, if folder { 2 } else { 0 }, 0, 0]);
    e.extend(both16(1));
    e.push(name.len() as u8);
    e.extend(name);
    e.resize(e.len().next_multiple_of(2), 0);
    e[0] = e.len() as u8;
    e
}

fn wide(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_be_bytes).collect()
}

/// `name` in Kleinbuchstaben sehen Windows und Linux über Joliet.
pub fn iso(name: &str, content: &[u8]) -> Vec<u8> {
    let sectors = (DATA as usize + content.len().div_ceil(SECTOR)).max(150);
    let mut out = vec![0; sectors * SECTOR];
    let mut put = |sector: usize, at: usize, b: &[u8]| out[sector * SECTOR + at..][..b.len()].copy_from_slice(b);
    for (i, joliet) in [false, true].into_iter().enumerate() {
        let (paths, root) = (19 + 2 * i as u32, 23 + i as u32);
        let text = |s: &str, len: usize| {
            let mut b = if joliet { wide(s) } else { s.into() };
            while b.len() < len {
                b.extend(if joliet { &[0, b' '][..] } else { b" " });
            }
            b.truncate(len);
            b
        };
        let d = 16 + i;
        put(d, 0, &[if joliet { 2 } else { 1 }, b'C', b'D', b'0', b'0', b'1', 1]);
        put(d, 8, &text("", 32));
        put(d, 40, &text("BASTION", 32));
        put(d, 80, &both32(sectors as u32));
        if joliet {
            put(d, 88, b"%/E");
        }
        put(d, 120, &both16(1));
        put(d, 124, &both16(1));
        put(d, 128, &both16(SECTOR as u16));
        put(d, 132, &both32(10));
        put(d, 140, &paths.to_le_bytes());
        put(d, 148, &(paths + 1).to_be_bytes());
        put(d, 156, &entry(&[0], root, SECTOR, true));
        put(d, 190, &text("", 623));
        for at in [813, 830, 847, 864] {
            put(d, at, &[b'0'; 16]);
        }
        put(d, 881, &[1]);
        put(paths as usize, 0, &[&[1, 0][..], &root.to_le_bytes(), &[1, 0, 0, 0]].concat());
        put(paths as usize + 1, 0, &[&[1, 0][..], &root.to_be_bytes(), &[0, 1, 0, 0]].concat());
        let file = if joliet { wide(&format!("{name};1")) } else { b"TICKET.JSN;1".to_vec() };
        let dir = [entry(&[0], root, SECTOR, true), entry(&[1], root, SECTOR, true), entry(&file, DATA, content.len(), false)];
        put(root as usize, 0, &dir.concat());
    }
    put(18, 0, &[255, b'C', b'D', b'0', b'0', b'1', 1]);
    put(DATA as usize, 0, content);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_file() {
        let b = iso("bastion-vm.json", &[7; 3000]);
        let root = u32::from_le_bytes(b[17 * SECTOR + 158..][..4].try_into().unwrap()) as usize * SECTOR;
        let e = &b[root + 68..];
        let (at, size) = (u32::from_le_bytes(e[2..6].try_into().unwrap()), u32::from_le_bytes(e[10..14].try_into().unwrap()));
        assert_eq!((&e[33..33 + e[32] as usize], size), (&*wide("bastion-vm.json;1"), 3000));
        assert!(b[at as usize * SECTOR..][..3000] == [7; 3000] && b.len() == 150 * SECTOR);
    }
}
