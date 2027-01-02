import { useEffect, useState } from "react";
import {
  CalendarPlus,
  ChevronRight,
  CirclePlay,
  History,
  Pencil,
  Plug,
  RefreshCw,
  Trash2,
} from "lucide-react";
import { server } from "./api";
import { useApp, useRun, type App } from "./app";
import {
  freshness,
  groupSystems,
  imageable,
  nodeOf,
  kindFilters,
  systemFilters,
} from "./inventory";
import {
  ago,
  date,
  distinct,
  from,
  gigabytes,
  machine,
  number,
  plansOf,
  size,
  storeOf,
  targetOf,
  title,
  type Agent,
  type Data,
  type Detail,
  type Notice,
} from "./model";
import { vmwareState } from "./actions";
import { OperatingSystem } from "./OperatingSystem";
import { Platform, PlatformLabel, platformName } from "./Platform";
import {
  Actions,
  Check,
  Choice,
  Facts,
  Field,
  Form,
  List,
  Menu,
  Modal,
  Note,
  Online,
  State,
  Status,
  useSort,
  type Item,
} from "./ui";

const updatable = (a: Agent) => !a.parentId && !a.proxy && !a.imported;

export function systemActions(
  { act, open, can }: App,
  a: Agent,
): (Item | false)[] {
  const admin = can("admin"),
    operator = can("operator");
  const restore = can("files") && {
    name: "Wiederherstellung starten",
    icon: History,
    off:
      !a.gone &&
      !imageable(a) &&
      "Von VMware-Hosts werden nur die VMs gesichert",
    run: () => open({ name: "restore", agent: a }),
  };
  if (a.gone) return [!!a.last_backup && restore];
  return [
    operator && {
      name: "Backup starten",
      icon: CirclePlay,
      off: !imageable(a) && "Von VMware-Hosts werden nur die VMs gesichert",
      run: () => open({ name: "backup", agents: [a] }),
    },
    restore,
    admin && {
      name: "Backup-Auftrag zuweisen",
      icon: CalendarPlus,
      off: !imageable(a) && "Von VMware-Hosts werden nur die VMs gesichert",
      run: () => open({ name: "assign", agents: [a] }),
    },
    operator && {
      name: "System bearbeiten",
      icon: Pencil,
      off: server && !!a.parentId && "VMs werden auf dem Host verwaltet",
      run: () => open({ name: "edit", agent: a }),
    },
    admin &&
      !!a.proxy && {
        name: "Verbindung ändern",
        icon: Plug,
        run: () => open({ name: "connection", agent: a }),
      },
    admin && {
      name: "Agent aktualisieren",
      icon: RefreshCw,
      off: !updatable(a)
        ? "Kein eigener Agent"
        : server && !a.update_available && "Agent ist aktuell",
      run: () =>
        open({
          name: "confirm",
          title: "Agent aktualisieren",
          text: `Agent auf ${a.hostname} aktualisieren? Der Agent startet dabei neu.`,
          label: "Aktualisieren",
          run: () => act.update([a]),
        }),
    },
    admin && {
      name: "System entfernen",
      icon: Trash2,
      danger: true,
      off: server && !!a.parentId && "VMs werden auf dem Host verwaltet",
      run: () => open({ name: "remove", agent: a }),
    },
  ];
}
export default function Systems({ filter }: { filter: string }) {
  const app = useApp();
  const { d, go, open, can } = app;
  const systems = [...d.agents, ...(d.deleted ?? [])];
  const [expansion, toggle] = useState<Record<string, boolean>>({}),
    [selected, select] = useState<string[]>([]);
  // Auf- und Zugeklapptes gehört zur jeweiligen Ansicht
  useEffect(() => toggle({}), [filter]);
  const chosen = d.agents.filter((a) => selected.includes(a.id));
  const pickable = can("operator");
  type Group = ReturnType<typeof groupSystems>[number];
  const lines = (page: Group[]) =>
    page.flatMap(({ host, items, auto }) =>
      (expansion[host.id] ?? auto) ? [host, ...items] : [host],
    );
  const sort = useSort("Name", {
    Name: 1,
    "Letztes Backup": -1,
    Größe: -1,
  });
  const test = systemFilters[filter];
  const only = test && ((a: Agent) => test(d, a));
  return (
    <section className="panel list">
      <Actions>
        {can("admin") && (
          <button className="primary" onClick={() => open({ name: "add" })}>
            System hinzufügen
          </button>
        )}
      </Actions>
      {!!d.notices?.length && can("admin") && <Notices list={d.notices} />}
      {chosen.length > 0 && <Bulk list={chosen} clear={() => select([])} />}
      <List<Group>
        onReset={() => toggle({})}
        sort={sort}
        find={(q) =>
          groupSystems(
            systems,
            q,
            only,
            sort,
            !!test && !(filter in kindFilters),
          )
        }
        empty={
          filter
            ? "Kein System passt zu dieser Auswahl."
            : "Noch keine Systeme vorhanden."
        }
        tools={
          <>
            <div className="filters" role="group" aria-label="Schnellfilter">
              <button
                aria-pressed={!filter}
                onClick={() => go("Systeme", "", true)}
              >
                Alle
              </button>
              {Object.entries(systemFilters).map(([name, matches]) => {
                const n = systems.filter((a) => matches(d, a)).length;
                // Ohne Treffer gibt es nichts zu filtern
                return (
                  (n > 0 || name === filter) && (
                    <button
                      key={name}
                      aria-pressed={name === filter}
                      onClick={() => go("Systeme", name, true)}
                    >
                      {name} <small>{n}</small>
                    </button>
                  )
                );
              })}
            </div>
          </>
        }
        heads={(page) => {
          const ids = lines(page)
            .filter((a) => !a.gone && !a.nodeState)
            .map((a) => a.id);
          return [
            pickable && (
              <input
                type="checkbox"
                aria-label="Seite auswählen"
                checked={
                  !!ids.length && ids.every((id) => selected.includes(id))
                }
                onChange={(e) =>
                  select(
                    e.target.checked
                      ? [...new Set([...selected, ...ids])]
                      : selected.filter((id) => !ids.includes(id)),
                  )
                }
              />
            ),
            "Name",
            "Betriebssystem",
            "Letztes Backup",
            "Größe",
            "Aktionen",
          ];
        }}
        row={(group, i, page) => {
          const n = group.items.length,
            there = group.items.filter((a) => !a.gone).length;
          const expanded = expansion[group.host.id] ?? group.auto;
          const { rank, name, platform: icon, center } = group.section;
          const before = page[i - 1]?.section;
          const first =
            !before ||
            before.rank !== rank ||
            before.name !== name ||
            before.platform !== icon ||
            before.center?.id !== center?.id;
          return [
            first && (
              <tr className="section" key={"section " + group.host.id}>
                <th colSpan={6} scope="colgroup">
                  {center ? (
                    <Center name={name} platform={icon!} center={center} />
                  ) : icon ? (
                    <PlatformLabel name={icon} label={name} />
                  ) : (
                    name
                  )}
                </th>
              </tr>
            ),
            ...lines([group]).map((a) => (
              <tr
                className={
                  "system" +
                  (a.parentId ? " guest" : "") +
                  (chosen.length ? " picking" : "")
                }
                key={a.id}
                onClick={(e) => {
                  // Bedienelemente der Zeile und markierter Text gehen vor
                  const on = e.target as Element;
                  if (
                    on.closest("button, input, [popover]") ||
                    getSelection()?.toString()
                  )
                    return;
                  // Ein ESXi-Host im vCenter hat keine eigenen Details
                  if (!a.nodeState) open({ name: "system", agent: a });
                  else if (n) toggle({ ...expansion, [a.id]: !expanded });
                }}
              >
                <td>
                  {pickable && !a.gone && !a.nodeState && (
                    <input
                      type="checkbox"
                      aria-label={a.hostname}
                      checked={selected.includes(a.id)}
                      onChange={(e) =>
                        select(
                          e.target.checked
                            ? [...selected, a.id]
                            : selected.filter((id) => id !== a.id),
                        )
                      }
                    />
                  )}
                </td>
                <td>
                  <div className="hostname">
                    <Presence a={a} />
                    {a.nodeState ? (
                      <b>{a.hostname}</b>
                    ) : (
                      <button
                        onClick={() => open({ name: "system", agent: a })}
                      >
                        {a.hostname}
                      </button>
                    )}
                    {(!a.online || a.nodeState === "Wartungsmodus") && (
                      <small>
                        {unconfirmed(d, a)
                          ? "Zertifikat nicht bestätigt"
                          : presence(a)}
                      </small>
                    )}
                    {a === group.host && n > 0 && (
                      <button
                        className="expand"
                        aria-label={"VMs von " + a.hostname}
                        aria-expanded={expanded}
                        onClick={() =>
                          toggle({ ...expansion, [a.id]: !expanded })
                        }
                      >
                        <ChevronRight />
                        {there} {there === 1 ? "VM" : "VMs"}
                      </button>
                    )}
                    {a.update_available && (
                      <span
                        className="tag"
                        title="Neue Agent-Version verfügbar"
                      >
                        Update
                      </span>
                    )}
                  </div>
                </td>
                <td>
                  <OperatingSystem agent={a} />
                </td>
                <td>
                  <LastBackup a={a} />
                </td>
                <td>{a.last_size ? size(a.last_size) : "–"}</td>
                <td>
                  {!a.nodeState && (
                    <Menu
                      label={"Aktionen " + a.hostname}
                      items={systemActions(app, a)}
                    />
                  )}
                </td>
              </tr>
            )),
          ];
        }}
      />
    </section>
  );
}
// Überschrift eines Clusters, darin das vCenter: Seine Hosts und VMs werden
// über diese eine Verbindung gesichert
function Center({
  name,
  platform,
  center,
}: {
  name: string;
  platform: string;
  center: Agent;
}) {
  const app = useApp();
  const button = (
    <button onClick={() => app.open({ name: "system", agent: center })}>
      {center.hostname}
    </button>
  );
  const alone = name === center.hostname;
  return (
    <div className="vcenter">
      <PlatformLabel name={platform} label={alone ? button : name} />
      {!alone && button}
      {!center.online && (
        <small>
          {unconfirmed(app.d, center)
            ? "Zertifikat nicht bestätigt"
            : presence(center)}
        </small>
      )}
      <Menu
        label={"Aktionen " + center.hostname}
        items={systemActions(app, center).filter((i) => i && !i.off)}
      />
    </div>
  );
}
const unconfirmed = (d: Data, a: Agent) =>
  d.notices?.some((n) => n.kind === "vmware_cert" && n.id === a.id);
