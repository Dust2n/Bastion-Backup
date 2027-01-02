import { useEffect, useState, type ReactNode } from "react";
import { Download, Trash2, UserCog } from "lucide-react";
import { allowed, server } from "./api";
import ServerUpdate from "./ServerUpdate";
import Todo from "./Todo";
import { useApp, useGuard, useQuick, useRun } from "./app";
import { all, categories, findLogs, type Log } from "./lists";
import {
  csv,
  date,
  now,
  number,
  roles,
  type User,
  size,
  type Certificate,
  type Clock,
  type Request,
} from "./model";
import {
  Check,
  Facts,
  Field,
  Form,
  List,
  Menu,
  Missing,
  Modal,
  Note,
  State,
  Tabs,
  Two,
  useSaved,
  useSort,
} from "./ui";

export const adminTabs = [
  "Allgemein",
  "Zu erledigen",
  "Benutzer",
  "Freigaben",
  "Protokolle",
  "Benachrichtigungen",
  // Der Server kann sein Netzwerk noch nicht selbst einstellen
  ...(server ? [] : ["Netzwerk"]),
  "Zertifikate",
  "Updates und Wartung",
];
export default function Admin({ tab }: { tab: string }) {
  const { go, can } = useApp();
  const tabs = can("admin") ? adminTabs : adminTabs.slice(0, 2);
  const Page =
    {
      "Zu erledigen": Todo,
      Benutzer: Users,
      Freigaben: Requests,
      Protokolle: Logs,
      Benachrichtigungen: Mail,
      Netzwerk: Network,
      Zertifikate: Certificates,
      "Updates und Wartung": Maintenance,
    }[tabs.includes(tab) ? tab : ""] ?? null;
  return (
    <section className="panel list areas">
      <Tabs
        tabs={tabs}
        tab={Page ? tab : tabs[0]}
        go={(t) => go("Verwaltung", t, true)}
      />
      <div className="area">{Page ? <Page key={tab} /> : <General />}</div>
    </section>
  );
}
type Setting = {
  key: string;
  label: string;
  hint?: string;
  type?: "text" | "number" | "time" | "email" | "check" | "password" | "mbit";
  fallback?: string;
  min?: number;
  max?: number;
};
// Sendet nur geänderte Werte, damit andere Einstellungen unberührt bleiben
function Settings({
  fields,
  extra,
  label = "Speichern",
  ask,
}: {
  fields: Setting[];
  extra?: ReactNode;
  label?: string;
  ask?: string;
}) {
  const { d, act, open } = useApp();
  const { busy, error, run } = useRun();
  const [draft, edit] = useState<Record<string, string>>({});
  const saved = useSaved();
  const shown = (f: Setting) => {
    const v = d.settings?.[f.key] || f.fallback || "";
    return f.type === "mbit" ? String(Math.round((+v * 8.192) / 1000)) : v;
  };
  const changed = fields.filter(
    (f) => draft[f.key] !== undefined && draft[f.key] !== shown(f),
  );
  useGuard(() => changed.length > 0, "page");
  if (!d.settings) return <p>Wird geladen …</p>;
  const done = () => {
    edit({});
    saved();
  };
  const store = () =>
    act.settings(
      Object.fromEntries(
        changed.map((f) => [
          f.key,
          f.type === "mbit"
            ? String(Math.round((+draft[f.key] * 1000) / 8.192))
            : draft[f.key].trim(),
        ]),
      ),
    );
  return (
    <form
      className="settings"
      onSubmit={(e) => {
        e.preventDefault();
        if (ask)
          open({
            name: "confirm",
            title: label,
            text: ask,
            label,
            run: async () => {
              const text = await store();
              done();
              return text;
            },
          });
        else void run(store, done);
      }}
    >
      <div className="grid">
        {fields.map((f) => {
          const value = draft[f.key] ?? shown(f);
          const set = (v: string) => edit({ ...draft, [f.key]: v });
          return f.type === "check" ? (
            <Check
              key={f.key}
              checked={value === "1"}
              onChange={(e) => set(e.target.checked ? "1" : "0")}
            >
              {f.label}
            </Check>
          ) : (
            <Field key={f.key} label={f.label} hint={f.hint}>
              <input
                type={f.type === "mbit" ? "number" : (f.type ?? "text")}
                min={f.min ?? 0}
                max={f.max}
                value={value}
                autoComplete={f.type === "password" ? "new-password" : "off"}
                onChange={(e) => set(e.target.value)}
              />
            </Field>
          );
        })}
      </div>
      {error && <Note tone="bad">{error}</Note>}
      <div className="actions left">
        <button className="primary" disabled={!changed.length || busy}>
          {label}
        </button>
        {extra}
      </div>
    </form>
  );
}
function Work({
  label,
  run: action,
  disabled,
}: {
  label: string;
  run: () => Promise<string | void>;
  disabled?: boolean;
}) {
  const { notify } = useApp();
  const { busy, run } = useRun();
  return (
    <button
      type="button"
      disabled={busy || disabled}
      onClick={() =>
        void run(async () => {
          try {
            return await action();
          } catch (e) {
            notify((e as Error).message);
          }
        })
      }
    >
      {busy ? "Bitte warten" : label}
    </button>
  );
}
const Block = ({ title, children }: { title: string; children: ReactNode }) => (
  <section className="block">
    <h3>{title}</h3>
    {children}
  </section>
);
function ServerClock() {
  const { act, can } = useApp();
  const { busy, error, run } = useRun();
  const [c, know] = useState<Clock>(),
    [failed, fail] = useState(""),
    [draft, edit] = useState<Partial<ReturnType<typeof stored>>>({});
  const read = () => act.clock().then(know, (e: Error) => fail(e.message));
  useEffect(() => {
    void read();
    const id = setInterval(() => void read(), 10000);
    return () => clearInterval(id);
  }, []);
  const stored = (c?: Clock) => ({
    zone: c?.zone ?? "",
    ntp: c?.ntp ?? true,
    servers: (c?.servers ?? []).join(" "),
    time: "",
  });
  const old = stored(c),
    now = { ...old, ...draft };
  const changed = (Object.keys(old) as (keyof typeof old)[]).some(
    (k) => now[k] !== old[k],
  );
  useGuard(() => changed, "page");
  if (!c)
    return (
      <Block title="Uhrzeit">
        {failed ? <Note tone="bad">{failed}</Note> : <p>Wird geladen …</p>}
      </Block>
    );
  const time = new Date(c.now * 1000).toLocaleString("de-DE", {
    dateStyle: "medium",
    timeStyle: "short",
    ...(c.zone ? { timeZone: c.zone } : {}),
  });
  return (
    <Block title="Uhrzeit">
      <Facts
        rows={[
          ["Uhrzeit des Servers", time],
          ["Zeitzone", c.zone || "Unbekannt"],
          [
            "Abgleich",
            c.error ? (
              "Unbekannt"
            ) : !c.ntp ? (
              <State tone="off">Aus</State>
            ) : c.synchronized ? (
              <State tone="ok">
                {c.source ? "Abgeglichen mit " + c.source : "Abgeglichen"}
              </State>
            ) : (
              <State tone="warn">Noch nicht abgeglichen</State>
            ),
          ],
        ]}
      />
      {c.error && (
        <Note>
          Hier lässt sich die Uhr nicht einstellen, das geht nur im
          Betriebssystem. {c.error}
        </Note>
      )}
      {!c.error && can("super") && (
        <form
          className="settings"
          onSubmit={(e) => {
            e.preventDefault();
            void run(
              () =>
                act.setClock({
                  zone: now.zone,
                  ntp: now.ntp,
                  servers: now.servers.split(/[\s,;]+/).filter(Boolean),
                  time: now.ntp ? "" : now.time,
                }),
              () => {
                edit({});
                void read();
              },
            );
          }}
        >
          <div className="grid">
            <Field label="Zeitzone" hint="Aufträge starten in dieser Zeit.">
              <select
                value={now.zone}
                onChange={(e) => edit({ ...draft, zone: e.target.value })}
              >
                {(c.zones.includes(c.zone)
                  ? c.zones
                  : [c.zone, ...c.zones]
                ).map((z) => (
                  <option key={z}>{z}</option>
                ))}
              </select>
            </Field>
            {now.ntp && c.own_servers && (
              <Field
                label="NTP-Server"
                hint={
                  "Mehrere mit Leerzeichen trennen. Leer: Vorgabe des Betriebssystems" +
                  (c.standard ? ` (${c.standard.split(" ")[0]})` : "")
                }
              >
                <input
                  value={now.servers}
                  spellCheck={false}
                  onChange={(e) => edit({ ...draft, servers: e.target.value })}
                />
              </Field>
            )}
            {!now.ntp && (
              <Field
                label="Datum und Uhrzeit"
                hint="Leer: unverändert. Ein Sprung nach vorn kann Aufträge sofort starten und meldet angemeldete Benutzer ab."
              >
                <input
                  type="datetime-local"
                  value={now.time}
                  onChange={(e) => edit({ ...draft, time: e.target.value })}
                />
              </Field>
            )}
          </div>
          <Check
            checked={now.ntp}
            onChange={(e) => edit({ ...draft, ntp: e.target.checked })}
          >
            Uhrzeit automatisch abgleichen (NTP)
          </Check>
          {now.ntp && !c.own_servers && (
            <Note>
              Die Zeitserver stehen auf diesem Server in den Einstellungen eines
              anderen Dienstes, zum Beispiel chrony.
            </Note>
          )}
          {error && <Note tone="bad">{error}</Note>}
          <div className="actions left">
            <button className="primary" disabled={busy || !changed}>
              Speichern
            </button>
          </div>
        </form>
      )}
    </Block>
  );
}
function General() {
  const { d, can } = useApp();
  return (
    <div className="scroll blocks">
      <Block title="Server">
        <Facts
          rows={[
            ["Name", d.summary.server_name ?? "Backup-Server"],
            ["Version", d.user.version],
            ["Betriebsart", server ? "Server" : "Vorschau mit Beispieldaten"],
          ]}
        />
      </Block>
      {can("admin") && (
        <Block title="Betrieb">
          <Settings
            fields={[
              {
                key: "public_url",
                label: "Adresse für Agenten",
                hint: "Darüber verbinden sich neue Systeme.",
              },
              {
                key: "max_parallel_backups",
                label: "Gleichzeitige Backups",
                type: "number",
                min: 1,
                fallback: "10",
              },
              {
                key: "bandwidth_kbps",
                label: "Bandbreite je System (Mbit/s)",
                type: "mbit",
                hint: "0 = unbegrenzt",
                fallback: "0",
              },
              {
                key: "backup_retries",
                label: "Wiederholungen nach Fehlern",
                type: "number",
                max: 3,
                fallback: "1",
              },
              {
                key: "queue_expire_hours",
                label: "Wartende Vorgänge verwerfen nach (Stunden)",
                type: "number",
                fallback: "24",
              },
              {
                key: "keep_audit_days",
                label: "Protokolle aufbewahren (Tage)",
                type: "number",
                fallback: "730",
              },
              ...(can("super")
                ? [
                    {
                      key: "session_idle_minutes",
                      label: "Abmelden ohne Eingabe nach (Minuten)",
                      hint: "0 = erst nach zwölf Stunden",
                      type: "number" as const,
                      max: 720,
                      fallback: "30",
                    },
                  ]
                : []),
            ]}
          />
        </Block>
      )}
      {can("admin") && <ServerClock />}
      {can("admin") && (
        <Block title="Ausnahmen und Fristen">
          <Settings
            fields={[
              {
                key: "job_stall_minutes",
                label: "Abbruch, wenn ein System nichts mehr meldet (Minuten)",
                hint: "0 = nie",
                type: "number",
                fallback: "30",
              },
              {
                key: "skip_offline_days",
                label: "Systeme überspringen, die offline sind seit (Tage)",
                hint: "Gilt für Aufträge mit Gruppen oder allen Systemen. 0 = nie",
                type: "number",
                fallback: "30",
              },
              {
                key: "keep_jobs_days",
                label: "Beendete Vorgänge aufbewahren (Tage)",
                hint: "0 = immer",
                type: "number",
                fallback: "180",
              },
              {
                key: "rollout_retry_minutes",
                label: "Agent-Verteilung wiederholen alle (Minuten)",
                type: "number",
                fallback: "15",
              },
              {
                key: "rollout_retry_hours",
                label: "Agent-Verteilung wiederholen bis zu (Stunden)",
                hint: "0 = nicht wiederholen",
                type: "number",
                fallback: "24",
              },
            ]}
          />
        </Block>
      )}
    </div>
  );
}
function Users() {
  const { d, act, open, can } = useApp();
  const boss = can("super");
  const last =
    (d.users ?? []).filter((u) => u.role === "super" && !u.source).length < 2;
  return (
    <>
      <List
        heads={["Name", "Rolle", "Anmeldung", "Angelegt", "Aktionen"]}
        find={(q) =>
          (d.users ?? []).filter((u) => u.name.toLowerCase().includes(q))
        }
        tools={
          <>
            <button
              disabled={!boss}
              title={boss ? undefined : "Nur für Superadministratoren"}
              onClick={() => open({ name: "directory" })}
            >
              Active Directory
            </button>
            <button className="primary" onClick={() => open({ name: "user" })}>
              Benutzer anlegen
            </button>
          </>
        }
        row={(u) => (
          <tr key={u.id}>
            <td>
              <b>{u.name}</b>
            </td>
            <td>{roles[u.role] ?? u.role}</td>
            <td>{u.source === "ad" ? "Active Directory" : "Lokal"}</td>
            <td>{date(u.created)}</td>
            <td>
              <Menu
                label={"Aktionen " + u.name}
                items={[
                  boss && {
                    name: "Rolle ändern",
                    icon: UserCog,
                    off:
                      u.name === d.user.name
                        ? "Du bist mit diesem Konto angemeldet"
                        : u.source === "ad" && "Bestimmt die Gruppe im AD",
                    run: () => open({ name: "user", user: u }),
                  },
                  {
                    name: "Entfernen",
                    icon: Trash2,
                    danger: true,
                    off:
                      u.name === d.user.name
                        ? "Du bist mit diesem Konto angemeldet"
                        : !boss && allowed(u.role, "admin")
                          ? "Nur für Superadministratoren"
                          : last &&
                            u.role === "super" &&
                            !u.source &&
                            "Letzter lokaler Superadministrator",
                    run: () =>
                      open({
                        name: "confirm",
                        title: "Benutzer entfernen",
                        text:
                          `${u.name} entfernen? Bestehende Sitzungen enden sofort.` +
                          (u.source === "ad"
                            ? " Solange das Konto in einer der Gruppen ist, kann es sich wieder anmelden."
                            : ""),
                        label: "Entfernen",
                        danger: true,
                        run: () => act.removeUser(u),
                      }),
                  },
                ]}
              />
            </td>
          </tr>
        )}
      />
    </>
  );
}
export function UserDialog({ user }: { user?: User }) {
  const { act, can } = useApp();
  const list = ["viewer", "restore", "operator"].concat(
    can("super") ? ["admin", "super"] : [],
  );
  const rights: Record<string, string> = {
    viewer: "Sieht alles, ändert nichts.",
    restore: "Stellt Dateien, Systeme und VMs wieder her.",
    operator: "Startet Backups und stellt Dateien wieder her.",
    admin: "Verwaltet Aufträge, Speicher und Systeme, gibt Löschungen frei.",
    super:
      "Verwaltet zusätzlich Administratoren, Active Directory und den Löschschutz.",
  };
  const [role, pick] = useState(user?.role ?? "operator");
  return (
    <Modal title={user ? "Rolle von " + user.name : "Benutzer anlegen"}>
      <Form
        label={user ? "Ändern" : "Anlegen"}
        off={role === user?.role}
        submit={(f) =>
          user
            ? act.changeRole(user, role)
            : act.addUser({ name: f.name, password: f.password, role })
        }
      >
        {!user && (
          <>
            <Field label="Name">
              <input name="name" required maxLength={80} autoComplete="off" />
            </Field>
            <Field label="Passwort" hint="Mindestens 10 Zeichen">
              <input
                name="password"
                type="password"
                minLength={10}
                required
                autoComplete="new-password"
              />
            </Field>
          </>
        )}
        <Field label="Rolle" hint={rights[role]}>
          <select value={role} onChange={(e) => pick(e.target.value)}>
            {list.map((r) => (
              <option key={r} value={r}>
                {roles[r]}
              </option>
            ))}
          </select>
        </Field>
        {user && <Note>{user.name} muss sich danach neu anmelden.</Note>}
      </Form>
    </Modal>
  );
}
export function PasswordDialog() {
  const { act } = useApp();
  return (
    <Modal title="Passwort ändern">
      <Form
        label="Ändern"
        submit={async (f) => {
          if (f.password !== f.password2)
            throw Error("Die neuen Passwörter stimmen nicht überein.");
          return act.password(f.old_password, f.password);
        }}
      >
        <Field label="Aktuelles Passwort">
          <input
            name="old_password"
            type="password"
            required
            autoComplete="current-password"
          />
        </Field>
        <Field label="Neues Passwort" hint="Mindestens 10 Zeichen">
          <input
            name="password"
            type="password"
            minLength={10}
            required
            autoComplete="new-password"
          />
        </Field>
        <Field label="Neues Passwort wiederholen">
          <input
            name="password2"
            type="password"
            minLength={10}
            required
            autoComplete="new-password"
          />
        </Field>
      </Form>
    </Modal>
  );
}
const groups: [string, string][] = [
  ["super", "Superadministratoren"],
  ["admin", "Administratoren"],
  ["operator", "Backup-Operatoren"],
  ["restore", "Restore-Operatoren"],
  ["viewer", "Auditoren"],
];
const reveal = (e: HTMLElement | null) =>
  e?.scrollIntoView({ block: "center" });
