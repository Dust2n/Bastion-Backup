import { useEffect, useState } from "react";
import {
  ArrowUp,
  Download,
  File,
  Folder,
  Monitor,
  Files,
  Search,
  Server,
  Zap,
} from "lucide-react";
import { server } from "./api";
import { useApp, useRun } from "./app";
import { imageable } from "./inventory";
import type { Volumes } from "./actions";
import {
  date,
  distinct,
  from,
  number,
  oldRescue,
  size,
  type Agent,
  type Entry,
  type Rescue,
  type Snapshot,
  type Target,
} from "./model";
import { Check, Choice, Facts, Field, Modal, Note, State, Steps } from "./ui";

type Kind = "files" | "system" | "vm" | "instant";
const names = ["Backup-Stand", "Art", "Ziel", "Bestätigung"];
const labels: Record<Kind, string> = {
  files: "Einzelne Dateien und Ordner",
  system: "Ganzes System",
  vm: "Als neue virtuelle Maschine",
  instant: "Instant Recovery",
};
export const Verified = ({ s }: { s: Snapshot }) =>
  !s.verified ? (
    <State tone="off">Nicht geprüft</State>
  ) : s.verify_ok ? (
    <State tone="ok">Geprüft</State>
  ) : (
    <State tone="bad">Beschädigt</State>
  );

