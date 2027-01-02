import { byName, now, type Agent, type Data, type Vm } from "./model";
import { platformName } from "./Platform";

type HostRecord = Agent & { vms?: Vm[] };
export function normalizeInventory(records: HostRecord[]) {
  return records
    .filter((a) => !a.removed && !a.imported)
    .flatMap(({ vms, ...host }): Agent[] => {
      const guests = (vms ?? []).filter((vm) => !vm.gone);
      if (!guests.length) return [host];
      const parent = { ...host, hypervisor: true };
      return [
        parent,
        ...guests.map((vm) => ({
          id: JSON.stringify([host.id, vm.id]),
          parentId: host.id,
          vmId: vm.id,
          vm,
          hostname: vm.name || vm.id,
          machine_type: "vm",
          platform: platformName(parent),
          os: vm.os ?? "",
          ips: [],
          version: "",
          // Ist der Host weg, gilt sein letzter Stand nicht mehr
          online: host.online && /^(running|on|poweredon)$/i.test(vm.state),
          vmState: (host.online && vm.state) || "Unbekannt",
          last_backup: vm.last_backup,
          last_size: vm.last_size,
        })),
      ];
    });
}

// VMs mit Backups, die auf dem Host gelöscht wurden. Sie stehen noch sieben
// Tage in der Liste, der Host nennt sie dem Server nicht mehr
export const deletedVms = (records: HostRecord[]) =>
  records
    .filter((a) => !a.removed && !a.imported)
    .flatMap((host): Agent[] =>
      (host.vms ?? [])
        .filter((vm) => vm.gone && vm.gone > now() - 7 * 86400)
        .map((vm) => ({
          id: JSON.stringify([host.id, vm.id]),
          parentId: host.id,
          vmId: vm.id,
          vm,
          hostname: vm.name || vm.id,
          machine_type: "vm",
          platform: platformName({ ...host, hypervisor: true }),
          os: vm.os ?? "",
          ips: [],
          version: "",
          online: false,
          gone: vm.gone,
          last_backup: vm.last_backup,
          last_size: vm.last_size,
        })),
    );
// VMware-Hosts haben keinen eigenen Agent, gesichert werden nur ihre VMs
export const imageable = (a: Agent) =>
  (!!a.parentId && !a.gone) ||
  (!a.gone && platformName(a) !== "VMware ESXi" && !a.proxy);
// Jedes System mit eigenem Agent, auch eine VM, deren Host Bastion nicht
// kennt. Hosts mit VMs stehen schon unter ihrer Plattform
export const withAgent = (a: Agent) =>
  !a.parentId && !a.hypervisor && !a.proxy && !a.cluster_id;
// Eine ausgeschaltete VM ist kein Ausfall
export const isOffline = (a: Agent) =>
  !a.gone && !a.online && !a.parentId && !a.away;
// Ab diesem Zeitpunkt ist eine Sicherung aktuell. Für Laptops gilt ihre längere
// Frist. 0 Tage schaltet die Frist ab, dann reicht irgendeine Sicherung
export function dueSince(d: Data, a: Agent) {
  const { stale_days: days = 3, laptop_days = 14 } = d.summary;
  return days > 0
    ? now() - (a.laptop ? Math.max(days, laptop_days) : days) * 86400
    : 0;
}
// Alter der letzten Sicherung nach der Warnfrist des Servers
export function freshness(d: Data, a: Agent): "ok" | "late" | "never" | "none" {
  if (!imageable(a)) return "none";
  if (!a.last_backup) return "never";
  return a.last_backup < dueSince(d, a) ? "late" : "ok";
}
// Hosts einer Plattform samt ihren VMs
const onPlatform = (name: string) => (_: Data, a: Agent) =>
  !withAgent(a) && platformName(a) === name;
type Filter = (d: Data, a: Agent) => boolean;
// Nach Art: Ein Host passt samt allen VMs, sie bleiben also eingeklappt
export const kindFilters: Record<string, Filter> = {
  "Mit Agent": (_, a) => withAgent(a),
  "Hyper-V": onPlatform("Hyper-V"),
  Proxmox: onPlatform("Proxmox"),
  VMware: onPlatform("VMware ESXi"),
};
export const systemFilters: Record<string, Filter> = {
  ...kindFilters,
  Offline: (_, a) => isOffline(a),
  "Backup überfällig": (d, a) => ["late", "never"].includes(freshness(d, a)),
  "Update verfügbar": (_, a) => !!a.update_available,
};

// Die ESXi-Hosts eines vCenters als eigene Zeilen. Gesichert und verwaltet wird
// alles über das vCenter, deshalb stehen sie nicht unter den Systemen
export const nodesOf = (center: Agent): Agent[] =>
  (center.nodes ?? []).map((n) => ({
    id: JSON.stringify([center.id, "node", n.id]),
    hostname: n.name,
    os: "vmware",
    os_version: n.version,
    platform: platformName(center),
    hypervisor: true,
    ips: [],
    version: "",
    online: center.online && n.online,
    nodeState: !center.online
      ? "Unbekannt"
      : !n.online
        ? "Nicht verbunden"
        : n.maintenance
          ? "Wartungsmodus"
          : "Online",
    cluster_id: n.cluster_id && JSON.stringify([center.id, n.cluster_id]),
    cluster_name: n.cluster,
  }));