export function DirectoryDialog() {
  const { d, act, notify } = useApp();
  const { busy, error, run } = useRun();
  // Der Server nennt in der Meldung, wem er nicht vertraut
  const prints = [...error.matchAll(/Fingerabdruck ([0-9a-f]{64})/gi)].map(
    (m) => m[1],
  );
  const test = (form: HTMLFormElement, trust?: string[]) => {
    notify("");
    const f = new FormData(form);
    return run(async () => {
      if (trust)
        await act.settings({
          ldap_fingerprints: [d.settings?.ldap_fingerprints, ...trust]
            .filter(Boolean)
            .join(" "),
        });
      return act.testDirectory(
        String(f.get("account")).trim(),
        String(f.get("password")),
      );
    });
  };
  return (
    <Modal title="Active Directory über LDAPS">
      <Settings
        fields={[
          {
            key: "ad_domain",
            label: "Domäne",
            hint: "Zum Beispiel firma.example",
          },
          {
            key: "ad_server",
            label: "Domänencontroller",
            hint: "Verschlüsselt über LDAPS (Port 636), mehrere mit Komma trennen",
          },
          ...groups.map(([role, name]) => ({
            key: "ad_group_" + role,
            label: "Gruppe der " + name,
          })),
          {
            key: "ad_base",
            label: "Suchbereich (Basis-DN)",
            hint: "Leer = ganze Domäne",
          },
          {
            key: "ldap_fingerprints",
            label: "Vertraute Zertifikate (SHA-256)",
            hint: "Nur nötig, wenn dieser Server der Zertifizierungsstelle nicht vertraut",
          },
        ]}
      />
      {d.settings?.ad_domain && d.settings.ad_server && (
        <>
          <h4>Anmeldung testen</h4>
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void test(e.currentTarget);
            }}
          >
            <div className="grid">
              <Field label="Benutzername">
                <input name="account" required autoComplete="off" />
              </Field>
              <Field label="Passwort">
                <input
                  name="password"
                  type="password"
                  required
                  autoComplete="new-password"
                />
              </Field>
            </div>
            {prints.length > 0 ? (
              <Note tone="warn">
                Der Server kennt das Zertifikat des Domänencontrollers nicht.
                Stimmt dieser Fingerabdruck (SHA-256) mit dem dort überein?
                {prints.map((x) => (
                  <code key={x}>{x}</code>
                ))}
              </Note>
            ) : (
              error && <Note tone="bad">{error}</Note>
            )}
            <div className="actions left">
              <button disabled={busy}>
                {busy ? "Bitte warten" : "Testen"}
              </button>
              {prints.length > 0 && (
                <button
                  type="button"
                  ref={reveal}
                  disabled={busy}
                  onClick={(e) => void test(e.currentTarget.form!, prints)}
                >
                  Zertifikat vertrauen
                </button>
              )}
            </div>
          </form>
        </>
      )}
    </Modal>
  );
}
export function ProtectionDialog() {
  const { d, act } = useApp();
  const { delete_approval, approval_waits } = d.user;
  const on = delete_approval || approval_waits;
  const waiting = d.requests?.some(
    (r) => r.kind === "approval_off" && r.state === "open",
  );
  return (
    <Modal title="Löschschutz">
      <h4>Sperrfrist</h4>
      <Settings
        fields={[
          {
            key: "lock_days",
            label: "Neue Backups sperren für (Tage)",
            hint: "0 = aus. So lange löscht sie niemand, auch keine Aufbewahrungsregel. Das braucht entsprechend mehr Speicherplatz. Vorhandene Backups behalten ihre Frist.",
            type: "number",
            max: 3650,
            fallback: "0",
          },
        ]}
      />
      <h4>Freigabe durch eine zweite Person</h4>
      <p>
        {approval_waits
          ? "Greift, sobald es einen zweiten Administrator gibt. Bis dahin löschst du Backups sofort."
          : on
            ? "Eingeschaltet. Löschungen von Hand gibt ein anderer Administrator frei. Auch das Abschalten braucht dessen Zustimmung."
            : "Ausgeschaltet. Administratoren löschen Backups sofort."}
      </p>
      <div className="actions left">
        <Work
          label={
            !on
              ? "Einschalten"
              : waiting
                ? "Abschalten ist beantragt"
                : approval_waits
                  ? "Abschalten"
                  : "Abschalten beantragen"
          }
          disabled={waiting}
          run={() => act.approval(!on)}
        />
      </div>
    </Modal>
  );
}
const states: Record<Request["state"], [string, "ok" | "warn" | "off"]> = {
  open: ["Offen", "warn"],
  approved: ["Genehmigt", "ok"],
  rejected: ["Abgelehnt", "off"],
  withdrawn: ["Zurückgezogen", "off"],
  gone: ["Durch Aufbewahrungsregel erledigt", "off"],
};
function Requests() {
  const { d, act, open, can } = useApp();
  const decide = (r: Request, yes: boolean) => {
    const label = yes ? "Genehmigen" : r.own ? "Zurückziehen" : "Ablehnen";
    return (
      <button
        onClick={() =>
          open({
            name: "confirm",
            title: "Antrag " + label.toLowerCase(),
            text:
              r.title +
              (yes && r.kind !== "approval_off"
                ? "? Das lässt sich nicht rückgängig machen."
                : "?"),
            label:
              yes && r.kind !== "approval_off"
                ? "Genehmigen und löschen"
                : label,
            danger: yes,
            run: () => act.decide(r, yes),
          })
        }
      >
        {label}
      </button>
    );
  };
  return (
    <>
      <List
        heads={[
          "Antrag",
          "Beantragt von",
          "Beantragt am",
          "Status",
          "Aktionen",
        ]}
        find={(q) =>
          (d.requests ?? []).filter((r) =>
            (r.title + " " + r.user).toLowerCase().includes(q),
          )
        }
        empty="Keine Löschanträge."
        tools={
          can("super") && (
            <button onClick={() => open({ name: "protection" })}>
              Löschschutz
            </button>
          )
        }
        row={(r) => (
          <tr key={r.id}>
            <td>
              <b>{r.title}</b>
            </td>
            <td>{r.user}</td>
            <td>{date(r.time)}</td>
            <td>
              <Two
                a={
                  <State tone={states[r.state][1]}>{states[r.state][0]}</State>
                }
                b={
                  r.state === "open"
                    ? r.own && "Wartet auf zweite Person"
                    : !!r.by && r.state !== "withdrawn" && "Durch " + r.by
                }
              />
            </td>
            <td>
              {r.state === "open" && (
                <div className="inline">
                  {!r.own && decide(r, true)}
                  {decide(r, false)}
                </div>
              )}
            </td>
          </tr>
        )}
      />
    </>
  );
}
function Logs() {
  const { d, open, filters, filter } = useApp();
  const run = useQuick();
  const category = categories.find((c) => c === filters.kategorie) ?? "";
  const bad = filters.fehler === "1";
  const sort = useSort("Zeit", { Zeit: -1, Benutzer: 1 });
  const wish = { category, bad, sort };
  const save = () =>
    run(async () => {
      const list = await all(
        (r) => findLogs(d, wish, r),
        (x) => x.id,
        filters.suche,
      );
      csv("protokoll.csv", [
        ["Zeit", "Stufe", "Kategorie", "Ereignis", "Einzelheiten", "Benutzer"],
        ...list.map((x) => [
          new Date(x.time * 1000).toISOString(),
          x.bad ? "Fehler" : "Info",
          x.category,
          x.event,
          x.detail,
          x.user,
        ]),
      ]);
    });
  return (
    <List<Log>
      heads={[
        "Zeit",
        "Stufe",
        "Kategorie",
        "Ereignis",
        "Einzelheiten",
        "Benutzer",
      ]}
      sort={sort}
      load={(range) => findLogs(d, wish, range)}
      watch={[d.stamp, d.audit, d.history]}
      empty="Keine Einträge."
      tools={(total) => (
        <>
          <select
            aria-label="Kategorie"
            value={category}
            onChange={(e) => filter({ kategorie: e.target.value })}
          >
            <option value="">Alle Kategorien</option>
            {categories.map((c) => (
              <option key={c}>{c}</option>
            ))}
          </select>
          <Check
            checked={bad}
            onChange={(e) => filter({ fehler: e.target.checked ? "1" : "" })}
          >
            Nur Fehler
          </Check>
          <button disabled={!total} onClick={() => void save()}>
            CSV exportieren
          </button>
        </>
      )}
      row={(x) => (
        <tr key={x.id}>
          <td className="time">{date(x.time)}</td>
          <td>
            <State tone={x.bad ? "bad" : "ok"}>
              {x.bad ? "Fehler" : "Info"}
            </State>
          </td>
          <td>{x.category}</td>
          <td>
            {x.job ? (
              <button
                onClick={() => open({ name: "job", id: x.job!.id, job: x.job })}
              >
                {x.event}
              </button>
            ) : (
              x.event
            )}
          </td>
          <td>{x.detail || "–"}</td>
          <td>{x.user || "–"}</td>
        </tr>
      )}
    />
  );
}
function Mail() {
  const { d, act } = useApp();
  return (
    <div className="scroll blocks">
      <Block title="E-Mail">
        <Settings
          fields={[
            { key: "smtp_host", label: "Mailserver" },
            {
              key: "smtp_port",
              label: "Port",
              type: "number",
              min: 1,
              max: 65535,
              fallback: "587",
            },
            { key: "smtp_user", label: "Benutzer" },
            {
              key: "smtp_pass",
              label: "Passwort",
              type: "password",
              hint: d.settings?.smtp_pass_set
                ? "Gespeichert. Leer lassen, um es zu behalten."
                : undefined,
            },
            { key: "smtp_from", label: "Absender", type: "email" },
            {
              key: "notify_to",
              label: "Empfänger",
              hint: "Mehrere Adressen mit Komma trennen",
            },
            {
              key: "notify_stale_days",
              label: "Melden, wenn ein System ohne Backup ist seit (Tage)",
              type: "number",
              fallback: "3",
            },
            {
              key: "laptop_days",
              label: "Melden, wenn ein Laptop nicht verbunden war seit (Tage)",
              hint: "Diese Frist gilt bei Laptops auch für fehlende Backups",
              type: "number",
              min: 1,
              max: 3650,
              fallback: "14",
            },
            {
              key: "notify_failure",
              label: "Fehlgeschlagene Backups melden",
              type: "check",
              fallback: "1",
            },
          ]}
          extra={
            <Work
              label="Testmail senden"
              run={act.testMail}
              disabled={!d.settings?.smtp_host || !d.settings?.notify_to}
            />
          }
        />
      </Block>
      <Monitoring />
      <Block title="Webhooks">
        {server ? (
          <Missing>Meldungen an Teams, Slack und andere Dienste.</Missing>
        ) : (
          <Settings
            fields={[{ key: "webhook", label: "Adresse des Webhooks" }]}
            extra={
              <Work
                label="Testmeldung senden"
                run={async () => "Demo · Keine Meldung versendet"}
              />
            }
          />
        )}
      </Block>
    </div>
  );
}
function Monitoring() {
  const { d, act, open, notify } = useApp();
  const token = d.settings?.monitor_token;
  const renew = () =>
    act.settings({
      monitor_token: Array.from(
        crypto.getRandomValues(new Uint8Array(16)),
        (b) => b.toString(16).padStart(2, "0"),
      ).join(""),
    });
  const ask = (label: string, text: string, run: () => Promise<string>) =>
    open({ name: "confirm", title: label, text, label, run });
  return (
    <Block title="Überwachung von außen">
      <p>
        Checkmk, Nagios und andere Dienste fragen den Stand mit einem eigenen
        Token ab. Es erlaubt nur diese Abfrage.
      </p>
      {token && (
        <Facts
          rows={[
            ["Adresse", location.origin + "/api/monitor"],
            [
              "Kopfzeile",
              <code className="wrap">
                Authorization: Bearer monitor:{token}
              </code>,
            ],
          ]}
        />
      )}
      <div className="actions left">
        {!token ? (
          <Work label="Einschalten" run={renew} disabled={!d.settings} />
        ) : (
          <>
            <button
              onClick={() =>
                navigator.clipboard
                  .writeText("Authorization: Bearer monitor:" + token)
                  .then(
                    () => notify("Kopfzeile kopiert"),
                    () => notify("Kopieren nicht möglich. Bitte markieren."),
                  )
              }
            >
              Kopfzeile kopieren
            </button>
            <button
              onClick={() =>
                ask(
                  "Neues Token",
                  "Das bisherige Token gilt danach nicht mehr. Die Überwachung braucht das neue.",
                  renew,
                )
              }
            >
              Neues Token
            </button>
            <button
              onClick={() =>
                ask(
                  "Abschalten",
                  "Die Überwachung erhält danach keine Antwort mehr.",
                  () => act.settings({ monitor_token: "" }),
                )
              }
            >
              Abschalten
            </button>
          </>
        )}
      </div>
    </Block>
  );
}
function Network() {
  return (
    <div className="scroll blocks">
      <Block title="Netzwerk des Backup-Servers">
        <Settings
          label="Netzwerk ändern"
          ask="Netzwerkeinstellungen übernehmen? Die Oberfläche ist danach möglicherweise unter einer anderen Adresse erreichbar."
          fields={[
            { key: "hostname", label: "Hostname" },
            { key: "address", label: "IP-Adresse mit Präfix" },
            { key: "gateway", label: "Gateway" },
            { key: "dns", label: "DNS-Server" },
            { key: "ntp", label: "Zeitserver" },
          ]}
        />
      </Block>
    </div>
  );
}
function Certificates() {
  const { d, act, open } = useApp();
  const { busy, error, run, fail } = useRun();
  const [typed, name] = useState<string>(),
    [password, secret] = useState(""),
    [pfx, load] = useState(""),
    [preview, show] = useState<Certificate>();
  const c = d.certificate;
  const host = typed ?? c?.host ?? "";
  useGuard(() => host !== (c?.host ?? "") || !!pfx || !!password, "page");
  const days = c?.expires ? Math.floor((c.expires - now()) / 86400) : 0;
  const facts = (x: Certificate) => (
    <Facts
      rows={[
        ["Name", x.host],
        ["Gültig für", x.names?.join(", ")],
        ["Aussteller", x.issuer],
        ["Gültig bis", x.expires && date(x.expires)],
      ]}
    />
  );
  const send = (check: boolean) =>
    act.certificate({ host: host.trim(), password, pfx, preview: check });
  return (
    <div className="scroll blocks">
      <Block title="Zertifikat der Weboberfläche">
        {c?.host ? (
          <>
            {facts(c)}
            {days < 30 && (
              <Note tone={days < 0 ? "bad" : "warn"}>
                {days < 0
                  ? "Das Zertifikat ist abgelaufen."
                  : `Das Zertifikat läuft in ${number(days)} Tagen ab.`}
              </Note>
            )}
            <div className="actions left">
              <button
                className="danger"
                onClick={() =>
                  open({
                    name: "confirm",
                    title: "Zertifikat entfernen",
                    text: `Zertifikat für ${c.host} entfernen? Danach gilt wieder das selbst signierte Zertifikat des Servers.`,
                    label: "Entfernen",
                    danger: true,
                    run: () => act.dropCertificate(),
                  })
                }
              >
                Zertifikat entfernen
              </button>
            </div>
          </>
        ) : (
          <p>
            Es gilt das selbst signierte Zertifikat des Servers. Browser zeigen
            dafür eine Warnung.
          </p>
        )}
      </Block>
      <Block title={c?.host ? "Zertifikat ersetzen" : "Zertifikat einrichten"}>
        <form
          className="settings"
          onSubmit={(e) => {
            e.preventDefault();
            void run(async () => {
              if (!preview) return show(await send(true));
              await send(false);
              show(undefined);
              load("");
              secret("");
              return "Zertifikat übernommen";
            });
          }}
        >
          <div className="grid">
            <Field label="DNS-Name der Oberfläche">
              <input
                required
                value={host}
                placeholder="backup.example.com"
                onChange={(e) => {
                  name(e.target.value);
                  show(undefined);
                }}
              />
            </Field>
            <Field label="Zertifikat mit Schlüssel (PFX)">
              <input
                type="file"
                accept=".pfx,.p12"
                required={!pfx}
                onChange={(e) => {
                  show(undefined);
                  load("");
                  const file = e.target.files?.[0];
                  if (!file) return;
                  const reader = new FileReader();
                  reader.onload = () =>
                    load(String(reader.result).split(",")[1] ?? "");
                  reader.onerror = () =>
                    fail("Datei konnte nicht gelesen werden.");
                  reader.readAsDataURL(file);
                }}
              />
            </Field>
            <Field label="Passwort der Datei">
              <input
                type="password"
                autoComplete="new-password"
                value={password}
                onChange={(e) => secret(e.target.value)}
              />
            </Field>
          </div>
          {preview && facts(preview)}
          {error && <Note tone="bad">{error}</Note>}
          <div className="actions left">
            <button className="primary" disabled={busy || !pfx}>
              {preview ? "Zertifikat übernehmen" : "Zertifikat prüfen"}
            </button>
          </div>
        </form>
      </Block>
      {!!d.settings?.fingerprint && (
        <Block title="Verbindung der Agenten">
          <p>
            Agenten vertrauen fest diesem Fingerabdruck, unabhängig vom
            Zertifikat der Weboberfläche.
          </p>
          <code className="wrap">{d.settings.fingerprint}</code>
        </Block>
      )}
    </div>
  );
}
function Maintenance() {
  const { d, act, open } = useApp();
  const { busy, error, run } = useRun();
  const outdated = d.agents.filter((a) => a.update_available);
  const [phrase, write] = useState(""),
    [typed, at] = useState<string>();
  const b = d.backup,
    r = d.rescue;
  const saved = b?.time || "02:15",
    time = typed ?? saved;
  useGuard(() => !!phrase || time !== saved, "page");
  return (
    <div className="scroll blocks">
      <Block title="Updates">
        <Facts
          rows={[
            [
              "Agenten",
              outdated.length ? outdated.length + " veraltet" : "Alle aktuell",
            ],
          ]}
        />
        <Settings
          fields={[
            {
              key: "auto_update_agents",
              label: "Agenten automatisch aktualisieren",
              type: "check",
              fallback: "0",
            },
          ]}
          extra={
            <button
              type="button"
              disabled={!outdated.length}
              onClick={() =>
                open({
                  name: "confirm",
                  title: "Agenten aktualisieren",
                  text: `${outdated.length} Agenten aktualisieren? Sie starten dabei neu.`,
                  label: "Aktualisieren",
                  run: () => act.update(outdated),
                })
              }
            >
              Veraltete jetzt aktualisieren
            </button>
          }
        />
        <ServerUpdate />
      </Block>
      <Block title="Wartung">
        <Settings
          fields={[
            {
              key: "gc_time",
              label: "Speicher bereinigen um",
              type: "time",
              fallback: "03:30",
            },
            {
              key: "verify_time",
              label: "Backups prüfen von",
              type: "time",
              fallback: "04:30",
            },
            {
              key: "verify_until",
              label: "Backups prüfen bis",
              type: "time",
              fallback: "07:00",
            },
            {
              key: "check_days",
              label: "Alle Daten prüfen innerhalb von (Tagen)",
              type: "number",
              fallback: "90",
              hint: "0 = aus. Laufende Backups haben Vorrang.",
            },
          ]}
          extra={
            <>
              <Work
                label="Jetzt bereinigen"
                run={() => act.maintenance("gc")}
              />
              <Work
                label="Gesamten Speicher prüfen"
                run={() => act.maintenance("scrub")}
              />
            </>
          }
        />
      </Block>
      <Block title="Fehlersuche">
        <p>
          Protokolle des Servers und der verbundenen Agenten, Einstellungen und
          fehlgeschlagene Vorgänge als ZIP-Datei. Passwörter und Inhalte von
          Backups sind nicht dabei, Benutzernamen sind durch Platzhalter
          ersetzt. Namen von Systemen und Ordnern sowie IP-Adressen sind
          enthalten.
        </p>
        {server && (
          <div className="actions left">
            <a className="button" href="/api/diagnose" download>
              <Download />
              Diagnosedaten herunterladen
            </a>
          </div>
        )}
      </Block>
      <Block title="Server-Backup">
        {b?.last ? (
          <State tone={b.last.ok ? "ok" : "bad"}>
            {date(b.last.time)} · {b.last.message}
            {b.last.size ? " · " + size(b.last.size) : ""}
          </State>
        ) : (
          <p>
            Sichert Einstellungen, Schlüssel und Verzeichnis. Ohne sie lassen
            sich Backups auf einem neuen Server nicht öffnen.
          </p>
        )}
        <form
          className="settings"
          onSubmit={(e) => {
            e.preventDefault();
            void run(
              () => act.serverBackup(phrase, time),
              () => write(""),
            );
          }}
        >
          <div className="grid">
            <Field
              label="Passphrase"
              hint={
                b?.passphrase_set
                  ? "Gespeichert. Nur zum Ändern ausfüllen."
                  : "Mindestens 12 Zeichen. Getrennt vom Server aufbewahren."
              }
            >
              <input
                type="password"
                minLength={12}
                required={!b?.passphrase_set}
                autoComplete="new-password"
                value={phrase}
                onChange={(e) => write(e.target.value)}
              />
            </Field>
            <Field label="Täglich um">
              <input
                type="time"
                required
                value={time}
                onChange={(e) => at(e.target.value)}
              />
            </Field>
          </div>
          {error && <Note tone="bad">{error}</Note>}
          <div className="actions left">
            <button className="primary" disabled={busy}>
              Speichern
            </button>
            <Work
              label="Jetzt sichern"
              run={act.runServerBackup}
              disabled={!b?.passphrase_set}
            />
            {server && b?.last?.ok && (
              <a className="button" href="/api/server-backup/download" download>
                <Download /> Herunterladen
              </a>
            )}
          </div>
        </form>
      </Block>
      <Block title="Rettungsmedien">
        <Facts
          rows={[
            [
              "Nur Windows",
              medium(r?.winpe_iso, "bastion-rescue-winpe", r?.built?.agent),
            ],
            [
              "Windows und Linux",
              medium(
                r?.linux_iso,
                "bastion-rescue-linux",
                r?.linux_built?.agent,
              ),
            ],
          ]}
        />
        {r?.can_build && (
          <div className="actions left">
            <Work label="Rettungsmedien neu erstellen" run={act.buildRescue} />
          </div>
        )}
      </Block>
    </div>
  );
}
const medium = (ready: boolean | undefined, iso: string, version = "") => {
  const name = [iso, version].filter(Boolean).join("-") + ".iso";
  if (!ready) return "Noch nicht erstellt";
  return server ? (
    <a href={`/api/rescue/file/${iso}.iso`} download={name}>
      {name}
    </a>
  ) : (
    name
  );
};
