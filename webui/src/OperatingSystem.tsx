import { Monitor } from "lucide-react";
import type { Agent } from "./model";

const systems: [RegExp, string][] = [
  [/proxmox|\bpve\b/i, "proxmox"],
  [/vmware|\besxi\b/i, "esxi"],
  [/windows|win32|win64/i, "windows11"],
  [/ubuntu/i, "ubuntu"],
  [/debian/i, "debian"],
  [/red\s*hat|\brhel/i, "redhat"],
  [/fedora/i, "fedora"],
  [/centos/i, "centos"],
  [/opensuse/i, "opensuse"],
  [/rocky/i, "rockylinux"],
  [/alma\s*linux/i, "almalinux"],
  [/arch\s*linux/i, "archlinux"],
  [/mac\s*os|darwin/i, "apple"],
  [/linux/i, "linux"],
];

export function OperatingSystem({ agent }: { agent: Agent }) {
  const os = agent.os?.trim();
  const version = agent.os_version?.trim();
  const label =
    version && /^\d/.test(version) && os
      ? os + " " + version
      : version || os || "–";
  const icon = systems.find(([pattern]) =>
    pattern.test([version, os].join(" ")),
  )?.[1];
  return (
    <span className="os-label">
      {icon ? (
        <img src={"/platforms/" + icon + ".svg"} alt="" />
      ) : (
        <Monitor aria-hidden="true" />
      )}
      {label}
    </span>
  );
}
