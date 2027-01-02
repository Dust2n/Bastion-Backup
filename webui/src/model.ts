export type Vm = {
  id: string;
  name: string;
  state: string;
  // ESXi-Host eines vCenters
  node?: string | null;
  gone?: number;
  os?: string;
  last_size?: number;
  last_backup?: number;
  cpus?: number;
  memory?: number;
  disks?: number;
  disk_bytes?: number;
};
// ESXi-Host eines vCenters. Ohne Cluster bleibt dessen Name leer
export type ClusterNode = {
  id: string;
  name: string;
  version: string;
  cluster: string;
  cluster_id: string;
  online: boolean;
  maintenance: boolean;
};
export type Agent = {
  id: string;
  hostname: string;
  os: string;
  os_version?: string;
  arch?: string;
  ips: string[] | null;
  version: string;
  online: boolean;
  group?: string;
  machine_type?: string;
  platform?: string;
  hypervisor?: boolean;
  parentId?: string;
  // Auf dem Host gelöschte VM: seit wann
  gone?: number;
  vmId?: string;
  vmState?: string;
  vm?: Vm;
  cluster_id?: string;
  cluster_name?: string;
  nodes?: ClusterNode[] | null;
  // Zustand eines ESXi-Hosts, der nur als Zeile unter seinem vCenter steht
  nodeState?: string;
  proxy?: string;
  proxy_host?: string;
  last_seen?: number;
  // Echter Rechner, keine VM
  physical?: boolean;
  laptop?: boolean;
  // Laptop, der noch nicht länger als erlaubt ohne Verbindung ist
  away?: boolean;
  last_backup?: number;
  // Größe dieses Backups
  last_size?: number;
  update_available?: boolean;
  imported?: boolean;
  removed?: number;
  plans?: string[] | null;
};
export type Job = {
  id: number;
  agent_id?: string;
  hostname: string;
  snapshot_host?: string;
  type: string;
  title?: string;
  status: string;
  percent: number;
  created?: number;
  created_by?: string;
  started: number;
  finished: number;
  message?: string;
  plan_id?: number;
  plan_name?: string;
  snapshot_id?: string;
  speed?: number;
  bytes?: number;
  total?: number;
  eta?: number;
  retry_id?: number;
  cancel?: boolean;
  log?: string;
  control?: boolean;
  // Bandbreite in KiB/s
  kbps?: number;
  restore?: Restore;
};
export type Volume = {
  volume_id?: string;
  id: number;
  name: string;
  online: boolean;
  is_default?: boolean;
  total: number;
  free: number;
  kind: string;
  path: string;
  username?: string;
  snapshots: number;
  plans?: number;
  unplanned?: number;
  error?: string;
  warn?: number;
};
// Ziel auf einem NAS
export type Portal = { target: string; address: string };
export type Disk = {
  name: string;
  model: string;
  serial: string;
  size: number;
  kind: string;
  usb?: boolean;
  state: "free" | "data" | "used" | "system" | "storage";
  storages: number[];
  raid?: string | null;
  target?: Portal | null;
  smart?: {
    state: "ok" | "warn" | "bad";
    sectors: number;
    worn?: number | null;
    temperature?: number | null;
    hours?: number | null;
  } | null;
};
export type DiskList = {
  disks: Disk[];
  raids: Record<
    string,
    { level: string; missing: number; action: string; percent?: number | null }
  >;
  // Vom Betriebssystem eingehängt und noch kein Speicherziel
  mounted?: { path: string; fs: string; free: number; disks: string[] }[];
  keep: { id: string; label: string; fs: string; disks: string[] }[];
};
// Leere, gesunde, eingebaute Platten gleicher Art und Größe, die zusammen am
// meisten Platz ergeben
export function suggest(all: Disk[]) {
  const free = all.filter(
    (d) => d.state === "free" && !d.usb && d.smart?.state !== "bad",
  );
  const groups = free.map((a) =>
    free.filter(
      (b) => b.kind === a.kind && b.size >= a.size && b.size < a.size * 1.05,
    ),
  );
  const worth = (g: Disk[]) => layouts(g)[0]?.usable ?? 0;
  return groups.reduce<Disk[]>((a, b) => (worth(b) > worth(a) ? b : a), []);
}
// Mögliche Aufteilungen, die beste zuerst
export function layouts(disks: Disk[]) {
  const n = disks.length,
    least = Math.min(...disks.map((d) => d.size));
  const one = "eine Platte darf ausfallen",
    two = "zwei Platten dürfen ausfallen";
  const all = [
    n === 1 && ["single", "Einzelne Platte", 1, "ohne Schutz bei Ausfall"],
    n >= 4 && ["raid6", "RAID 6", n - 2, two],
    n === 2 && ["raid1", "Spiegelung (RAID 1)", 1, one],
    n >= 3 && ["raid5", "RAID 5", n - 1, one],
    n >= 4 && n % 2 === 0 && ["raid10", "RAID 10", n / 2, one + ", schneller"],
  ].filter(Boolean) as [string, string, number, string][];
  return all.map(([level, name, parts, safety]) => ({
    level,
    name,
    safety,
    usable: least * parts,
  }));
}
export type Snapshot = {
  id: string;
  agent_id: string;
  hostname: string;
  time: number;
  // Alle Dateien oder Platten, unkomprimiert
  bytes: number;
  // Was dafür neu auf das Speicherziel kam. Fehlt, wenn ein Backup mehrere VMs
  // enthält und nur eine davon gemeint ist
  new_bytes?: number;
  plan_id?: number;
  plan_name: string;
  storage_id?: number;
  kind: string;
  keep?: boolean;
  note?: string;
  verified?: number;
  verify_ok?: boolean;
  verify_msg?: string;
  // Vorher löscht niemand diese Sicherung
  locked_until?: number;
  // Woher ein übernommenes Backup stammt, sonst leer
  imported?: string;
  // Name der VM in einem Host-Backup
  volume?: string;
  // Alle VMs in einem Host-Backup
  vms?: string[] | null;
};
export type Plan = {
  id: number;
  name: string;
  kind: string;
  schedule: string;
  paths: string[] | null;
  excludes: string[] | null;
  skip_volumes: string[] | null;
  keep_last: number;
  keep_daily: number;
  keep_weekly: number;
  keep_monthly: number;
  bandwidth_kbps: number;
  use_snapshot: boolean;
  enabled: boolean;
  storage_id: number;
  targets: string[] | null;
  // Nur in der Demo, im Server noch nicht vorhanden
  extra?: PlanExtra;
};
export type PlanExtra = {
  once?: string;
  after?: number;
  always?: boolean;
  keep_yearly?: number;
  verify?: boolean;
  notify?: "always" | "failure" | "never";
  before?: string;
  behind?: string;
  from?: string;
  until?: string;
};
export type PlanRow = {
  plan: Plan;
  agents: number;
  guests: number;
  next: number | string;
};
export type Restore = {
  id: number;
  job_id: number;
  time: number;
  type: string;
  user: string;
  source: string;
  snapshot_time: number;
  target_host: string;
  message: string;
  source_os?: string;
  report?: {
    environment?: string;
    target?: string;
    items?: string[];
    bytes?: number;
    hardware?: Hardware;
    host?: { name?: string; kind?: string };
    first_boot?: {
      time: number;
      hostname?: string;
      environment?: string;
      hardware?: Hardware;
      guessed?: boolean;
    };
  };
  source_info?: {
    hardware?: Hardware;
    host?: { name?: string; kind?: string };
    current?: boolean;
  } | null;
};
export type Hardware = {
  manufacturer?: string;
  model?: string;
  serial?: string;
  cpu?: string;
  memory?: number;
  firmware?: string;
  disks?: { name?: string; model?: string; serial?: string; size?: number }[];
};
export type Day = { day: string; ok: number; failed: number };
export type Sample = {
  at: number;
  cpu_percent: number;
  ram_used_bytes: number;
  ram_total_bytes: number;
  tx_bytes_per_second: number;
  rx_bytes_per_second: number;
  // Ältere Server melden die Festplatten nicht
  disk_read_bytes_per_second?: number;
  disk_write_bytes_per_second?: number;
  disk_accesses_per_second?: number;
  disk_percent?: number;
};
export type User = {
  id: number;
  name: string;
  role: string;
  created: number;
  source?: string; // leer = lokales Konto, "ad" = Active Directory
};
export type Audit = {
  time: number;
  user: string;
  action: string;
  detail: string;
};
export type Certificate = {
  host?: string;
  issuer?: string;
  names?: string[];
  expires?: number;
  fingerprint?: string;
};
export type ServerBackup = {
  passphrase_set: boolean;
  time: string;
  last: { time: number; ok: boolean; message: string; size: number } | null;
};
export type Rescue = {
  winpe: boolean;
  winpe_iso: boolean;
  linux: boolean;
  linux_iso: boolean;
  can_build: boolean;
  built?: { agent?: string } | null;
  linux_built?: { agent?: string } | null;
  agent_win?: string;
  agent_linux?: string;
};
export type Request = {
  id: number;
  kind: "snapshot" | "agent" | "approval_off";
  title: string;
  user: string;
  own: boolean;
  time: number;
  // gone: eine Aufbewahrungsregel war schneller
  state: "open" | "approved" | "rejected" | "withdrawn" | "gone";
  by?: string;
  snapshot_id?: string;
};
// Systeme, die einen Blick brauchen
export type Notice = { id: string; hostname: string } & (
  | {
      kind: "replaces";
      other: { hostname: string; last_seen: number; snapshots: number };
    }
  | {
      kind: "clone";
      time: number;
      hardware?: string;
      other: { hostname: string };
    }
  | {
      kind: "sid";
      sid: string;
      systems: { id: string; hostname: string; hardware: string }[];
    }
  | { kind: "unsplit"; time: number; ips?: string[] | null }
  | { kind: "vmware_cert"; address: string; thumbprint: string }
);
// Uhr des Servers
export type Clock = {
  now: number;
  zone: string;
  zones: string[];
  ntp?: boolean;
  synchronized?: boolean;
  // Lassen sich die Zeitserver hier einstellen?
  own_servers?: boolean;
  servers?: string[];
  // Von wem die Zeit gerade kommt
  source?: string;
  standard?: string;
  error?: string;
};
// Bereiche, die nur bestimmte Seiten brauchen und dort nachgeladen werden
export type Extra = {
  history?: Job[];
  snapshots?: Snapshot[];
  days?: Day[];
  zone?: string;
  users?: User[];
  audit?: Audit[];
  // Zeitpunkt des letzten vollen Abrufs
  stamp?: number;
  settings?: Record<string, string>;
  certificate?: Certificate;
  backup?: ServerBackup;
  rescue?: Rescue;
  requests?: Request[];
  notices?: Notice[];
};
export type Data = Extra & {
  agents: Agent[];
  deleted?: Agent[];
  jobs: Job[];
  // Der jüngste Vorgang, auch wenn er fertig ist
  latest?: Job;
  stores: Volume[];
  plans: PlanRow[];
  summary: {
    snapshots: number;
    storage_used_bytes?: number;
    systems_total?: number;
    last_backup_finished?: number | null;
    server_name?: string;
    ok24?: number;
    failed24?: number;
    // Zeitpunkt des jüngsten Fehlschlags
    last_failed?: number | null;
    problems?: { id: string; hostname: string; last_backup: number }[] | null;
    stale_days?: number;
    laptop_days?: number;
    warnings?: string[] | null;
    recent?: Job[] | null;
  };
  metrics: Sample[];
  last: number;
  user: {
    name: string;
    role: string;
    version: string;
    source?: string;
    delete_approval?: boolean;
    // Eingeschaltet, aber es gibt noch keinen zweiten Administrator
    approval_waits?: boolean;
  };
};
// Einzelheiten zu einem System, werden erst mit dem Detailfenster geladen
export type Detail = {
  model?: string;
  serial?: string;
  cpu?: string;
  memory?: number;
  firmware?: string;
  disks: { name: string; size: number; used?: number }[];
  macs: string[];
  clones?: {
    clone_of?: { id: string; hostname: string; hardware?: string };
    clones?: { id: string; hostname: string; hardware?: string }[];
  } | null;
  enrolled?: number;
  snapshots: Snapshot[];
  jobs: Job[];
  plans: string[];
};
export type Target = {
  agent_id: string;
  // ESXi-Host, wenn das Ziel über ein vCenter läuft
  node?: string;
  hostname: string;
  online: boolean;
  target: {
    kind: string;
    cluster?: string;
    image_vm?: boolean;
    switches?: string[];
    bridges?: string[];
    storages?: { name: string; type: string; free: number; ssd?: boolean }[];
    csvs?: { id: string; path: string; free: number }[];
    memory?: number;
    memory_max?: number;
  };
};
export type Entry = {
  name: string;
  path: string;
  type: string;
  size: number;
  mtime: number;
};
export const now = () => Math.floor(Date.now() / 1000);
export const number = (x: number, digits = 2) =>
  x.toLocaleString("de-DE", { maximumFractionDigits: digits });
