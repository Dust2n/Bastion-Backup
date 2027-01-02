// Verlauf und Protokolle. Im Betrieb sucht, filtert und sortiert der Server,
// in der Demo geschieht dasselbe hier.
import { request, server } from "./api";
import {
  byName,
  isActive,
  machine,
  model,
  title,
  titles,
  type Data,
  type Job,
  type Restore,
} from "./model";
import type { Found, Range, Sort } from "./ui";

// Der Server liefert höchstens so viele Einträge auf einmal
const most = 5000;
/** Alle Einträge, zum Exportieren. */
export async function all<T>(
  load: (range: Range) => Promise<Found<T>>,
  id: (entry: T) => string | number,
  q = "",
) {
  // Kommt währenddessen etwas dazu, erscheint ein Eintrag zweimal
  const list = new Map<string | number, T>();
  for (let offset = 0; ; offset += most) {
    const f = await load({ q: q.trim(), offset, limit: most });
    for (const e of f.entries) list.set(id(e), e);
    if (offset + most >= f.total) return [...list.values()];
  }
}
const order = (sort: Sort, names: Record<string, string>) =>
  (sort.sign < 0 ? "-" : "") + names[sort.head];
const address = (range: Range, more: Record<string, string>) =>
  new URLSearchParams(
    Object.entries({
      ...more,
      q: range.q,
      offset: String(range.offset),
      limit: String(range.limit),
    }).filter(([, v]) => v),
  );
const cut = <T>(list: T[], { offset, limit }: Range): Found<T> => ({
  total: list.length,
  entries: list.slice(offset, offset + limit),
});

// ---------- Verlauf ----------

export const label = (j: Job) => j.plan_name || title(j);
export const route = (r?: Restore) =>
  r
    ? [
        r.source + " → " + r.target_host,
        r.type !== "restore_files" && model(r.report?.hardware),
      ]
        .filter(Boolean)
        .join(" · ")
    : "";
export const kindsOf: Record<string, string[]> = {
  Backups: ["backup"],
  Wiederherstellungen: ["restore_files", "restore_image", "restore_vm"],
  Prüfungen: ["verify", "test_vm", "storage_check"],
};
export const start = (j: Job) => j.started || j.created || 0;
export async function findJobs(
  d: Data,
  { kind, state, sort }: { kind: string; state: string; sort: Sort },
  range: Range,
): Promise<Found<Job>> {
  const q = range.q.toLowerCase();
  if (server)
    return request(
      "jobs?" +
        address(range, {
          type: kindsOf[kind]?.join() ?? "",
          status: state,
          // Die Namen der Vorgangsarten kennt nur die Oberfläche
          also: q
            ? Object.keys(titles)
                .filter((t) => titles[t].toLowerCase().includes(q))
                .join()
            : "",
          sort: order(sort, {
            System: "name",
            Ergebnis: "status",
            Start: "time",
          }),
        }),
    );
  return cut(
    (d.history ?? [])
      .filter(
        (j) =>
          !isActive(j) &&
          (!state || j.status === state) &&
          (!kind || kindsOf[kind].includes(j.type)) &&
          [machine(j), label(j), route(j.restore)]
            .join(" ")
            .toLowerCase()
            .includes(q),
      )
      .sort(
        (a, b) =>
          sort.sign *
            (sort.head === "System"
              ? byName(machine(a), machine(b))
              : sort.head === "Ergebnis"
                ? byName(a.status, b.status)
                : start(a) - start(b)) || start(b) - start(a),
      ),
    range,
  );
}

// ---------- Protokolle ----------

