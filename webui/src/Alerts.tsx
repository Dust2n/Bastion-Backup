import { date, now, number, share, warnAt, type Data } from "./model";
import { isOffline } from "./inventory";
import type { Tone } from "./ui";
import { adminTabs } from "./Admin";

type Alert = {
  id: string;
  tone: Tone;
  text: string;
  detail?: string;
  page: [string, string?];
};
// Meldungen ergeben sich aus dem aktuellen Zustand und verschwinden mit der Ursache
export function alerts(d: Data): Alert[] {
  const list: Alert[] = [];
  const s = d.summary;
  if (s.failed24)
    list.push({
      id: "failed",
      tone: "bad",
      text:
        number(s.failed24) +
        (s.failed24 === 1
          ? " Backup fehlgeschlagen"
          : " Backups fehlgeschlagen"),
      detail: "In den letzten 24 Stunden",
      page: ["Aktivitäten", "Verlauf"],
    });
  for (const v of d.stores) {
    const p = share(v);
    if (!v.online)
      list.push({
        id: "s" + v.id,
        tone: "bad",
        text: v.name + " ist nicht erreichbar",
        detail: v.error,
        page: ["Speicher"],
      });
    else if (p !== null && p >= warnAt(v))
      list.push({
        id: "s" + v.id,
        tone: "warn",
        text: v.name + " ist fast voll",
        page: ["Speicher"],
      });
  }
  // Viele Systeme ergeben eine Zeile, die Liste dazu steht unter „Systeme“
  const stale = s.problems ?? [];
  const never = stale.filter((p) => !p.last_backup).length;
  if (stale.length)
    list.push({
      id: "stale",
      tone: "warn",
      text:
        stale.length === 1
          ? stale[0].hostname + " ohne aktuelles Backup"
          : number(stale.length) + " Systeme ohne aktuelles Backup",
      detail:
        never === stale.length
          ? "Noch nie gesichert"
          : stale.length === 1
            ? "Zuletzt " + date(stale[0].last_backup)
            : never
              ? number(never) + " davon noch nie gesichert"
              : undefined,
      page: ["Systeme", "Backup überfällig"],
    });
  const lost = d.agents.filter((a) => a.laptop && isOffline(a));
  if (lost.length)
    list.push({
      id: "laptops",
      tone: "warn",
      text:
        lost.length === 1
          ? lost[0].hostname + " war lange nicht verbunden"
          : number(lost.length) + " Laptops waren lange nicht verbunden",
      detail:
        lost.length === 1
          ? "Zuletzt " + date(lost[0].last_seen!)
          : s.laptop_days === 1
            ? "Länger als einen Tag"
            : `Länger als ${s.laptop_days ?? 14} Tage`,
      page: ["Systeme", "Offline"],
    });
  for (const text of s.warnings ?? [])
    list.push({
      id: text,
      tone: "warn",
      text,
      // Der Text nennt den Reiter, in dem es weitergeht
      page: [
        "Verwaltung",
        adminTabs.find((t) => text.includes("Verwaltung → " + t)),
      ],
    });
  const c = d.certificate;
  if (c?.expires && c.expires - now() < 30 * 86400)
    list.push({
      id: "certificate",
      tone: c.expires < now() ? "bad" : "warn",
      text:
        c.expires < now()
          ? "Zertifikat der Weboberfläche ist abgelaufen"
          : "Zertifikat der Weboberfläche läuft ab",
      detail: date(c.expires),
      page: ["Verwaltung", "Zertifikate"],
    });
  const open = d.requests?.filter((r) => r.state === "open").length;
  if (open)
    list.push({
      id: "requests",
      tone: "warn",
      text:
        open === 1
          ? "Ein Löschantrag wartet auf Freigabe"
          : open + " Löschanträge warten auf Freigabe",
      page: ["Verwaltung", "Freigaben"],
    });
  const certs = (d.notices ?? []).filter((n) => n.kind === "vmware_cert");
  for (const n of certs)
    list.push({
      id: "n" + n.id,
      tone: "warn",
      text: `Zertifikat von ${n.hostname} bestätigen`,
      page: ["Systeme"],
    });
  const offline = d.agents.filter(
    (a) => isOffline(a) && !a.laptop && !certs.some((n) => n.id === a.id),
  ).length;
  if (offline)
    list.push({
      id: "offline",
      tone: "off",
      text:
        offline === 1
          ? "Ein System ist offline"
          : offline + " Systeme sind offline",
      page: ["Systeme", "Offline"],
    });
  return list;
}