// Neu installiert, als Kopie erkannt oder mit unbestätigtem Zertifikat
function Notices({ list }: { list: Notice[] }) {
  const { act, open, notify } = useApp();
  const { busy, error, run } = useRun();
  const text = (n: Notice) => {
    switch (n.kind) {
      case "vmware_cert":
        return (
          <>
            <b>{n.hostname}</b> ({n.address}) ist noch nicht verbunden. Bitte
            diesen SHA-256-Fingerabdruck des Zertifikats bestätigen:
            <code>{n.thumbprint.match(/../g)?.join(":").toUpperCase()}</code>
            Zum Vergleich in der ESXi-Konsole:
            <code>
              openssl x509 -in /etc/vmware/ssl/rui.crt -noout -fingerprint
              -sha256
            </code>
            <button
              className="button"
              disabled={busy}
              onClick={() => {
                let failed = false;
                void run(
                  async () => {
                    const row = await act.trust(n.id, n.thumbprint);
                    failed = row.attach_status === "failed";
                    return failed ? undefined : vmwareState(row);
                  },
                  () => failed && open({ name: "connection", agent: n }),
                );
              }}
            >
              Zertifikat bestätigen
            </button>
          </>
        );
      case "replaces":
        return (
          <>
            <b>{n.hostname}</b> wurde vermutlich neu installiert. Zum bisherigen
            Eintrag gehören {number(n.other.snapshots)} Backups, zuletzt online:{" "}
            {date(n.other.last_seen)}.
            <button
              className="button"
              onClick={() =>
                open({
                  name: "confirm",
                  title: "Verlauf übernehmen",
                  text: `Backups, Aufträge und Gruppe des bisherigen Eintrags von ${n.other.hostname} gehen auf den neuen Agent über. Der bisherige Eintrag wird entfernt. Nur übernehmen, wenn es derselbe Rechner ist.`,
                  label: "Übernehmen",
                  run: () => act.merge(n.id),
                })
              }
            >
              Verlauf übernehmen
            </button>
          </>
        );
      case "clone":
        return (
          <>
            <b>{n.hostname}</b> ist eine Kopie von {n.other.hostname} und wird
            als eigenes System geführt. {n.hardware}
          </>
        );
      case "sid":
        return (
          <>
            Dieselbe Windows-SID haben:
            <ul>
              {n.systems.map((s) => (
                <li key={s.id}>
                  <b>{s.hostname}</b>
                  {s.hardware && ` (${s.hardware})`}
                </li>
              ))}
            </ul>
            {sidEffect}
          </>
        );
      case "unsplit":
        return (
          <>
            Ein zweites Gerät{n.ips?.length ? ` (${n.ips.join(", ")})` : ""}{" "}
            meldet sich mit der Kennung von <b>{n.hostname}</b>. Aufträge dafür
            sind gesperrt. Bitte dort den Agent neu installieren.
          </>
        );
    }
  };
  useEffect(() => {
    if (error) notify(error);
  }, [error]);
  // Geschlossen gilt nur für genau diese Systeme. Kommt eines dazu, steht der
  // Hinweis wieder da. In den Details der Systeme bleibt er stehen
  const [closed, close] = useState<string[]>(() =>
    JSON.parse(localStorage.closedNotices ?? "[]"),
  );
  const key = (n: Notice) =>
    n.kind === "sid"
      ? n.systems.map((s) => s.id).join()
      : n.kind === "clone"
        ? "clone:" + n.id
        : "";
  const shown = list.filter((n) => !closed.includes(key(n)));
  if (!shown.length) return null;
  return (
    <div className="notices">
      {shown.map((n) => (
        <Note
          key={n.kind + n.id}
          tone={n.kind === "clone" ? "info" : "warn"}
          onClose={
            key(n)
              ? () => {
                  const all = [...closed, key(n)];
                  localStorage.closedNotices = JSON.stringify(all);
                  close(all);
                }
              : undefined
          }
        >
          {text(n)}
        </Note>
      ))}
    </div>
  );
}
const sidEffect =
  "Windows lehnt deshalb Anmeldungen zwischen ihnen ab, zum Beispiel an Freigaben und über Remotedesktop.";