export const size = (n?: number, digits = 1) => {
  if (n == null || !Number.isFinite(n) || n < 0) return "–";
  const i = Math.min(4, Math.floor(Math.log10(Math.max(1, n)) / 3));
  const value = n / 1000 ** i;
  return (
    number(value, value < 100 ? digits : 0) +
    " " +
    ["B", "KB", "MB", "GB", "TB"][i]
  );
};
// Arbeitsspeicher wird wie üblich in Schritten von 1024 angegeben
export const gigabytes = (n: number) => n / 1024 ** 3;
export const date = (n?: number | null) => {
  if (!n) return "–";
  const d = new Date(n * 1000);
  return (
    (d.toDateString() === new Date().toDateString()
      ? "Heute"
      : d.toLocaleDateString("de-DE", {
          day: "2-digit",
          month: "2-digit",
          year: "numeric",
        })) +
    ", " +
    d.toLocaleTimeString("de-DE", { hour: "2-digit", minute: "2-digit" }) +
    " Uhr"
  );
};
// Im Satz: „vom 30.12.2026, 14:32 Uhr“, aber „von heute, 14:32 Uhr“
export const from = (n?: number | null) =>
  ("vom " + date(n)).replace("vom Heute", "von heute");
// Zeitabstand in Worten, das genaue Datum steht daneben als Hinweis
export const ago = (n: number) => {
  const m = Math.floor((now() - n) / 60);
  if (m < 1) return "gerade eben";
  if (m < 60) return "vor " + m + " Min.";
  if (m < 48 * 60) return "vor " + Math.floor(m / 60) + " Std.";
  return "vor " + Math.floor(m / 1440) + " Tagen";
};
export const duration = (s?: number) => {
  if (s == null || !Number.isFinite(s) || s < 0) return "–";
  if (s < 60) return Math.round(s) + " s";
  const m = Math.round(s / 60);
  return m < 60
    ? m + " Min."
    : Math.floor(m / 60) + " Std. " + (m % 60) + " Min.";
};
// Betriebsstunden in der größten Einheit, die noch etwas aussagt
export const uptime = (hours: number) => {
  const days = hours / 24;
  const text = (n: number, one: string, many: string, digits = 0) => {
    const s = n.toLocaleString("de-DE", { maximumFractionDigits: digits });
    return s + " " + (s === "1" ? one : many);
  };
  if (days < 2) return text(hours, "Stunde", "Stunden");
  if (days < 61) return text(days, "Tag", "Tage");
  if (days < 730) return text(days / 30.44, "Monat", "Monate");
  return text(days / 365.25, "Jahr", "Jahre", 1);
};
export const used = (v: Volume) =>
  !v.online || !(v.total > 0 && v.free >= 0 && v.free <= v.total)
    ? null
    : v.total - v.free;