const GB = 2 ** 30;
/** So viel Arbeitsspeicher in GB kann eine neue VM bekommen. */
const targetKey = (t: Target) => t.agent_id + "/" + (t.node ?? "");
function mostMemory(t?: Target) {
  const max = t?.target.memory_max;
  return max == null ? 1024 : Math.floor((max / GB) * 2) / 2;
}
export default function RestoreWizard({
  agent,
  snapshot,
}: {
  agent?: Agent;
  snapshot?: Snapshot;
}) {
  const { d, act, can, close, go } = useApp();
  const { busy, error, run } = useRun();
  const sources = [
    ...d.agents.filter(imageable),
    ...(d.deleted ?? []).filter((a) => a.last_backup),
  ];
  // Sicherungen eines gelöschten Systems haben keinen Eintrag mehr in der Liste
  const first =
    agent ??
    sources.find(
      (a) =>
        a.id === snapshot?.agent_id ||
        a.parentId === (snapshot?.agent_id ?? "") ||
        a.hostname === snapshot?.hostname,
    ) ??
    sources.find((a) => a.last_backup) ??
    sources[0];
  const begin = snapshot ? 1 : 0;
  const [step, next] = useState(begin),
    [id, pick] = useState(first?.id ?? ""),
    [list, load] = useState<Snapshot[]>(),
    [failed, fail] = useState(""),
    [stand, choose] = useState<Snapshot | undefined>(snapshot),
    [guests, know] = useState<Volumes>(),
    [guest, pickGuest] = useState(""),
    [kind, use] = useState<Kind>("files");
  const [files, setFiles] = useState({
      volume: "",
      paths: [] as string[],
      agent: first?.id ?? "",
      other: false,
      target: "",
      overwrite: "rename",
    }),
    [system, setSystem] = useState({ mode: "media", delay: 60, message: "" }),
    [vm, setVm] = useState({
      target: "",
      mode: "test" as "test" | "new" | "replace",
      name: undefined as string | undefined,
      network: "",
      storage: "",
      csv: "",
      recovery: "",
      vlan: 0,
      cpus: 4,
      memory: 8,
      start: true,
    }),
    [targets, found] = useState<Target[]>(),
    [rescue, media] = useState<Rescue>(),
    [sure, confirm] = useState(false),
    [code, show] = useState("");
  const source = sources.find((a) => a.id === id);
  // Die Sicherung eines Hosts enthält mehrere VMs, wiederhergestellt wird eine
  const several = stand?.kind === "vm" && !stand.volume;
  const chosen =
    stand && several && guest ? { ...stand, volume: guest } : stand;
  const vmName =
    vm.name ?? (chosen?.volume ?? chosen?.hostname ?? "") + "-restore";
  const full =
    chosen?.kind === "files"
      ? "Nur aus einem Vollbackup möglich"
      : !can("restore") && "Nur für Restore-Operatoren und Administratoren";
  const off: Record<Kind, string | false> = {
    files:
      chosen?.kind === "vm" && "VM-Backups enthalten nur ganze Datenträger",
    system: full,
    vm: full,
    instant: server && "Im Server noch nicht verfügbar",
  };
  const host = targets?.find((t) => targetKey(t) === vm.target);
  const image = chosen?.kind === "image";
  const most = mostMemory(host);
  const place = host?.target.storages?.find((s) => s.name === vm.storage);
  // Proxmox-Speicher können verdichten, dort sagt die Größe nichts Sicheres
  const inside = guests?.find((g) => g.key === (chosen?.volume ?? ""));
  // Leere Bereiche einer VM belegen auf dem Ziel keinen Platz
  const needed =
    chosen?.kind === "vm" ? (inside?.used ?? 0) : (chosen?.bytes ?? 0);
  const tooBig =
    !vm.csv &&
    host?.target.kind !== "proxmox" &&
    !!place?.free &&
    needed > place.free;
  const tight =
    chosen?.kind === "vm" &&
    !vm.csv &&
    !!place?.free &&
    !tooBig &&
    (inside?.bytes ?? 0) > place.free;
  useEffect(() => {
    if (!source || (snapshot && id === first?.id)) return;
    let closed = false;
    load(undefined);
    fail("");
    act
      .snapshots(source)
      .then((x) => {
        if (closed) return;
        load(x);
        choose(x[0]);
      })
      .catch((e: Error) => !closed && fail(e.message));
    return () => {
      closed = true;
    };
  }, [id]);
  useEffect(() => {
    if (stand?.kind === "files") use("files");
    if (stand?.kind === "vm") use((k) => (k === "files" ? "vm" : k));
    know(undefined);
    pickGuest("");
    setVm((v) => ({ ...v, mode: "test" }));
    if (stand?.kind !== "vm") return;
    let closed = false;
    fail("");
    act
      .volumes(stand)
      .then((x) => {
        if (closed) return;
        know(x);
        if (several && x.length === 1) pickGuest(x[0].key);
      })
      .catch((e: Error) => !closed && fail(e.message));
    return () => {
      closed = true;
    };
  }, [stand?.id, several]);
  useEffect(() => {
    if ((kind !== "vm" && kind !== "instant") || targets) return;
    let closed = false;
    act
      .targets()
      .then((x) => {
        if (closed) return;
        found(x);
        const t = x.find((x) => x.online && (x.target.image_vm || !image));
        if (t) pickHost(t);
      })
      .catch((e: Error) => !closed && fail(e.message));
    return () => {
      closed = true;
    };
  }, [kind]);
  const rescued = kind === "system" || (kind === "vm" && image);
  useEffect(() => {
    if (!rescued || rescue) return;
    let closed = false;
    act
      .rescue()
      .then((x) => !closed && media(x))
      // Nur für den Hinweis. Ohne ihn geht die Wiederherstellung trotzdem
      .catch(() => {});
    return () => {
      closed = true;
    };
  }, [rescued]);
  const windows = source?.os === "windows";
  // Eine neue VM startet immer das Linux-Medium
  const old =
    rescued && source && oldRescue(rescue, windows && kind === "system");
  function pickHost(t: Target) {
    const nets = t.target.switches ?? t.target.bridges ?? [];
    const fast = t.target.storages?.find((s) => s.ssd && s.free > needed);
    setVm((v) => ({
      ...v,
      target: targetKey(t),
      network: "",
      storage: (fast ?? t.target.storages?.[0])?.name ?? "",
      csv: t.target.csvs?.[0]?.id ?? "",
      memory: Math.min(v.memory, Math.max(2, mostMemory(t))),
      recovery: nets[0] ?? "",
      vlan: 0,
    }));
  }
  if (code)
    return (
      <Modal title="Rettungsmedium starten">
        <p>
          Starte {chosen?.hostname} vom Rettungsmedium und gib dort diesen Code
          ein. Er gilt 48 Stunden.
        </p>
        <output className="code">{code}</output>
        <Note>
          Rettungsmedien stehen unter Verwaltung, Rettungssysteme bereit.
        </Note>
        <div className="actions">
          <button type="button" onClick={() => go("Aktivitäten")}>
            Aktivitäten öffnen
          </button>
          <button className="primary" onClick={close}>
            Fertig
          </button>
        </div>
      </Modal>
    );
  const receiver = d.agents.find((a) =>
    files.other ? a.id === files.agent : a.id === id,
  );
  // Gäste ohne eigenen Agent können keine Dateien zurückschreiben
  const writable = d.agents.filter((a) => !a.parentId && !a.proxy);
  const virtual = kind === "vm" || kind === "instant";
  const destructive =
    (kind === "system" && system.mode === "live") ||
    (kind === "vm" && vm.mode === "replace") ||
    (kind === "files" && files.overwrite === "always");
  const problem = [
    chosen ? "" : "Bitte einen Backup-Stand auswählen.",
    several && !guest
      ? "Bitte eine virtuelle Maschine auswählen."
      : off[kind]
        ? "Bitte eine Art der Wiederherstellung auswählen."
        : "",
    kind === "files"
      ? !files.paths.length
        ? "Bitte Dateien oder Ordner auswählen."
        : files.other && !files.target.trim()
          ? "Bitte einen Zielordner angeben."
          : !receiver || !writable.includes(receiver)
            ? "Bitte ein Zielsystem mit Agent auswählen."
            : ""
      : virtual
        ? !host || (image && !host.target.image_vm)
          ? "Bitte einen Zielhost auswählen."
          : !vmName.trim()
            ? "Bitte einen Namen angeben."
            : kind === "vm" && image && !vm.recovery
              ? "Der Host meldet kein Netzwerk für die Wiederherstellung."
              : tooBig
                ? `Auf ${place!.name} sind nur ${size(place!.free)} frei, das Backup braucht ${size(needed)}.`
                : image && most < 2
                  ? `Auf ${host.hostname} ist zu wenig Arbeitsspeicher frei. Bitte dort andere VMs beenden.`
                  : image && vm.memory > most
                    ? `Zu viel Arbeitsspeicher für ${host.hostname}.`
                    : ""
        : "",
    destructive && !sure ? "Bitte die Überschreibung bestätigen." : "",
  ][step];
  async function start() {
    if (!chosen) return;
    if (kind === "instant")
      return act.instant(chosen, vmName.trim(), host!.hostname);
    if (kind === "files")
      return act.restoreFiles(chosen, {
        agent: receiver!,
        volume: files.volume,
        paths: files.paths,
        target: files.other ? files.target.trim() : "",
        overwrite: files.overwrite,
      });
    if (kind === "system") {
      const media = await act.restoreImage(chosen, {
        mode: system.mode,
        delay_sec: system.delay,
        message: system.message.trim(),
        volume: image ? undefined : chosen.volume,
      });
      if (!media) return "Wiederherstellung eingereiht";
      show(media);
      return;
    }
    return act.restoreVm(
      chosen,
      {
        agent_id: host!.agent_id,
        ...(host!.node ? { node: host!.node } : {}),
        restore_mode: vm.mode,
        name: vmName.trim(),
        network: vm.mode === "test" ? "" : vm.network,
        start: vm.start,
        ...(vm.storage && !vm.csv ? { storage: vm.storage } : {}),
        ...(vm.csv ? { cluster: host!.target.cluster, csv: vm.csv } : {}),
        ...(image
          ? {
              recovery_switch: vm.recovery,
              recovery_vlan: vm.vlan,
              cpus: vm.cpus,
              memory_mib: vm.memory * 1024,
            }
          : {}),
      },
      host!.hostname,
    );
  }
  const overwritten =
    kind === "system"
      ? `Alle Daten auf ${chosen?.hostname} werden durch den Stand ${from(chosen?.time)} ersetzt.`
      : kind === "vm"
        ? `${vmName} übernimmt die Identität von ${chosen?.hostname}. Das Original muss ausgeschaltet bleiben.`
        : `Vorhandene Dateien auf ${receiver?.hostname} werden überschrieben.`;
  const nets = host?.target.switches ?? host?.target.bridges ?? [];
  return (
    <Modal wide title="Wiederherstellen" changed={step > begin}>
      <Steps names={names} step={step} />
      <form
        onSubmit={(e) => {
          e.preventDefault();
          if (problem) return;
          if (step < 3) next(step + 1);
          else
            void run(async () => {
              const text = await start();
              if (text) close();
              return text;
            });
        }}
      >
        <div className="step">
          {step === 0 && (
            <>
              <Field label="System">
                <select value={id} onChange={(e) => pick(e.target.value)}>
                  {sources.map((a) => (
                    <option key={a.id} value={a.id}>
                      {distinct(a, sources) + (a.gone ? " (gelöscht)" : "")}
                    </option>
                  ))}
                </select>
              </Field>
              {failed && <Note tone="bad">{failed}</Note>}
              {!list && !failed && !snapshot && <p>Wird geladen …</p>}
              {list && !list.length && (
                <Note>Für dieses System gibt es noch kein Backup.</Note>
              )}
              <div
                className="picker"
                role="radiogroup"
                aria-label="Backup-Stand"
              >
                {(list ?? (chosen ? [chosen] : [])).map((s) => (
                  <label key={s.id} className="check">
                    <input
                      type="radio"
                      name="snapshot"
                      checked={chosen?.id === s.id}
                      onChange={() => choose(s)}
                    />
                    <span>
                      {date(s.time)}
                      <small>
                        {s.new_bytes !== undefined && size(s.new_bytes) + " · "}
                        {s.plan_name || "Ohne Auftrag"}
                      </small>
                      {s.note && <small>{s.note}</small>}
                    </span>
                    <Verified s={s} />
                  </label>
                ))}
              </div>
            </>
          )}
          {step === 1 && chosen && (
            <>
              <p>
                {chosen.volume ?? chosen.hostname} · {date(chosen.time)}
              </p>
              {failed && <Note tone="bad">{failed}</Note>}
              {several && !failed && (
                <Field label="Virtuelle Maschine">
                  <select
                    value={guest}
                    onChange={(e) => pickGuest(e.target.value)}
                  >
                    <option value="">
                      {guests ? "Bitte wählen" : "Wird geladen …"}
                    </option>
                    {guests?.map((v) => (
                      <option key={v.key} value={v.key}>
                        {v.key}
                        {!!v.used && ` · ${size(v.used)}`}
                      </option>
                    ))}
                  </select>
                </Field>
              )}
              <div className="grid">
                {(
                  [
                    [
                      "files",
                      Files,
                      "Durchsuchen, zurückspielen oder herunterladen",
                    ],
                    ["system", Server, "Direkt oder über ein Rettungsmedium"],
                    ["vm", Monitor, "Auf Hyper-V, Proxmox oder ESXi"],
                    ["instant", Zap, "VM sofort aus dem Speicher starten"],
                  ] as const
                ).map(([key, Icon, hint]) => (
                  <Choice
                    key={key}
                    on={kind === key}
                    title={
                      <>
                        <Icon /> {labels[key]}
                      </>
                    }
                    hint={hint}
                    off={off[key]}
                    pick={() => {
                      use(key);
                      confirm(false);
                    }}
                  />
                ))}
              </div>
            </>
          )}
          {step === 2 && kind === "files" && chosen && (
            <>
              <Browser
                snapshot={chosen}
                volume={files.volume}
                paths={files.paths}
                change={(volume, paths) =>
                  setFiles((f) => ({ ...f, volume, paths }))
                }
              />
              <div className="grid">
                <Choice
                  on={!files.other}
                  title="Ursprünglicher Ort"
                  hint={chosen.hostname}
                  off={
                    !(source && writable.includes(source)) &&
                    "Das System hat keinen Agent"
                  }
                  pick={() => setFiles({ ...files, other: false })}
                />
                <Choice
                  on={files.other}
                  title="Anderes Ziel"
                  hint="System und Ordner wählen"
                  pick={() => setFiles({ ...files, other: true })}
                />
              </div>
              {files.other && (
                <div className="grid">
                  <Field label="Zielsystem">
                    <select
                      value={files.agent}
                      onChange={(e) =>
                        setFiles({ ...files, agent: e.target.value })
                      }
                    >
                      {writable.map((a) => (
                        <option key={a.id} value={a.id}>
                          {distinct(a, d.agents)}
                        </option>
                      ))}
                    </select>
                  </Field>
                  <Field label="Zielordner">
                    <input
                      value={files.target}
                      placeholder={
                        /windows/i.test(receiver?.os ?? "")
                          ? "C:\\Wiederherstellung"
                          : "/srv/wiederherstellung"
                      }
                      onChange={(e) =>
                        setFiles({ ...files, target: e.target.value })
                      }
                    />
                  </Field>
                </div>
              )}
              <Field label="Wenn eine Datei schon vorhanden ist">
                <select
                  value={files.overwrite}
                  onChange={(e) => {
                    setFiles({ ...files, overwrite: e.target.value });
                    confirm(false);
                  }}
                >
                  <option value="rename">Beide behalten</option>
                  <option value="never">Vorhandene Datei behalten</option>
                  <option value="always">Überschreiben</option>
                </select>
              </Field>
            </>
          )}
          {step === 2 && kind === "system" && chosen && (
            <>
              <div className="grid">
                <Choice
                  on={system.mode === "media"}
                  title="Rettungsmedium"
                  hint="Für neue Hardware oder wenn das System nicht mehr startet"
                  pick={() => setSystem({ ...system, mode: "media" })}
                />
                <Choice
                  on={system.mode === "live"}
                  title="Laufendes System zurücksetzen"
                  hint="Der Rechner startet neu und wird überschrieben"
                  off={
                    !image
                      ? "Bei VMs nur über das Rettungsmedium"
                      : (!source || source.hostname !== chosen.hostname) &&
                        "Das System ist nicht mehr angebunden"
                  }
                  pick={() => {
                    setSystem({ ...system, mode: "live" });
                    confirm(false);
                  }}
                />
              </div>
              {system.mode === "live" ? (
                <div className="grid">
                  <Field label="Neustart nach (Sekunden)">
                    <input
                      type="number"
                      min={0}
                      max={3600}
                      required
                      value={system.delay}
                      onChange={(e) =>
                        setSystem({ ...system, delay: +e.target.value })
                      }
                    />
                  </Field>
                  <Field label="Hinweis für angemeldete Benutzer">
                    <input
                      maxLength={200}
                      value={system.message}
                      onChange={(e) =>
                        setSystem({ ...system, message: e.target.value })
                      }
                    />
                  </Field>
                </div>
              ) : (
                <Note>
                  Nach dem Start erhältst du einen Code. Er wird am
                  Rettungsmedium eingegeben.
                </Note>
              )}
            </>
          )}
          {step === 2 && virtual && (
            <>
              {failed && <Note tone="bad">{failed}</Note>}
              {!targets && !failed && <p>Hosts werden geladen …</p>}
              {targets && !targets.length && (
                <Note>
                  Kein Host für neue VMs vorhanden. Füge unter Systeme einen
                  Hyper-V-, Proxmox- oder ESXi-Host oder ein vCenter hinzu.
                </Note>
              )}
              {!!targets?.length && (
                <>
                  <div className="grid">
                    <Field label="Zielhost">
                      <select
                        value={vm.target}
                        onChange={(e) =>
                          pickHost(
                            targets.find(
                              (t) => targetKey(t) === e.target.value,
                            )!,
                          )
                        }
                      >
                        {!host && <option value="">Bitte wählen</option>}
                        {targets.map((t) => (
                          <option
                            key={targetKey(t)}
                            value={targetKey(t)}
                            disabled={
                              !t.online || (image && !t.target.image_vm)
                            }
                          >
                            {t.hostname}
                            {t.node && t.target.cluster
                              ? " · " + t.target.cluster
                              : ""}
                            {t.online ? "" : " (nicht verfügbar)"}
                          </option>
                        ))}
                      </select>
                    </Field>
                    <Field label="Name der VM">
                      <input
                        maxLength={64}
                        value={vmName}
                        onChange={(e) => setVm({ ...vm, name: e.target.value })}
                      />
                    </Field>
                  </div>
                  {kind === "instant" ? (
                    <Note>
                      Die VM startet direkt aus dem Backup. Danach werden die
                      Daten im laufenden Betrieb auf den Host übertragen.
                    </Note>
                  ) : (
                    <>
                      <div className="grid three">
                        <Choice
                          on={vm.mode === "test"}
                          title="Test"
                          hint="Ohne Netzwerk"
                          pick={() => setVm({ ...vm, mode: "test" })}
                        />
                        <Choice
                          on={vm.mode === "new"}
                          title="Neue Maschine"
                          hint="Original bleibt in Betrieb"
                          pick={() =>
                            setVm({ ...vm, mode: "new", network: "" })
                          }
                        />
                        <Choice
                          on={vm.mode === "replace"}
                          title="Original ersetzen"
                          hint="Original muss seit 10 Minuten aus sein"
                          off={
                            image &&
                            !!chosen?.imported &&
                            "Bei importierten Backups nicht möglich"
                          }
                          pick={() => {
                            setVm({ ...vm, mode: "replace" });
                            confirm(false);
                          }}
                        />
                      </div>
                      <div className="grid">
                        {!!host?.target.storages?.length && !vm.csv && (
                          <Field label="Speicher auf dem Host">
                            <select
                              value={vm.storage}
                              onChange={(e) =>
                                setVm({ ...vm, storage: e.target.value })
                              }
                            >
                              {host.target.storages.map((s) => (
                                <option key={s.name} value={s.name}>
                                  {s.name}
                                  {s.ssd !== undefined &&
                                    ` · ${s.ssd ? "SSD" : "Festplatte"}`}
                                  {s.free ? ` · ${size(s.free)} frei` : ""}
                                </option>
                              ))}
                            </select>
                          </Field>
                        )}
                        {!!host?.target.csvs?.length && (
                          <Field label="Clusterspeicher">
                            <select
                              value={vm.csv}
                              onChange={(e) =>
                                setVm({ ...vm, csv: e.target.value })
                              }
                            >
                              {host.target.csvs.map((c) => (
                                <option key={c.id} value={c.id}>
                                  {c.path} · {size(c.free)} frei
                                </option>
                              ))}
                            </select>
                          </Field>
                        )}
                        {vm.mode !== "test" && (
                          <Field
                            label="Netzwerk"
                            hint={
                              vm.mode === "new" &&
                              !image &&
                              "Erst im Gast umbenennen, dann verbinden."
                            }
                          >
                            <select
                              value={vm.network}
                              disabled={vm.mode === "new" && !image}
                              onChange={(e) =>
                                setVm({ ...vm, network: e.target.value })
                              }
                            >
                              <option value="">Nicht verbinden</option>
                              {nets.map((n) => (
                                <option key={n}>{n}</option>
                              ))}
                            </select>
                          </Field>
                        )}
                        {image && (
                          <>
                            <Field
                              label="Netzwerk während der Wiederherstellung"
                              hint="Braucht DHCP und Zugriff auf den Backup-Server"
                            >
                              <select
                                value={vm.recovery}
                                onChange={(e) =>
                                  setVm({ ...vm, recovery: e.target.value })
                                }
                              >
                                {nets.map((n) => (
                                  <option key={n}>{n}</option>
                                ))}
                              </select>
                            </Field>
                            {host?.target.kind !== "vmware" && (
                              <Field label="VLAN dieses Netzwerks">
                                <input
                                  type="number"
                                  min={1}
                                  max={4094}
                                  placeholder="keins"
                                  value={vm.vlan || ""}
                                  onChange={(e) =>
                                    setVm({ ...vm, vlan: +e.target.value })
                                  }
                                />
                              </Field>
                            )}
                            <Field label="Prozessorkerne">
                              <input
                                type="number"
                                min={1}
                                max={64}
                                required
                                value={vm.cpus}
                                onChange={(e) =>
                                  setVm({ ...vm, cpus: +e.target.value })
                                }
                              />
                            </Field>
                            <Field
                              label="Arbeitsspeicher (GB)"
                              hint={
                                most >= 2 &&
                                !!host?.target.memory &&
                                `Höchstens ${number(most, 1)} von ${number(host.target.memory / GB, 0)} GB`
                              }
                            >
                              <input
                                type="number"
                                min={2}
                                max={Math.max(2, most)}
                                step={0.5}
                                required
                                value={vm.memory}
                                onChange={(e) =>
                                  setVm({ ...vm, memory: +e.target.value })
                                }
                              />
                            </Field>
                          </>
                        )}
                      </div>
                      <Check
                        checked={vm.start}
                        onChange={(e) =>
                          setVm({ ...vm, start: e.target.checked })
                        }
                      >
                        VM nach der Wiederherstellung starten
                      </Check>
                    </>
                  )}
                </>
              )}
            </>
          )}
          {step === 3 && chosen && (
            <>
              <Facts
                rows={[
                  ["System", chosen.volume ?? chosen.hostname],
                  ["Backup-Stand", date(chosen.time)],
                  ["Art", labels[kind]],
                  kind === "files" && [
                    "Auswahl",
                    files.paths.slice(0, 3).join(", ") +
                      (files.paths.length > 3
                        ? ` und ${files.paths.length - 3} weitere`
                        : ""),
                  ],
                  [
                    "Ziel",
                    kind === "files"
                      ? (receiver && distinct(receiver, d.agents)) +
                        (files.other
                          ? " · " + files.target
                          : " · ursprünglicher Ort")
                      : kind === "system"
                        ? system.mode === "live"
                          ? chosen.hostname
                          : "Rechner mit Rettungsmedium"
                        : vmName + " auf " + host?.hostname,
                  ],
                  kind === "vm" &&
                    !!place &&
                    !vm.csv && ["Speicher", place.name],
                ]}
              />
              {chosen.verified && !chosen.verify_ok ? (
                <Note tone="bad">
                  Die letzte Prüfung dieses Backups ist fehlgeschlagen.{" "}
                  {chosen.verify_msg}
                </Note>
              ) : null}
              {old && (
                <Note tone="warn">
                  Das Rettungssystem ist nicht aktuell: Version {old.has},
                  aktuell ist {old.now}. Neu erstellen unter Verwaltung,
                  Rettungssysteme.
                </Note>
              )}
              {kind === "vm" && tight && (
                <Note tone="warn">
                  Die Platten der VM können auf {size(inside!.bytes)} wachsen.
                  Auf {place!.name} sind nur {size(place!.free)} frei.
                </Note>
              )}
              {destructive && (
                <>
                  <Note tone="warn">{overwritten}</Note>
                  <Check
                    checked={sure}
                    onChange={(e) => confirm(e.target.checked)}
                  >
                    {kind === "files" ? (
                      <>
                        Vorhandene Dateien auf <b>{receiver?.hostname}</b>{" "}
                        überschreiben
                      </>
                    ) : (
                      <>
                        <b>{chosen.hostname}</b>{" "}
                        {kind === "vm"
                          ? "ersetzen"
                          : "vollständig überschreiben"}
                      </>
                    )}
                  </Check>
                </>
              )}
            </>
          )}
        </div>
        {error && <Note tone="bad">{error}</Note>}
        <div className="actions">
          {problem && <small>{problem}</small>}
          {step > 0 && (
            <button type="button" onClick={() => next(step - 1)}>
              Zurück
            </button>
          )}
          <button
            className={destructive && step === 3 ? "primary danger" : "primary"}
            disabled={!!problem || busy}
          >
            {step < 3
              ? "Weiter"
              : busy
                ? "Bitte warten"
                : "Wiederherstellung starten"}
          </button>
        </div>
      </form>
    </Modal>
  );
}
// Dateien eines Sicherungsstands durchsuchen und auswählen
function Browser({
  snapshot: s,
  volume,
  paths,
  change,
}: {
  snapshot: Snapshot;
  volume: string;
  paths: string[];
  change: (volume: string, paths: string[]) => void;
}) {
  const { act } = useApp();
  const [volumes, load] = useState<Volumes>(),
    [path, open] = useState(""),
    [q, query] = useState(""),
    [term, search] = useState(""),
    [result, show] = useState<{ entries: Entry[]; total: number }>(),
    [error, fail] = useState("");
  useEffect(() => {
    let closed = false;
    act
      .volumes(s)
      .then((v) => {
        if (closed) return;
        load(v);
        if (!v.some((x) => x.key === volume)) change(v[0]?.key ?? "", []);
      })
      .catch((e: Error) => !closed && fail(e.message));
    return () => {
      closed = true;
    };
  }, [s.id]);
  useEffect(() => {
    if (!volume) return;
    let closed = false;
    show(undefined);
    fail("");
    act
      .files(s, volume, path, term)
      .then((r) => !closed && show(r))
      .catch((e: Error) => !closed && fail(e.message));
    return () => {
      closed = true;
    };
  }, [s.id, volume, path, term]);
  const flip = (p: string) =>
    change(
      volume,
      paths.includes(p) ? paths.filter((x) => x !== p) : [...paths, p],
    );
  // Ein ausgewählter Ordner enthält alles darunter
  const covered = (p: string) => paths.some((x) => p.startsWith(x + "/"));
  return (
    <>
      <div className="tools">
        <select
          aria-label="Volume"
          value={volume}
          onChange={(e) => {
            open("");
            query("");
            search("");
            change(e.target.value, []);
          }}
        >
          {volumes?.map((v) => (
            <option key={v.key} value={v.key}>
              {v.key} {v.label ?? ""} · {size(v.bytes)}
            </option>
          ))}
        </select>
        <input
          type="search"
          aria-label="Dateien suchen"
          placeholder="Datei suchen …"
          value={q}
          onChange={(e) => {
            query(e.target.value);
            if (!e.target.value) search("");
          }}
          onKeyDown={(e) => {
            if (e.key !== "Enter") return;
            e.preventDefault();
            if (q.trim().length > 1) search(q.trim());
          }}
        />
        <button
          type="button"
          disabled={q.trim().length < 2}
          onClick={() => search(q.trim())}
        >
          <Search /> Suchen
        </button>
        <small>{paths.length} ausgewählt</small>
      </div>
      {error && <Note tone="bad">{error}</Note>}
      <div className="picker files">
        {!term && path && (
          <button
            type="button"
            onClick={() => open(path.split("/").slice(0, -1).join("/"))}
          >
            <ArrowUp /> {path}
          </button>
        )}
        {!result && !error && <p>Wird geladen …</p>}
        {result?.entries.map((e) => (
          <div key={e.path}>
            <input
              type="checkbox"
              aria-label={e.name}
              checked={paths.includes(e.path) || covered(e.path)}
              disabled={covered(e.path)}
              onChange={() => flip(e.path)}
            />
            {e.type === "d" ? (
              <button
                type="button"
                onClick={() => {
                  query("");
                  search("");
                  open(e.path);
                }}
              >
                <Folder /> {term ? e.path : e.name}
              </button>
            ) : (
              <span>
                <File /> {term ? e.path : e.name}
              </span>
            )}
            <small>{e.type === "d" ? "" : size(e.size)}</small>
            {server && (
              <a
                aria-label={e.name + " herunterladen"}
                title={
                  e.type === "d" ? "Als ZIP herunterladen" : "Herunterladen"
                }
                href={
                  "/api/snapshots/" +
                  s.id +
                  "/download?" +
                  new URLSearchParams({ vol: volume, path: e.path })
                }
                download
              >
                <Download />
              </a>
            )}
          </div>
        ))}
        {result && !result.entries.length && (
          <p>{term ? "Keine Treffer." : "Dieser Ordner ist leer."}</p>
        )}
        {result && result.total > result.entries.length && (
          <p>
            {number(result.entries.length)} von {number(result.total)}{" "}
            Einträgen. Bitte die Suche verwenden.
          </p>
        )}
      </div>
    </>
  );
}