type Other = { id: string; hostname: string; hardware?: string };
function Others({ list }: { list: Other[] }) {
  const { d, open } = useApp();
  return (
    <ul>
      {list.map((s) => {
        const agent = d.agents.find((x) => x.id === s.id);
        return (
          <li key={s.id}>
            {agent ? (
              <button onClick={() => open({ name: "system", agent })}>
                {s.hostname}
              </button>
            ) : (
              <b>{s.hostname}</b>
            )}
            {s.hardware && ` (${s.hardware})`}
          </li>
        );
      })}
    </ul>
  );
}
// Steht in den Details, bis die anderen Systeme entfernt sind
function Related({ a, detail }: { a: Agent; detail?: Detail }) {
  const { d } = useApp();
  const same =
    d.notices
      ?.flatMap((n) => (n.kind === "sid" ? [n.systems] : []))
      .find((all) => all.some((s) => s.id === a.id))
      ?.filter((s) => s.id !== a.id) ?? [];
  // Was schon wegen der SID dasteht, braucht keinen zweiten Hinweis
  const rest = (list: Other[] = []) =>
    list.filter(
      (s) =>
        d.agents.some((x) => x.id === s.id) && !same.some((x) => x.id === s.id),
    );
  const { clone_of, clones } = detail?.clones ?? {};
  const from = rest(clone_of && [clone_of]);
  const copies = rest(clones);
  return (
    <>
      {same.length > 0 && (
        <Note tone="warn">
          Dieselbe Windows-SID haben auch:
          <Others list={same} />
          {sidEffect} Der Hinweis verschwindet, sobald nur noch eines dieser
          Systeme in Bastion steht.
        </Note>
      )}
      {from.length > 0 && (
        <Note>
          Dieses System ist eine Kopie von:
          <Others list={from} />
        </Note>
      )}
      {copies.length > 0 && (
        <Note>
          Kopien dieses Systems:
          <Others list={copies} />
        </Note>
      )}
    </>
  );
}
const presence = (a: Agent) =>
  a.nodeState
    ? a.nodeState
    : a.gone
      ? "Gelöscht"
      : a.vmState
        ? (vmStates[a.vmState.toLowerCase()] ?? a.vmState)
        : a.online
          ? "Online"
          : a.parentId
            ? "Aus"
            : a.away
              ? "Zuletzt verbunden " + ago(a.last_seen!)
              : "Offline";