export const share = (v: Volume) => {
  const u = used(v);
  return u === null ? null : Math.round((100 * u) / v.total);
};
// Ohne eigene Schwelle warnt die Oberfläche ab 85 % Belegung
export const warnAt = (v: Volume) => v.warn ?? 85;
export const isActive = (j: Job) =>
  ["running", "waiting", "queued", "paused"].includes(j.status);
export const titles: Record<string, string> = {
  backup: "Backup",
  restore_files: "Dateien wiederherstellen",
  restore_image: "System wiederherstellen",
  restore_vm: "VM wiederherstellen",
  verify: "Integritätsprüfung",
  storage_move: "Backups verschieben",
  storage_clean: "Speicher bereinigen",
  storage_check: "Speicher prüfen",
  export_file: "Backup exportieren",
  import_file: "Exportdatei importieren",
  update: "Agent-Update",
  uninstall: "Agent entfernen",
  test_vm: "Starttest",
  rescue_build: "Rettungssystem bauen",
  import_image: "Import",
  acronis_scan: "Import durchsuchen",
  vmware_attach: "VMware verbinden",
  vmware_detach: "VMware trennen",
};
export const title = (j: { type: string; title?: string }) =>
  j.title || titles[j.type] || j.type;
export const model = (h?: Hardware) =>
  h?.model?.startsWith(h.manufacturer ?? "")
    ? h.model
    : [h?.manufacturer, h?.model].filter(Boolean).join(" ");
