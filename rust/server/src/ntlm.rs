//! Anmeldung mit NTLMv2 und Verschlüsselung der Nachrichten, wie WinRM sie
//! über Port 5985 verlangt. Grundlage: [MS-NLMP].

use anyhow::{Context, Result, ensure};
use bastion_core::random;
use hmac::{Hmac, KeyInit, Mac};
use md4::Md4;
use md5::{Digest, Md5};

/// Unicode, Zieldaten, Signieren, Verschlüsseln, NTLM, Sitzungssicherheit,
/// Version, 128 Bit, eigener Schlüssel, 56 Bit.
const FLAGS: u32 = 0xe288_8235;
const VERSION: [u8; 8] = [10, 0, 0x63, 0x45, 0, 0, 0, 15];

struct Rc4 {
    s: [u8; 256],
    i: u8,
    j: u8,
}

impl Rc4 {
    fn new(key: &[u8]) -> Self {
        let mut s: [u8; 256] = std::array::from_fn(|i| i as u8);
        let mut j = 0u8;
        for i in 0..256 {
            j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
            s.swap(i, j.into());
        }
        Self { s, i: 0, j: 0 }
    }

    fn apply(&mut self, data: &mut [u8]) {
        for b in data {
            self.i = self.i.wrapping_add(1);
            let a = self.s[usize::from(self.i)];
            self.j = self.j.wrapping_add(a);
            self.s.swap(self.i.into(), self.j.into());
            *b ^= self.s[usize::from(a.wrapping_add(self.s[usize::from(self.i)]))];
        }
    }
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 16] {
    let mut m = Hmac::<Md5>::new_from_slice(key).expect("jede Länge geht");
    parts.iter().for_each(|p| m.update(p));
    m.finalize().into_bytes().into()
}

fn wide(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// `DOMÄNE\name` oder `name@domäne`, sonst ein Konto des Rechners.
fn split(user: &str) -> (&str, &str) {
    match user.split_once('\\') {
        Some((d, u)) => (d, u),
        None => ("", user),
    }
}

/// Eine Richtung der verschlüsselten Verbindung.
struct Half {
    sign: [u8; 16],
    seal: Rc4,
    n: u32,
}

impl Half {
    fn new(key: &[u8; 16], from: &str) -> Self {
        let derive = |what: &str| -> [u8; 16] {
            let magic = format!("session key to {from} {what} key magic constant\0");
            Md5::new().chain_update(key).chain_update(magic).finalize().into()
        };
        Self { sign: derive("signing"), seal: Rc4::new(&derive("sealing")), n: 0 }
    }

    fn mac(&mut self, plain: &[u8]) -> [u8; 16] {
        let mut sum: [u8; 8] = hmac(&self.sign, &[&self.n.to_le_bytes(), plain])[..8].try_into().expect("8 Byte");
        self.seal.apply(&mut sum);
        let mut out = [0; 16];
        out[0] = 1;
        out[4..12].copy_from_slice(&sum);
        out[12..].copy_from_slice(&self.n.to_le_bytes());
        self.n += 1;
        out
    }
}

pub struct Session {
    send: Half,
    recv: Half,
}

impl Session {
    fn new(key: &[u8; 16]) -> Self {
        Self { send: Half::new(key, "client-to-server"), recv: Half::new(key, "server-to-client") }
    }

    /// Unterschrift und verschlüsselter Text.
    pub fn seal(&mut self, plain: &[u8]) -> ([u8; 16], Vec<u8>) {
        let mut data = plain.to_vec();
        self.send.seal.apply(&mut data);
        (self.send.mac(plain), data)
    }

    pub fn open(&mut self, mac: &[u8], sealed: &[u8]) -> Result<Vec<u8>> {
        let mut data = sealed.to_vec();
        self.recv.seal.apply(&mut data);
        ensure!(self.recv.mac(&data) == mac, "Antwort des Rechners ist verfälscht");
        Ok(data)
    }
}

/// Erste Nachricht: was dieser Server kann.
pub fn negotiate() -> Vec<u8> {
    [b"NTLMSSP\0".as_slice(), &1u32.to_le_bytes(), &FLAGS.to_le_bytes(), &[0; 16], &VERSION].concat()
}

/// Was der Rechner in seiner Antwort über sich angibt: Kennung und Wert.
fn target_info(challenge: &[u8]) -> Option<Vec<(u16, &[u8])>> {
    let u16_at = |b: &[u8], i: usize| Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?));
    if !challenge.starts_with(b"NTLMSSP\0\x02\0\0\0") {
        return None;
    }
    let at = u32::from_le_bytes(challenge.get(44..48)?.try_into().ok()?) as usize;
    let info = challenge.get(at..)?.get(..u16_at(challenge, 40)?.into())?;
    let (mut out, mut i) = (vec![], 0);
    while let Some(id) = u16_at(info, i).filter(|id| *id != 0) {
        let n = usize::from(u16_at(info, i + 2)?);
        out.push((id, info.get(i + 4..i + 4 + n)?));
        i += 4 + n;
    }
    Some(out)
}

/// Name des Rechners, der geantwortet hat. Hinter dem Namen eines Clusters
/// steckt immer einer seiner Hosts. Geprüft ist die Angabe nicht.
pub fn computer(challenge: &[u8]) -> Option<String> {
    let info = target_info(challenge)?;
    let name = [3, 1].into_iter().find_map(|id| info.iter().find(|f| f.0 == id && !f.1.is_empty()))?.1;
    let name: Vec<_> = name.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    String::from_utf16(&name).ok().filter(|n| n.len() < 256 && n.chars().all(|c| c.is_alphanumeric() || "-._".contains(c)))
}