// Kategorie und Klartext zu den Aktionen im Protokoll des Servers
const events: Record<string, [string, string]> = {
  login: ["Anmeldung", "Angemeldet"],
  login_failed: ["Anmeldung", "Anmeldung fehlgeschlagen"],
  rescue_login: ["Anmeldung", "Am Rettungssystem angemeldet"],
  rescue_login_failed: [
    "Anmeldung",
    "Anmeldung am Rettungssystem fehlgeschlagen",
  ],
  rescue_backup: ["Backup", "Im Rettungssystem gesichert"],
  password_change: ["Benutzer", "Passwort geändert"],
  user_create: ["Benutzer", "Benutzer angelegt"],
  user_role: ["Benutzer", "Rolle geändert"],
  user_delete: ["Benutzer", "Benutzer entfernt"],
  vm_moved: ["System", "VM umgezogen"],
  backup_now: ["Backup", "Backup gestartet"],
  backup_retry: ["Backup", "Backup wiederholt"],
  job_cancel: ["Backup", "Vorgang abgebrochen"],
  job_pause: ["Backup", "Vorgang pausiert"],
  job_resume: ["Backup", "Vorgang fortgesetzt"],
  job_limit: ["Backup", "Bandbreite geändert"],
  plan_save: ["Auftrag", "Auftrag gespeichert"],
  plan_run: ["Auftrag", "Auftrag gestartet"],
  plan_move: ["Auftrag", "Backups verschoben"],
  plan_delete: ["Auftrag", "Auftrag gelöscht"],
  iscsi_connect: ["Speicher", "iSCSI-Ziel verbunden"],
  iscsi_disconnect: ["Speicher", "iSCSI-Ziel getrennt"],
  storage_create: ["Speicher", "Speicherziel angelegt"],
  storage_update: ["Speicher", "Speicherziel geändert"],
  storage_delete: ["Speicher", "Speicherziel entfernt"],
  snapshot_delete: ["Backup", "Backup gelöscht"],
  snapshot_delete_request: ["Backup", "Löschung beantragt"],
  snapshot_delete_approved: ["Backup", "Löschung genehmigt"],
  snapshot_delete_denied: ["Backup", "Löschung abgelehnt"],
  snapshot_delete_withdrawn: ["Backup", "Löschantrag zurückgezogen"],
  agent_delete_request: ["Backup", "Löschung beantragt"],
  agent_delete_approved: ["Backup", "Löschung genehmigt"],
  agent_delete_denied: ["Backup", "Löschung abgelehnt"],
  agent_delete_withdrawn: ["Backup", "Löschantrag zurückgezogen"],
  approval_off_delete_request: [
    "Verwaltung",
    "Abschalten der Freigabe beantragt",
  ],
  approval_off_delete_approved: ["Verwaltung", "Freigabe abgeschaltet"],
  approval_off_delete_denied: [
    "Verwaltung",
    "Abschalten der Freigabe abgelehnt",
  ],
  approval_off_delete_withdrawn: ["Verwaltung", "Antrag zurückgezogen"],
  clock: ["Verwaltung", "Uhrzeit eingestellt"],
  diagnose: ["Verwaltung", "Diagnosedaten heruntergeladen"],
  snapshot_export: ["Backup", "Backup exportiert"],
  snapshot_verify: ["Backup", "Prüfung gestartet"],
  snapshot_damaged: ["Backup", "Beschädigtes Backup gefunden"],
  verify: ["Backup", "Backup geprüft"],
  download: ["Wiederherstellung", "Datei heruntergeladen"],
  restore_files: ["Wiederherstellung", "Dateien wiederhergestellt"],
  restore_image: ["Wiederherstellung", "System wiederhergestellt"],
  restore_vm: ["Wiederherstellung", "VM wiederhergestellt"],
  restore_done: ["Wiederherstellung", "Wiederherstellung abgeschlossen"],
  restore_first_boot: [
    "Wiederherstellung",
    "Erster Start nach Wiederherstellung",
  ],
  test_vm: ["Wiederherstellung", "Starttest"],
  enroll: ["System", "Agent angebunden"],
  enroll_rejected: ["System", "Anbindung abgelehnt"],
  token_create: ["System", "Installationscode erstellt"],
  agent_update: ["System", "Agent aktualisiert"],
  agent_uninstall: ["System", "Agent deinstalliert"],
  agent_delete: ["System", "System entfernt"],
  agent_removed: ["System", "System entfernt"],
  agent_replaced: ["System", "System ersetzt"],
  agent_group: ["System", "Gruppe geändert"],
  agent_clone: ["System", "Geklontes System erkannt"],
  machine_type: ["System", "Geräteart geändert"],
  hardware_changed: ["System", "Hardware geändert"],
  vmware: ["System", "VMware-Anbindung geändert"],
  settings: ["Verwaltung", "Einstellungen geändert"],
  web_certificate: ["Verwaltung", "Zertifikat geändert"],
  server_backup: ["Verwaltung", "Server gesichert"],
  server_backup_download: ["Verwaltung", "Server-Backup heruntergeladen"],
  server_backup_passphrase: ["Verwaltung", "Passphrase geändert"],
  gc: ["Verwaltung", "Speicher bereinigt"],
  scrub: ["Verwaltung", "Speicher geprüft"],
  rescue_build: ["Verwaltung", "Rettungssystem gebaut"],
  server_update_upload: ["Verwaltung", "Server-Update hochgeladen"],
  server_update: ["Verwaltung", "Server-Update gestartet"],
  version: ["Verwaltung", "Serverversion geändert"],
};
const other = "Sonstiges";
export const categories = [
  ...new Set(Object.values(events).map(([category]) => category)),
]
  .sort(byName)
  .concat(other);
