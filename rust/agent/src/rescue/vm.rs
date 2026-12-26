//! Die Platten einer gesicherten VM auf die Platten dieses Rechners schreiben,
//! Block für Block. Partitioniert und angepasst wird nichts. Der Rechner
//! braucht deshalb die Firmware der VM.

use super::os::Raw;
use super::{Disk, Files, Meter, Session};
use crate::report::Report;
use crate::restore::{self, Content, Sink};
use crate::system::uefi;
use crate::target::source;
use crate::vm::{Meta, VmDisk};
use crate::{clock, say};
use anyhow::{Context, Result, bail, ensure};
use bastion_core::human;
use bastion_core::model::{Id, Kind, Node};

const BLOCK: usize = 1 << 20;

/// Startet die VM auf diesem Rechner?
fn firmware_warning(generation: i64, uefi: bool) -> Option<&'static str> {
    match (generation == 2, uefi) {
        (true, false) => Some("Achtung: Die VM startet mit UEFI, dieser Rechner läuft im BIOS-Modus. Vor dem Neustart auf UEFI umstellen."),
        (false, true) => Some("Achtung: Die VM startet mit BIOS, dieser Rechner läuft mit UEFI. Vor dem Neustart auf BIOS/CSM umstellen."),
        _ => None,
    }
}

impl Session<'_> {
    pub fn vm(&mut self) -> Result<()> {
        let (order, rep) = (self.order, self.rep);
        let get = |id: &Id| order.source.get(id);
        let (snap, name) = (&order.snap, &order.volume);
        let mut vols = snap.volumes.iter().filter(|v| v.fs == "hyperv" && (v.key == *name || name.is_empty() && snap.volumes.len() == 1));
        let vol = vols.next().with_context(|| format!("VM {name:?} nicht im Backup"))?;
        let meta = restore::small_file(&get, vol, "vm.json").context("Backup-Daten nicht abrufbar")?;
        let Meta { vm, host, files, .. } = serde_json::from_slice(&meta).context("vm.json im Backup nicht lesbar")?;
        let disks: Vec<_> = vm.boot_order().into_iter().filter_map(|d| Some((files.get(&d.path)?.clone(), d))).collect();
        ensure!(!disks.is_empty(), "im Backup dieser VM ist keine Platte");
        say!(rep, "VM {} von {host}, Generation {}, {} Platte(n)", vm.name, vm.generation, disks.len());

        // Zuerst die Platte, von der die VM startet
        let mut free = self.disks()?;
        let mut plan = Files::new();
        let mut lines = vec![format!("Backup:  VM {} von {host} vom {}", vm.name, clock::date(&snap.time)), String::new()];
        let mut total = 0;
        for (i, (file, d)) in disks.iter().enumerate() {
            let Some(t) = self.disk_for(&free, file, d, i == 0, disks.len() > 1)? else {
                say!(rep, "Platte {file} wird übersprungen");
                continue;
            };
            free.retain(|f| f.number != t.number);
            total += d.size;
            lines.push(format!("  {} → Datenträger {} · {} · {}", title(d), t.number, t.model, human(t.size)));
            plan.insert(format!("disks/{file}"), t);
        }
        if let Some(w) = firmware_warning(vm.generation, uefi()) {
            lines.extend([String::new(), w.into()]);
        }
        lines.extend(super::outdated());
        lines.extend([String::new(), "ALLE DATEN auf den gewählten Datenträgern werden gelöscht!".into()]);
        ensure!(self.ui.confirm("Wiederherstellung starten", &lines), "vom Benutzer abgebrochen");

        let view = self.ui.progress(&format!("Wiederherstellung von {}", vm.name));
        plan.values().for_each(|d| self.wrote(d));
        let mut sink = Disks { plan: &plan, rep, meter: Meter::new(self, &view, total), done: 0, count: 0 };
        let st = restore::volume(&get, vol, &mut sink, &["disks".into()], &rep.cancel, &mut |_| ())?;
        ensure!(st.errors == 0, "{}", st.named.join("; "));
        ensure!(sink.count == plan.len(), "nicht alle Platten sind im Backup");
        self.record.items.push(format!("VM {}", vm.name));
        self.record.source = Some(source(&vm, &host, snap));
        self.record.bytes += total;
        Ok(())
    }

    /// Weitere Platten darf man überspringen.
    fn disk_for(&self, free: &[Disk], file: &str, d: &VmDisk, boot: bool, more: bool) -> Result<Option<Disk>> {
        let what = if boot { ", Startplatte," } else { "" };
        let mut lines = vec![
            format!("Auf diesen Datenträger wird Platte {}{what} geschrieben.", title(d)),
            format!("Benötigt mindestens {}.", human(d.size)),
        ];
        if !boot {
            lines.push("Esc: diese Platte überspringen.".into());
        }
        let title = if more { format!("Zieldatenträger für {file}") } else { "Zieldatenträger wählen".into() };
        match self.pick(&title, &lines, free, d.size, "") {
            None if boot && free.is_empty() => bail!("kein Datenträger für die Startplatte vorhanden"),
            None if boot => bail!("vom Benutzer abgebrochen"),
            t => Ok(t),
        }
    }
}