// Der Normalfall braucht keinen Text, nur Abweichungen werden ausgeschrieben
const Presence = ({ a }: { a: Agent }) => (
  <span
    className={"presence" + (a.online ? " on" : "")}
    title={presence(a)}
    {...(a.online
      ? { role: "img", "aria-label": presence(a) }
      : { "aria-hidden": true })}
  />
);
function LastBackup({ a }: { a: Agent }) {
  const { d } = useApp();
  const state = freshness(d, a);
  if (state === "never") return <State tone="bad">Noch nie</State>;
  if (!a.last_backup) return "–";
  const text = <span title={date(a.last_backup)}>{ago(a.last_backup)}</span>;
  return state === "late" ? <State tone="warn">{text}</State> : text;
}
const vmStates: Record<string, string> = {
  running: "Läuft",
  poweredon: "Läuft",
  off: "Aus",
  poweredoff: "Aus",
  stopped: "Aus",
  saved: "Gespeichert",
  paused: "Angehalten",
  suspended: "Angehalten",
};
const VmState = ({ a }: { a: Agent }) => (
  <State tone={a.online ? "ok" : "off"}>
    {vmStates[a.vmState!.toLowerCase()] ?? a.vmState}
  </State>
);
function Bulk({ list, clear }: { list: Agent[]; clear: () => void }) {
  const { act, can, open } = useApp();
  const updates = list.filter(updatable),
    backups = list.filter(imageable);
  return (
    <div className="bulk" role="region" aria-label="Auswahl">
      <b>{list.length} ausgewählt</b>
      {backups.length < list.length && (
        <small>VMware-Hosts werden übersprungen</small>
      )}
      {can("operator") && (
        <button
          disabled={!backups.length}
          onClick={() => open({ name: "backup", agents: backups })}
        >
          Backup starten
        </button>
      )}
      {can("admin") && (
        <>
          <button
            disabled={!backups.length}
            onClick={() => open({ name: "assign", agents: backups })}
          >
            Auftrag zuweisen
          </button>
          <button
            disabled={!updates.length}
            onClick={() =>
              open({
                name: "confirm",
                title: "Agents aktualisieren",
                text: `${updates.length} Agents aktualisieren? Sie starten dabei neu.`,
                label: "Aktualisieren",
                run: () => act.update(updates),
              })
            }
          >
            Agents aktualisieren
          </button>
        </>
      )}
      <button onClick={clear}>Auswahl aufheben</button>
    </div>
  );
}
export function SystemDetails({ agent }: { agent: Agent }) {
  const app = useApp();
  const { d, act, open, can } = app;
  const a = d.agents.find((x) => x.id === agent.id) ?? agent;
  const [detail, load] = useState<Detail>(),
    [error, fail] = useState("");
  useEffect(() => {
    let closed = false;
    act
      .detail(a)
      .then((x) => !closed && load(x))
      .catch((e: Error) => !closed && fail(e.message));
    return () => {
      closed = true;
    };
  }, [a.id]);
  const wait = error ? "–" : "Wird geladen …";
  const host = d.agents.find((h) => h.id === a.parentId);
  const node = nodeOf(host, a);
  const clusters = [
    ...new Set((a.nodes ?? []).map((n) => n.cluster).filter(Boolean)),
  ];
  // Erfolgreiche Sicherungen stehen schon unter „Letzte Sicherungen“
  const events = detail?.jobs.filter(
    (j) => j.type !== "backup" || j.status !== "success",
  );
  // Was ein System nicht meldet, fehlt hier einfach
  const hardware: [string, string][] = [
    ["Modell", detail?.model],
    ["Seriennummer", detail?.serial],
    ["Prozessor", detail?.cpu],
    [
      "Arbeitsspeicher",
      detail?.memory && number(gigabytes(detail.memory), 0) + " GB",
    ],
    ...(detail?.disks ?? []).map((x) => [
      x.name,
      x.used ? `${size(x.used)} von ${size(x.size)} belegt` : size(x.size),
    ]),
    ["Firmware", detail?.firmware?.toUpperCase()],
  ].filter((x): x is [string, string] => !!x[1]);
  return (
    <Modal side title={a.hostname}>
      <div className="summary">
        {platformName(a) !== "–" && <Platform agent={a} />}
        {a.gone ? (
          <State tone="off">Gelöscht</State>
        ) : a.vmState ? (
          <VmState a={a} />
        ) : a.away ? (
          <State tone="off">Nicht verbunden</State>
        ) : unconfirmed(d, a) ? (
          <State tone="warn">Zertifikat nicht bestätigt</State>
        ) : (
          <Online on={a.online} />
        )}
        <Menu
          label={"Weitere Aktionen " + a.hostname}
          items={a.gone ? [] : systemActions(app, a).slice(2)}
        />
      </div>
      {can("files") && (!a.gone || !!a.last_backup) && (
        <div className="actions left">
          {can("operator") && !a.gone && (
            <button
              className="primary"
              disabled={!imageable(a)}
              onClick={() => open({ name: "backup", agents: [a] })}
            >
              Backup starten
            </button>
          )}
          <button onClick={() => open({ name: "restore", agent: a })}>
            Wiederherstellen
          </button>
        </div>
      )}
      {error && <Note tone="bad">{error}</Note>}
      <Related a={a} detail={detail} />
      <h4>Allgemein</h4>
      <Facts
        rows={[
          [
            "Betriebssystem",
            (a.os_version || a.os) && <OperatingSystem agent={a} />,
          ],
          ["IP-Adresse", a.ips?.join(", ")],
          !!node && ["Host", node.name],
          !!node?.cluster && ["Cluster", node.cluster],
          !!host && [host.nodes?.length ? "vCenter" : "Host", host.hostname],
          !!clusters.length && ["Cluster", clusters.join(", ")],
          !!a.nodes?.length && [
            "ESXi-Hosts",
            a.nodes.map((n) => n.name).join(", "),
          ],
          !!a.gone && ["Gelöscht", date(a.gone)],
          !!a.cluster_name && ["Cluster", a.cluster_name],
          !!a.group && ["Gruppe", a.group],
        ]}
      />
      {hardware.length > 0 && (
        <>
          <h4>Hardware</h4>
          <Facts rows={hardware} />
        </>
      )}
      {!a.parentId && (
        <>
          <h4>Agent</h4>
          <Facts
            rows={[
              ["Version", a.version],
              !!a.proxy_host && ["Verbunden über", a.proxy_host],
              [
                "Letzter Kontakt",
                a.last_seen ? date(a.last_seen) : a.online ? "Verbunden" : "",
              ],
              ["Angebunden seit", detail ? date(detail.enrolled) : wait],
              !!detail?.macs.length && ["MAC-Adressen", detail.macs.join(", ")],
            ]}
          />
        </>
      )}
      <h4>Backup-Aufträge</h4>
      <p>
        {plansOf(d, a)
          .map((p) => p.name)
          .join(", ") || "Kein Auftrag zugewiesen"}
      </p>
      <h4>Letzte Backups</h4>
      <ul className="rows">
        {detail?.snapshots.slice(0, 5).map((s) => (
          <li key={s.id}>
            <span>{date(s.time)}</span>
            <small>
              {[s.new_bytes !== undefined && size(s.new_bytes), s.note]
                .filter(Boolean)
                .join(" · ")}
            </small>
            {can("files") && (
              <button
                aria-label={"Wiederherstellen " + from(s.time)}
                onClick={() => open({ name: "restore", agent: a, snapshot: s })}
              >
                Öffnen
              </button>
            )}
          </li>
        ))}
        {detail && !detail.snapshots.length && <li>Noch kein Backup</li>}
        {!detail && <li>{wait}</li>}
      </ul>
      {!!events?.length && (
        <>
          <h4>Ereignisse</h4>
          <ul className="rows">
            {events.slice(0, 8).map((j) => (
              <li key={j.id}>
                <span>
                  {title(j)}
                  {a.parentId ? " · " + machine(j) : ""}
                  <small>{date(j.finished || j.started || j.created)}</small>
                </span>
                <Status s={j.status} />
              </li>
            ))}
          </ul>
        </>
      )}
    </Modal>
  );
}
export function BackupDialog({ agents }: { agents?: Agent[] }) {
  const { d, act } = useApp();
  const list = d.agents.filter(imageable);
  const [id, pick] = useState(list[0]?.id ?? "");
  const [plan, choose] = useState(0);
  const chosen = agents ?? list.filter((a) => a.id === id);
  const plans = (chosen[0] ? plansOf(d, chosen[0]) : []).filter((p) =>
    chosen.every((a) => plansOf(d, a).includes(p)),
  );
  const current = plans.find((p) => p.id === plan);
  const offline = chosen.filter((a) => !a.online);
  return (
    <Modal title="Backup starten">
      <Form
        label="Backup starten"
        off={!chosen.length}
        submit={({ note }) => act.backup(chosen, current?.id ?? 0, note)}
      >
        {agents ? (
          <p>
            {agents.length === 1
              ? distinct(agents[0], d.agents)
              : agents.length + " Systeme ausgewählt"}
          </p>
        ) : (
          <Field label="System">
            <select
              value={id}
              onChange={(e) => {
                pick(e.target.value);
                choose(0);
              }}
            >
              {list.map((a) => (
                <option key={a.id} value={a.id}>
                  {a.hostname}
                </option>
              ))}
            </select>
          </Field>
        )}
        <Field
          label="Einstellungen"
          hint={
            current
              ? chosen.some((a) => a.parentId) &&
                "Sichert alle VMs dieses Auftrags auf demselben Host."
              : "Ein einmaliges Backup bleibt erhalten, bis du es löschst."
          }
        >
          <select value={plan} onChange={(e) => choose(+e.target.value)}>
            <option value={0}>Einmaliges Voll-Backup</option>
            {plans.map((p) => (
              <option key={p.id} value={p.id}>
                Wie im Auftrag „{p.name}“
              </option>
            ))}
          </select>
        </Field>
        <Field label="Notiz (optional)">
          <input name="note" maxLength={200} autoComplete="off" />
        </Field>
        <Facts
          rows={[["Speicherziel", storeOf(d, current?.storage_id)?.name]]}
        />
        {offline.length > 0 && (
          <Note tone="warn">
            {offline.length === 1
              ? offline[0].hostname + " ist offline."
              : offline.length + " Systeme sind offline."}{" "}
            Das Backup startet, sobald der Agent wieder erreichbar ist.
          </Note>
        )}
      </Form>
    </Modal>
  );
}
export function AssignDialog({ agents }: { agents: Agent[] }) {
  const { d, act, open } = useApp();
  // VMs lassen sich nur Vollbackup-Aufträgen zuordnen
  const plans = d.plans.filter(({ plan }) => plan.kind === "image");
  return (
    <Modal title="Backup-Auftrag zuweisen">
      <Form
        label="Zuweisen"
        off={!plans.length}
        extra={
          <button type="button" onClick={() => open({ name: "plan", agents })}>
            Neuer Auftrag
          </button>
        }
        submit={async (f) => {
          const plan = plans.find((p) => String(p.plan.id) === f.plan)!.plan;
          await act.savePlan({
            ...plan,
            targets: [
              ...new Set([...(plan.targets ?? []), ...agents.map(targetOf)]),
            ],
          });
          return (
            (agents.length === 1
              ? distinct(agents[0], d.agents)
              : agents.length + " Systeme") + " zugewiesen"
          );
        }}
      >
        <p>
          {agents.length === 1
            ? distinct(agents[0], d.agents)
            : agents.length + " Systeme ausgewählt"}
        </p>
        {plans.length ? (
          <Field label="Auftrag">
            <select name="plan">
              {plans.map(({ plan }) => (
                <option key={plan.id} value={plan.id}>
                  {plan.name}
                </option>
              ))}
            </select>
          </Field>
        ) : (
          <Note>Noch kein Auftrag für Vollbackups vorhanden.</Note>
        )}
      </Form>
    </Modal>
  );
}
export function EditDialog({ agent: a }: { agent: Agent }) {
  const { d, act } = useApp();
  const groups = [...new Set(d.agents.map((x) => x.group).filter(Boolean))];
  return (
    <Modal title={a.hostname + " bearbeiten"}>
      <Form
        label="Speichern"
        submit={(f) => act.edit(a, f.group, f.machine_type)}
      >
        <Field
          label="Geräteart"
          hint="Laptops werden erst gemeldet, wenn die Frist unter Verwaltung, Benachrichtigungen abgelaufen ist."
        >
          <select name="machine_type" defaultValue={a.machine_type ?? ""}>
            <option value="">Automatisch erkennen</option>
            <option value="server">Server</option>
            <option value="pc">PC</option>
            <option value="laptop">Laptop</option>
            <option value="vm">VM</option>
          </select>
        </Field>
        <Field
          label="Gruppe"
          hint="Aufträge können ganze Gruppen sichern. Leer = keine Gruppe."
        >
          <input
            name="group"
            list="groups"
            maxLength={80}
            defaultValue={a.group}
          />
        </Field>
        <datalist id="groups">
          {groups.map((g) => (
            <option key={g} value={g} />
          ))}
        </datalist>
      </Form>
    </Modal>
  );
}
export function RemoveDialog({ agent: a }: { agent: Agent }) {
  const { d, act } = useApp();
  const guests = d.agents.filter((x) => x.parentId === a.id).length,
    approval = d.user.delete_approval;
  // Ein Agent lässt sich nur deinstallieren, solange er erreichbar ist
  const [uninstall, pick] = useState(a.online && !a.parentId),
    [drop, choose] = useState(false);
  return (
    <Modal title={distinct(a, d.agents) + " entfernen"}>
      <Form
        danger
        label="Entfernen"
        submit={() => act.remove(a, uninstall, drop && !uninstall)}
      >
        {!a.parentId && (
          <div className="grid">
            <Choice
              on={uninstall}
              title={a.proxy ? "Verbindung trennen" : "Agent deinstallieren"}
              hint="Backups bleiben erhalten"
              off={!a.online && !a.proxy && "System ist offline"}
              pick={() => pick(true)}
            />
            <Choice
              on={!uninstall}
              title="Nur den Eintrag löschen"
              hint="Ein installierter Agent bleibt auf dem System"
              pick={() => pick(false)}
            />
          </div>
        )}
        {!uninstall && (
          <Check checked={drop} onChange={(e) => choose(e.target.checked)}>
            {approval
              ? "Auch das Löschen aller Backups dieses Systems beantragen"
              : "Auch alle Backups dieses Systems löschen"}
          </Check>
        )}
        {guests > 0 && (
          <Note tone="warn">
            {guests} VMs dieses Hosts verschwinden ebenfalls aus der Liste.
          </Note>
        )}
        {drop && !uninstall && (
          <Note tone="warn">
            {approval
              ? "Das System verschwindet sofort, die Backups erst nach der Freigabe durch einen zweiten Administrator."
              : `Die Backups von ${a.hostname} lassen sich danach nicht wiederherstellen.`}
          </Note>
        )}
      </Form>
    </Modal>
  );
}