const severe = ["failed", "rejected", "damaged", "clone"];
const isSevere = (action: string) => severe.some((w) => action.includes(w));
// Gescheiterte Vorgänge führt der Server im Protokoll als job:<Art>
const jobCategory = (type: string) =>
  type.startsWith("restore")
    ? "Wiederherstellung"
    : type === "backup"
      ? "Backup"
      : "System";
const jobEvent = (j: { type: string; title?: string }) =>
  title(j) + " fehlgeschlagen";
const jobsIn: Record<string, string[]> = {
  Wiederherstellung: ["job:restore*"],
  Backup: ["job:backup"],
  System: ["job:*", "!job:restore*", "!job:backup"],
};
// Muster für den Server: * steht für beliebigen Text, ! schließt aus
function actions(category: string, bad: boolean) {
  const words = bad ? severe.map((w) => "*" + w + "*") : [];
  if (!category) return bad ? [...words, "job:*"] : [];
  if (category === other)
    return [...words, "!job:*", ...Object.keys(events).map((a) => "!" + a)];
  const known = Object.keys(events).filter(
    (a) => events[a][0] === category && (!bad || isSevere(a)),
  );
  const list = [...known, ...(jobsIn[category] ?? [])];
  // Ohne Muster kämen alle Einträge, hier darf es keiner sein
  return list.length ? list : ["-"];
}
export type Log = {
  id: string;
  time: number;
  bad: boolean;
  category: string;
  event: string;
  detail: string;
  user: string;
  job?: Job;
};
type Entry = {
  id?: number;
  time?: number;
  user?: string;
  action?: string;
  detail?: string;
  job?: Job;
};
function readable({ job: j, action = "", ...a }: Entry): Log {
  return j
    ? {
        id: "j" + j.id,
        time: j.finished || start(j),
        bad: true,
        category: jobCategory(j.type),
        event: jobEvent(j),
        detail: machine(j) + (j.message ? ": " + j.message : ""),
        user: j.created_by || "Server",
        job: j,
      }
    : {
        id: "a" + a.id,
        time: a.time ?? 0,
        bad: isSevere(action),
        category: events[action]?.[0] ?? other,
        event: events[action]?.[1] ?? action,
        detail: a.detail ?? "",
        user: a.user ?? "",
      };
}
export async function findLogs(
  d: Data,
  { category, bad, sort }: { category: string; bad: boolean; sort: Sort },
  range: Range,
): Promise<Found<Log>> {
  const q = range.q.toLowerCase();
  const hit = (...words: string[]) => words.join(" ").toLowerCase().includes(q);
  if (server) {
    const f = await request<Found<Entry>>(
      "audit?" +
        address(range, {
          action: actions(category, bad).join(),
          // Klartext und Kategorie kennt nur die Oberfläche
          also: q
            ? [
                ...Object.keys(events).filter((a) => hit(...events[a])),
                ...Object.keys(titles)
                  .filter((type) => hit(jobEvent({ type }), jobCategory(type)))
                  .map((type) => "job:" + type),
              ].join()
            : "",
          sort: order(sort, { Zeit: "time", Benutzer: "name" }),
        }),
    );
    return { total: f.total, entries: f.entries.map(readable) };
  }
  return cut(
    [
      ...(d.audit ?? []).map((a, i) => readable({ ...a, id: i })),
      ...(d.history ?? [])
        .filter((j) => j.status === "failed")
        .map((job) => readable({ job })),
    ]
      .filter(
        (x) =>
          (!category || x.category === category) &&
          (!bad || x.bad) &&
          hit(x.event, x.detail, x.user, x.category),
      )
      .sort(
        (a, b) =>
          sort.sign *
            (sort.head === "Benutzer"
              ? byName(a.user, b.user)
              : a.time - b.time) || b.time - a.time,
      ),
    range,
  );
}