// Das Rettungssystem auf dem Server, wenn es älter ist als der Agent dort und
// sich beim Start nicht selbst aktualisiert.
// Zu 0.8.0+rc9 ist 0.8.0 neuer, deshalb das z
export function oldRescue(r: Rescue | undefined, windows: boolean) {
  const has = (windows ? r?.built : r?.linux_built)?.agent;
  const now = windows ? r?.agent_win : r?.agent_linux;
  const key = (v: string) => (v.includes("+") ? v : v + "z");
  const older = (a: string, b: string) =>
    key(a).localeCompare(key(b), "en", { numeric: true }) < 0;
  return has && now && older(has, now) && older(has, "0.8.0+rc11")
    ? { has, now }
    : undefined;
}
export const machine = (j: Job) => j.snapshot_host || j.hostname;
export const roles: Record<string, string> = {
  super: "Superadministrator",
  admin: "Administrator",
  operator: "Backup-Operator",
  restore: "Restore-Operator",
  viewer: "Auditor",
};
export const kinds: Record<string, string> = {
  image: "Vollbackup",
  files: "Dateien",
  vm: "VM",
  local: "Lokal",
  disk: "Festplatten",
  iscsi: "iSCSI",
  smb: "SMB/CIFS",
  nfs: "NFS",
};
// Ziel eines Auftrags: ein Agent oder ein Gast über seinen Host
export const targetOf = (a: Agent) =>
  a.parentId ? "vm:" + a.parentId + ":" + (a.vmId ?? a.id) : "agent:" + a.id;
