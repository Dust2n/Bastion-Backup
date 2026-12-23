//! Netzwerkkarten, Freigaben und Laufwerksbuchstaben.

use crate::{check, code, text_at, wide};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SESSION_CREDENTIAL_CONFLICT};
use windows_sys::Win32::NetworkManagement::IpHelper::*;
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::NetworkManagement::WNet::*;
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6, SOCKET_ADDRESS};

/// Netzwerkkarte, die in Betrieb ist.
#[derive(Default, Debug)]
pub struct Adapter {
    pub name: String,
    pub index: u32,
    pub mac: Vec<u8>,
    pub dhcp: bool,
    pub ips: Vec<(IpAddr, u32)>,
    pub gateways: Vec<IpAddr>,
    pub dns: Vec<IpAddr>,
}

/// # Safety
/// `a` stammt aus der Liste von Windows.
unsafe fn address(a: &SOCKET_ADDRESS) -> Option<IpAddr> {
    let p = a.lpSockaddr;
    if p.is_null() {
        return None;
    }
    // SAFETY: Die Art der Adresse sagt, welche Struktur dort steht
    unsafe {
        match (*p).sa_family {
            AF_INET => Some(Ipv4Addr::from((*p.cast::<SOCKADDR_IN>()).sin_addr.S_un.S_addr.to_ne_bytes()).into()),
            AF_INET6 => Some(Ipv6Addr::from((*p.cast::<SOCKADDR_IN6>()).sin6_addr.u.Byte).into()),
            _ => None,
        }
    }
}

pub fn adapters() -> io::Result<Vec<Adapter>> {
    const ETHERNET: u32 = 6;
    const WIRELESS: u32 = 71;
    let mut size = 16 << 10;
    let mut buf = vec![];
    for _ in 0..4 {
        buf = vec![0_u64; (size as usize).div_ceil(8)]; // passend ausgerichtet
        // SAFETY: `buf` fasst `size` Byte
        let r =
            unsafe { GetAdaptersAddresses(AF_UNSPEC.into(), GAA_FLAG_INCLUDE_GATEWAYS, null_mut(), buf.as_mut_ptr().cast(), &mut size) };
        if r != ERROR_BUFFER_OVERFLOW {
            code(r)?;
            break;
        }
    }
    let mut out = vec![];
    let mut next = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    // SAFETY: Alle Zeiger der Liste zeigen in `buf` oder sind null
    unsafe {
        while !next.is_null() {
            let a = &*next;
            next = a.Next;
            if a.OperStatus != IfOperStatusUp || ![ETHERNET, WIRELESS].contains(&a.IfType) {
                continue;
            }
            let mut x = Adapter {
                name: text_at(a.FriendlyName),
                index: a.Anonymous1.Anonymous.IfIndex,
                mac: a.PhysicalAddress[..a.PhysicalAddressLength.min(8) as usize].to_vec(),
                dhcp: a.Anonymous2.Flags & IP_ADAPTER_DHCP_ENABLED != 0,
                ..Adapter::default()
            };
            let mut p = a.FirstUnicastAddress;
            while !p.is_null() {
                x.ips.extend(address(&(*p).Address).map(|ip| (ip, (*p).OnLinkPrefixLength.into())));
                p = (*p).Next;
            }
            let mut p = a.FirstGatewayAddress;
            while !p.is_null() {
                x.gateways.extend(address(&(*p).Address));
                p = (*p).Next;
            }
            let mut p = a.FirstDnsServerAddress;
            while !p.is_null() {
                x.dns.extend(address(&(*p).Address));
                p = (*p).Next;
            }
            out.push(x);
        }
    }
    Ok(out)
}

/// Anmeldung an einer Freigabe. Endet mit `drop`.
pub struct Share(Vec<u16>);

impl Drop for Share {
    fn drop(&mut self) {
        // SAFETY: Der Name endet mit null
        unsafe { WNetCancelConnection2W(self.0.as_ptr(), 0, 1) };
    }
}

/// Meldet das Programm an `\\server\freigabe` an.
pub fn connect(share: &str, user: &str, password: &str) -> io::Result<Share> {
    let (s, user, password) = (Share(wide(share)), wide(user), wide(password));
    // SAFETY: Alle Texte enden mit null
    unsafe {
        let r = NETRESOURCEW { dwType: RESOURCETYPE_DISK, lpRemoteName: s.0.as_ptr().cast_mut(), ..std::mem::zeroed() };
        let add = || WNetAddConnection2W(&r, password.as_ptr(), user.as_ptr(), 0);
        let mut e = add();
        if e == ERROR_SESSION_CREDENTIAL_CONFLICT {
            WNetCancelConnection2W(s.0.as_ptr(), 0, 1); // schon mit einem anderen Konto verbunden
            e = add();
        }
        if let Err(e) = code(e) {
            std::mem::forget(s); // nichts zu trennen
            return Err(e);
        }
    }
    Ok(s)
}

/// Gibt einem Gerät einen Laufwerksbuchstaben (`Z:`), bis es wegfällt.
pub struct Letter(Vec<u16>, Vec<u16>);

impl Letter {
    pub fn new(letter: &str, device: &str) -> io::Result<Self> {
        use windows_sys::Win32::Storage::FileSystem::{DDD_RAW_TARGET_PATH, DefineDosDeviceW};
        let l = Self(wide(letter), wide(device));
        // SAFETY: beide Texte enden mit null
        match check(unsafe { DefineDosDeviceW(DDD_RAW_TARGET_PATH, l.0.as_ptr(), l.1.as_ptr()) }) {
            Ok(()) => Ok(l),
            Err(e) => {
                std::mem::forget(l);
                Err(e)
            }
        }
    }
}

impl Drop for Letter {
    fn drop(&mut self) {
        use windows_sys::Win32::Storage::FileSystem::*;
        let how = DDD_REMOVE_DEFINITION | DDD_RAW_TARGET_PATH | DDD_EXACT_MATCH_ON_REMOVE;
        // SAFETY: beide Texte enden mit null
        unsafe { DefineDosDeviceW(how, self.0.as_ptr(), self.1.as_ptr()) };
    }
}
