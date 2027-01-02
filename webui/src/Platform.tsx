import { Server } from "lucide-react";
import type { ReactNode } from "react";
import type { Agent } from "./model";

const icons: Record<string, string> = {
  Proxmox: "proxmox",
  "Hyper-V": "hyperv",
  "VMware ESXi": "esxi",
};
export function platformName(a: Agent) {
  const raw = a.platform?.trim() || a.machine_type?.trim();
  for (const value of [raw, a.os, a.os_version]) {
    if (!value) continue;
    if (/\b(proxmox|pve)\b/i.test(value)) return "Proxmox";
    if (/\bhyper[ _-]?v\b/i.test(value)) return "Hyper-V";
    if (/\besxi\b/i.test(value) || /^vmware$/i.test(value))
      return "VMware ESXi";
  }
  if (a.proxy) return "VMware ESXi";
  // Der Server meldet Hosts mit VMs nur als Hypervisor, unter Linux ist das Proxmox
  if (a.hypervisor)
    return /windows/i.test(a.os + a.os_version) ? "Hyper-V" : "Proxmox";
  switch (raw) {
    case "server":
      return "Server";
    case "vm":
      return "VM";
    case "pc":
      return "PC";
    default:
      if (raw && raw !== "laptop") return raw;
      return a.laptop ? "Laptop" : a.physical ? "Bare Metal" : "–";
  }
}
export function Platform({ agent }: { agent: Agent }) {
  return <PlatformLabel name={platformName(agent)} />;
}
export function PlatformLabel({
  name,
  label = name,
}: {
  name: string;
  label?: ReactNode;
}) {
  const icon = Object.hasOwn(icons, name) ? icons[name] : null;
  return (
    <span className="platform">
      {icon ? (
        <img src={"/platforms/" + icon + ".svg"} alt="" />
      ) : (
        <Server aria-hidden="true" />
      )}
      {label}
    </span>
  );
}