fn title(d: &VmDisk) -> String {
    format!("{} {}:{} ({})", d.controller, d.controller_number, d.location, human(d.size))
}

struct Disks<'a> {
    plan: &'a Files<Disk>,
    rep: &'a Report,
    meter: Meter<'a>,
    done: i64,
    count: usize,
}

struct Out<'a, 'b> {
    raw: Raw<'a>,
    meter: &'b mut Meter<'a>,
    name: &'b str,
    before: i64,
    at: u64,
    written: u64,
}

impl Content for Out<'_, '_> {
    fn write_all(&mut self, b: &[u8]) -> Result<()> {
        for b in b.chunks(BLOCK) {
            if b.iter().all(|b| *b == 0) {
                self.raw.zero(self.at, b.len() as u64)?;
            } else {
                self.raw.write_at(b, self.at)?;
                self.written += b.len() as u64;
            }
            self.at += b.len() as u64;
        }
        self.meter.show(self.name, 0, self.before + self.at as i64);
        Ok(())
    }
}

impl Sink for Disks<'_> {
    fn write(&mut self, n: &Node, content: &mut dyn FnMut(&mut dyn Content) -> Result<()>) -> Result<()> {
        let Some(t) = self.plan.get(&n.path).filter(|_| n.kind == Kind::File) else { return Ok(()) };
        let name = n.path.trim_start_matches("disks/");
        ensure!(n.size <= t.size, "{name} ist größer als Datenträger {}", t.number);
        self.meter.step(self.done, &format!("Schreibe {name} auf Datenträger {}", t.number));
        let mut write = || -> Result<u64> {
            let raw = Raw::open(t, self.rep)?;
            let mut out = Out { raw, meter: &mut self.meter, name, before: self.done, at: 0, written: 0 };
            content(&mut out)?;
            let (at, size) = (out.at, t.size as u64);
            ensure!(at == n.size as u64, "Backup endet nach {} statt {}", human(at as i64), human(n.size));
            // Hinter der Kopie und am Ende der Platte darf keine alte
            // Partitionstabelle stehen
            let block = BLOCK as u64;
            if size > at {
                out.raw.zero(at, block.min(size - at))?;
            }
            if size > at + 2 * block {
                out.raw.zero(size - block, block)?;
            }
            let written = out.written;
            out.raw.finish()?;
            Ok(written)
        };
        let written = write().with_context(|| format!("Datenträger {}", t.number))?;
        self.done += n.size;
        self.count += 1;
        self.meter.step(self.done, &format!("{name} geschrieben ({} mit Daten)", human(written as i64)));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firmware() {
        assert!(firmware_warning(2, true).is_none() && firmware_warning(1, false).is_none());
        assert!(firmware_warning(2, false).is_some_and(|w| w.contains("UEFI umstellen")));
        assert!(firmware_warning(1, true).is_some_and(|w| w.contains("BIOS/CSM")));
    }
}