/// Antwort auf die Aufgabe des Rechners und die Schlüssel der Sitzung.
pub fn authenticate(first: &[u8], challenge: &[u8], user: &str, password: &str) -> Result<(Vec<u8>, Session)> {
    answer(first, challenge, user, password, random()?, random()?)
}

fn answer(first: &[u8], challenge: &[u8], user: &str, password: &str, nonce: [u8; 8], exported: [u8; 16]) -> Result<(Vec<u8>, Session)> {
    let broken = "Antwort des Rechners auf die Anmeldung ist unverständlich";
    let info = target_info(challenge).context(broken)?;
    let flags = u32::from_le_bytes(challenge[20..24].try_into()?) & FLAGS;
    // Ohne diese ließe sich nichts verschlüsseln
    ensure!(flags & 0x6008_0030 == 0x6008_0030, "Der Rechner bietet keine sichere NTLM-Sitzung an");

    // Zieldaten übernehmen und ankündigen, dass die Nachrichten geschützt sind
    let (mut target, mut time) = (vec![], None);
    for (id, value) in info {
        if id != 6 {
            target.extend(id.to_le_bytes());
            target.extend((value.len() as u16).to_le_bytes());
            target.extend_from_slice(value);
        }
        if id == 7 {
            time = value.try_into().ok();
        }
    }
    target.extend_from_slice(&[6, 0, 4, 0, 2, 0, 0, 0, 0, 0, 0, 0]);
    let time: [u8; 8] = match time {
        Some(t) => t,
        None => ((jiff::Timestamp::now().as_microsecond() + 11_644_473_600_000_000) * 10).to_le_bytes(),
    };

    let (domain, name) = split(user);
    let key = hmac(&Md4::digest(wide(password)), &[&wide(&name.to_uppercase()), &wide(domain)]);
    let blob = [&[1, 1, 0, 0, 0, 0, 0, 0][..], &time, &nonce, &[0; 4], &target, &[0; 4]].concat();
    let proof = hmac(&key, &[&challenge[24..32], &blob]);
    let base = hmac(&key, &[&proof]);
    let mut sealed = exported;
    Rc4::new(&base).apply(&mut sealed);

    let mut out = [b"NTLMSSP\0".as_slice(), &3u32.to_le_bytes()].concat();
    let mut data = vec![];
    let fields: [&[u8]; 6] = [&[0; 24], &[&proof[..], &blob].concat(), &wide(domain), &wide(name), &wide("BASTION"), &sealed];
    for f in fields {
        let n = u16::try_from(f.len()).context(broken)?.to_le_bytes();
        out.extend([n, n].concat());
        out.extend((88 + data.len() as u32).to_le_bytes());
        data.extend_from_slice(f);
    }
    out.extend(flags.to_le_bytes());
    out.extend(VERSION);
    out.extend([0; 16]);
    out.extend(data);
    let mic = hmac(&exported, &[first, challenge, &out]);
    out[72..88].copy_from_slice(&mic);
    Ok((out, Session::new(&exported)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bastion_core::hex;

    /// Beispiel aus [MS-NLMP] 4.2.4: Konto „User“ in „Domain“, Passwort „Password“.
    #[test]
    fn documented_example() {
        let key = hmac(&Md4::digest(wide("Password")), &[&wide("USER"), &wide("Domain")]);
        assert_eq!(hex(&key), "0c868a403bfd7a93a3001ef22ef02e3f");
        let mut target = vec![2, 0, 12, 0];
        target.extend(wide("Domain"));
        target.extend([1, 0, 12, 0]);
        target.extend(wide("Server"));
        target.extend([0; 4]);
        let blob = [&[1, 1, 0, 0, 0, 0, 0, 0][..], &[0; 8], &[0xaa; 8], &[0; 4], &target, &[0; 4]].concat();
        let proof = hmac(&key, &[&[0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef], &blob]);
        assert_eq!(hex(&proof), "68cd0ab851e51c96aabc927bebef6a1c");
        assert_eq!(hex(&hmac(&key, &[&proof])), "8de40ccadbc14a82f15cb0ad0de95ca3");
        // „Plaintext“, verschlüsselt mit dem Sitzungsschlüssel 55…
        let (mac, data) = Session::new(&[0x55; 16]).seal(&wide("Plaintext"));
        assert_eq!(hex(&data), "54e50165bf1936dc996020c1811b0f06fb5f");
        assert_eq!(hex(&mac), "010000007fb38ec5c55d497600000000");
    }

    #[test]
    fn names_the_computer() {
        let challenge = |fields: &[(u16, &str)]| {
            let info: Vec<u8> = fields
                .iter()
                .flat_map(|(id, v)| [&id.to_le_bytes()[..], &(wide(v).len() as u16).to_le_bytes(), &wide(v)].concat())
                .collect();
            let mut c = [b"NTLMSSP\0\x02\0\0\0".as_slice(), &[0; 36]].concat();
            c[40..42].copy_from_slice(&(info.len() as u16 + 4).to_le_bytes());
            c[44] = 48;
            [c, info, vec![0; 4]].concat()
        };
        assert_eq!(computer(&challenge(&[(2, "LAB"), (1, "HV03"), (3, "hv03.lab.test")])).as_deref(), Some("hv03.lab.test"));
        assert_eq!(computer(&challenge(&[(1, "HV03")])).as_deref(), Some("HV03"));
        for bad in [challenge(&[]), challenge(&[(1, "a b\n")]), vec![], challenge(&[(1, "HV03")])[..52].to_vec()] {
            assert_eq!(computer(&bad), None);
        }
    }

    #[test]
    fn refuses_nonsense() {
        for c in [&b""[..], b"NTLMSSP\0\x02\0\0\0", &[0; 60]] {
            assert!(authenticate(&negotiate(), c, "a", "b").is_err());
        }
    }
}