// Der ESXi-Host, auf dem eine VM des vCenters liegt
export const nodeOf = (center: Agent | undefined, a: Agent) =>
  center?.nodes?.find((n) => n.id === a.vm?.node);

// Abschnitt der Liste: je Cluster einer, danach Nodes ohne Cluster und Systeme
// mit eigenem Agent
export type Section = {
  rank: number;
  name: string;
  platform?: string;
  // vCenter, das den Cluster verwaltet
  center?: Agent;
};
// Hosts ohne Cluster und VMs ohne bekannten Host stehen unter dem vCenter
const sectionIn = (center: Agent, node?: Agent): Section => ({
  rank: 0,
  name: node?.cluster_name || center.hostname,
  platform: platformName(center),
  center,
});
export function sectionOf(host: Agent): Section {
  const id = host.cluster_id?.trim();
  if (id)
    return {
      rank: 0,
      name: host.cluster_name?.trim() || id,
      platform: platformName(host),
    };
  if (host.hypervisor || host.proxy) return { rank: 1, name: "Einzelne Nodes" };
  return { rank: 2, name: "Mit Agent" };
}
export function groupSystems(
  agents: Agent[],
  query: string,
  only?: (a: Agent) => boolean,
  // Nach Name, letztem Backup oder dessen Größe, 1: aufsteigend, -1: absteigend
  sort = { head: "Name", sign: 1 },
  // Zeigt die passenden VMs gleich ausgeklappt
  unfold = !!only,
) {
  const guests = new Map<string, Agent[]>();
  const hosts = new Set(agents.filter((a) => !a.parentId).map((a) => a.id));
  const roots = agents.filter((a) => {
    if (!a.parentId || !hosts.has(a.parentId)) return true;
    if (!guests.has(a.parentId)) guests.set(a.parentId, []);
    guests.get(a.parentId)!.push(a);
    return false;
  });
  const term = query.trim().toLowerCase();
  function matches(a: Agent) {
    return [
      a.hostname,
      a.cluster_name,
      a.group,
      a.os,
      a.os_version,
      platformName(a),
      ...(a.ips ?? []),
    ]
      .join(" ")
      .toLowerCase()
      .includes(term);
  }
  // Ein Host ohne eigenes Backup steht dort, wo seine VMs stünden
  const last = (host: Agent, items: Agent[] = []) => {
    const own = [host, ...items].filter(imageable);
    const values = (own[0] === host ? [host] : own).map((a) =>
      sort.head === "Größe" ? a.last_size || NaN : a.last_backup || 0,
    );
    return Math[sort.sign > 0 ? "min" : "max"](
      ...values.filter((v) => !isNaN(v)),
    );
  };
  const order = (a: Agent, b: Agent, ofA?: Agent[], ofB?: Agent[]) => {
    const [x, y] = [last(a, ofA), last(b, ofB)];
    if (sort.head !== "Name" && x !== y) {
      // Was sich nicht sichern lässt oder keine Größe hat, steht immer am Ende
      if (!isFinite(x) || !isFinite(y)) return isFinite(x) ? -1 : 1;
      return sort.sign * (x - y);
    }
    return (
      (sort.head === "Name" ? sort.sign : 1) * byName(a.hostname, b.hostname)
    );
  };
  return roots
    .flatMap((host) => {
      const all = guests.get(host.id) ?? [];
      const group = (row: Agent, children: Agent[], section: Section) => {
        const found = matches(host) || matches(row);
        const matched = found && (!only || only(host));
        // Ein Schnellfilter gilt auch für die VMs: nur passende bleiben stehen
        const items = children.filter(
          (a) => (found || matches(a)) && (!only || only(a)),
        );
        return matched || items.length
          ? [
              {
                host: row,
                items: items.sort((a, b) => order(a, b)),
                auto: !matched || unfold,
                section,
              },
            ]
          : [];
      };
      const nodes = nodesOf(host);
      if (!nodes.length) return group(host, all, sectionOf(host));
      const rest = all.filter((a) => !nodeOf(host, a));
      const single = nodes.every((n) => n.cluster_id === nodes[0].cluster_id);
      return [
        ...nodes.flatMap((node, i) =>
          group(
            node,
            all.filter((a) => nodeOf(host, a) === host.nodes![i]),
            sectionIn(host, node),
          ),
        ),
        ...(rest.length
          ? group(host, rest, sectionIn(host, single ? nodes[0] : undefined))
          : []),
      ];
    })
    .sort(
      (a, b) =>
        a.section.rank - b.section.rank ||
        byName(a.section.name, b.section.name) ||
        byName(a.section.center?.id ?? "", b.section.center?.id ?? "") ||
        // Was keinem Host zuzuordnen ist, steht hinter den Hosts
        Number(a.host === a.section.center) -
          Number(b.host === b.section.center) ||
        order(a.host, b.host, a.items, b.items),
    );
}