export type VmwareHost = {
  id: string;
  name: string;
  host: string;
  user: string;
  proxy: string;
  // Zertifikat, das noch niemand bestätigt hat
  unconfirmed?: string;
  attach_status?: string;
  attach_message?: string;
};
// Aufträge, die dieses System sichern
export function plansOf(d: Data, a: Agent): Plan[] {
  const host = a.parentId
    ? d.agents.find((h) => h.id === a.parentId)
    : undefined;
  const self = host ?? a;
  return d.plans
    .map((p) => p.plan)
    .filter((p) => {
      const t = p.targets ?? [];
      const direct =
        t.includes("all") ||
        t.includes("agent:" + self.id) ||
        (!!self.group && t.includes("group:" + self.group));
      if (!a.parentId) return direct;
      return p.kind === "vm"
        ? direct && (!p.paths?.length || p.paths.includes(a.hostname))
        : t.includes(targetOf(a)) || t.includes("vm:" + a.parentId + ":*");
    });
}
export const storeOf = (d: Data, id?: number) =>
  d.stores.find((s) => (id ? s.id === id : s.is_default)) ??
  (id ? undefined : d.stores[0]);
export const planOf = (d: Data, id?: number) =>
  id ? d.plans.find((p) => p.plan.id === id)?.plan : undefined;
export function csv(name: string, rows: (string | number)[][]) {
  // Formeln entschärfen, damit Tabellenprogramme sie nicht ausführen
  const cell = (v: string | number) => {
    const s = String(v);
    return '"' + (/^[=+\-@\t]/.test(s) ? "'" + s : s).replace(/"/g, '""') + '"';
  };
  save(
    name,
    "\ufeff" + rows.map((r) => r.map(cell).join(";")).join("\r\n"),
    "text/csv;charset=utf-8",
  );
}
export function save(name: string, text: string, type = "application/json") {
  const url = URL.createObjectURL(new Blob([text], { type }));
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 5000);
}
// Name in Auswahllisten. Heißen mehrere Systeme gleich, steht dabei, was sie
// unterscheidet: Host oder Adresse, notfalls der letzte Kontakt
export function distinct(a: Agent, all: Agent[]) {
  const twins = all.filter((x) => x.hostname === a.hostname && x.id !== a.id);
  if (!twins.length) return a.hostname;
  const place = (x: Agent) =>
    x.parentId ? all.find((h) => h.id === x.parentId)?.hostname : x.ips?.[0];
  const own = place(a);
  const parts = [a.hostname, own];
  if ((!own || twins.some((x) => place(x) === own)) && a.last_seen)
    parts.push("zuletzt " + date(a.last_seen).replace("Heute", "heute"));
  return parts.filter(Boolean).join(" · ");
}
export const byName = new Intl.Collator("de", { numeric: true }).compare;
