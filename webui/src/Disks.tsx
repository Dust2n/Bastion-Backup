import { useEffect, useState, type RefObject } from "react";
import { useApp } from "./app";
import {
  layouts,
  number,
  size,
  suggest,
  uptime,
  type Disk,
  type DiskList,
  type Portal,
  type Volume,
} from "./model";
import { Choice, Facts, Field, Form, Modal, Note, State } from "./ui";

export function useDisks(wanted = true) {
  const { act } = useApp();
  const [data, load] = useState<DiskList>(),
    [error, fail] = useState("");
  useEffect(() => {
    if (wanted)
      act.disks().then(load, (e) => fail(e instanceof Error ? e.message : ""));
  }, [wanted]);
  return { data, error };
}

const title = (d: Disk) => `${d.model || d.name} · ${size(d.size)} ${d.kind}`;
const usable = (d: Disk) => d.state === "free" || d.state === "data";
// Nur was auffällt oder bei der Wahl hilft
const remark = (d: Disk) =>
  [
    d.name,
    d.serial,
    d.usb && "USB",
    d.state === "data" && "enthält Daten",
    d.smart?.state === "bad" && "meldet einen Defekt",
    d.smart?.state === "warn" && "auffällige SMART-Werte",
  ]
    .filter(Boolean)
    .join(" · ");

function DiskRow({
  d,
  on,
  toggle,
  single,
}: {
  d: Disk;
  on: boolean;
  toggle: () => void;
  single?: boolean;
}) {
  return (
    <label className="check drive">
      <input
        type={single ? "radio" : "checkbox"}
        checked={on}
        onChange={toggle}
      />
      <span>
        {title(d)}
        <small>{remark(d)}</small>
      </span>
    </label>
  );
}

export type Setup = {
  level?: string;
  fs?: string;
  disks?: Pick<Disk, "name" | "serial" | "size">[];
  keep?: string;
  // Eingehängte Platte: wird als Ordner verwendet
  path?: string;
};
const ident = ({ name, serial, size }: Disk) => ({ name, serial, size });

function Erase({ disks }: { disks: Disk[] }) {
  return (
    <label className="check">
      <input type="checkbox" required />
      Alle Daten auf {disks.map((d) => d.name).join(", ")} löschen
    </label>
  );
}

// Ein iSCSI-Laufwerk verbinden. Eingerichtet wird es wie eine Festplatte
export function TargetSetup({
  change,
  open,
}: {
  change: (s?: Setup) => void;
  // Verbundenes Ziel, solange daraus noch kein Speicherziel geworden ist
  open: RefObject<Portal | undefined>;
}) {
  const { act } = useApp();
  const [address, write] = useState(""),
    [targets, list] = useState<Portal[]>([]),
    [chosen, choose] = useState<Portal>(),
    [user, name] = useState(""),
    [password, secret] = useState(""),
    [disks, connected] = useState<string[]>(),
    [busy, work] = useState(false),
    [error, fail] = useState("");
  // Abgebrochen: das Ziel wieder trennen
  useEffect(
    () => () => {
      if (open.current) act.disconnectTarget(open.current).catch(() => {});
    },
    [],
  );
  async function run(job: () => Promise<void>) {
    fail("");
    work(true);
    try {
      await job();
    } catch (e) {
      fail((e as Error).message);
    }
    work(false);
  }
  const find = () =>
    run(async () => {
      list([]);
      choose(undefined);
      const { targets } = await act.findTargets(address);
      list(targets);
      choose(targets[0]);
    });
  const connect = () =>
    run(async () => {
      const r = await act.connectTarget(chosen!, user.trim(), password);
      open.current = chosen;
      connected(r.disks);
    });
  if (disks) return <DiskSetup change={change} only={disks} />;
  return (
    <>
      <Field label="Adresse des NAS">
        <span className="join">
          <input
            value={address}
            onChange={(e) => write(e.target.value)}
            onKeyDown={(e) => {
              if (e.key !== "Enter") return;
              e.preventDefault();
              if (address.trim() && !busy) void find();
            }}
            placeholder="192.0.2.10"
          />
          <button
            type="button"
            disabled={busy || !address.trim()}
            onClick={find}
          >
            {busy && !chosen ? "Bitte warten" : "Suchen"}
          </button>
        </span>
      </Field>
      {targets.length > 0 && (
        <>
          <fieldset className="drives">
            <legend>Ziel</legend>
            {targets.map((t) => (
              <label className="check drive" key={t.target}>
                <input
                  type="radio"
                  checked={t === chosen}
                  onChange={() => choose(t)}
                />
                <span>
                  {t.target}
                  <small>{t.address}</small>
                </span>
              </label>
            ))}
          </fieldset>
          <div className="grid">
            <Field label="Benutzer (CHAP)">
              <input
                value={user}
                autoComplete="off"
                placeholder="Ohne Anmeldung"
                onChange={(e) => name(e.target.value)}
              />
            </Field>
            <Field label="Passwort">
              <input
                type="password"
                value={password}
                autoComplete="new-password"
                onChange={(e) => secret(e.target.value)}
              />
            </Field>
          </div>
          <div className="join">
            <button type="button" disabled={busy} onClick={connect}>
              {busy ? "Bitte warten" : "Verbinden"}
            </button>
          </div>
        </>
      )}
      {error && <Note tone="bad">{error}</Note>}
    </>
  );
}

export function DiskSetup({
  change,
  only,
}: {
  change: (s?: Setup) => void;
  // Laufwerke eines iSCSI-Ziels, davon lässt sich eines wählen
  only?: string[];
}) {
  const { data, error } = useDisks();
  const [picked, pick] = useState<string[]>([]),
    [level, choose] = useState(""),
    [fs, format] = useState("ext4"),
    [keep, retain] = useState("");
  const here = (name: string) =>
    only
      ? only.includes(name)
      : !data?.disks.some((d) => d.name === name && d.target);
  const disks = data?.disks.filter((d) => usable(d) && here(d.name)) ?? [],
    kept = data?.keep.filter((k) => k.disks.every(here)) ?? [],
    mounted = (!only && data?.mounted) || [];
  useEffect(() => {
    // Liegen auf dem Laufwerk schon Daten, ist Behalten vorgewählt
    if (only && kept.length) retain(kept[0].id);
    if (!disks.length && mounted.length) retain(mounted[0].path);
    if (data)
      pick((only ? disks.slice(0, 1) : suggest(disks)).map((d) => d.name));
  }, [data]);
  const mine = disks.filter((d) => picked.includes(d.name)),
    options = layouts(mine),
    chosen = options.find((o) => o.level === level) ?? options[0];
  useEffect(() => {
    change(
      keep.startsWith("/")
        ? { path: keep }
        : keep
          ? { keep }
          : chosen && { level: chosen.level, fs, disks: mine.map(ident) },
    );
  }, [keep, chosen?.level, fs, picked, data]);
  if (error) return <Note tone="bad">{error}</Note>;
  if (!data) return <p>Festplatten werden gelesen</p>;
  if (!disks.length && !mounted.length)
    return (
      <Note>
        {only
          ? "Das Laufwerk auf diesem Ziel wird bereits benutzt."
          : "Keine freie Festplatte gefunden. Die Platte mit dem Betriebssystem und eingehängte Platten lassen sich nicht auswählen."}
      </Note>
    );
  return (
    <>
      {kept.length + mounted.length > 0 && (
        <div className="grid">
          {disks.length > 0 && (
            <Choice
              on={!keep}
              title="Neu einrichten"
              hint="Löscht die gewählten Platten"
              pick={() => retain("")}
            />
          )}
          {mounted.map((m) => (
            <Choice
              key={m.path}
              on={keep === m.path}
              title={m.path}
              hint={`Eingehängt, ${size(m.free)} frei, Daten bleiben`}
              pick={() => retain(m.path)}
            />
          ))}
          {kept.map((k) => (
            <Choice
              key={k.id}
              on={keep === k.id}
              title="Daten behalten"
              hint={`${k.disks.join(", ")} · ${k.id.startsWith("raid:") ? "RAID" : k.label || k.fs}`}
              pick={() => retain(k.id)}
            />
          ))}
        </div>
      )}
      {!keep && (
        <>
          <fieldset className="drives">
            <legend>{only ? "Laufwerk" : "Festplatten"}</legend>
            {disks.map((d) => (
              <DiskRow
                key={d.name}
                d={d}
                single={!!only}
                on={picked.includes(d.name)}
                toggle={() =>
                  pick(
                    only
                      ? [d.name]
                      : picked.includes(d.name)
                        ? picked.filter((n) => n !== d.name)
                        : [...picked, d.name],
                  )
                }
              />
            ))}
          </fieldset>
          {!only && options.length > 0 && (
            <div className="grid">
              {options.map((o, i) => (
                <Choice
                  key={o.level}
                  on={o === chosen}
                  title={o.name + (i ? "" : " · Empfohlen")}
                  hint={`${size(o.usable)} nutzbar, ${o.safety}`}
                  pick={() => choose(o.level)}
                />
              ))}
            </div>
          )}
          {mine.length > 0 && (
            <Field label="Dateisystem">
              <select value={fs} onChange={(e) => format(e.target.value)}>
                <option value="ext4">ext4 · Empfohlen</option>
                <option value="xfs">XFS · für sehr große Speicher</option>
                <option value="btrfs">Btrfs · mit eigenen Prüfsummen</option>
              </select>
            </Field>
          )}
          {mine.length > 0 && (
            <Erase key={mine.map((d) => d.name).join()} disks={mine} />
          )}
        </>
      )}
    </>
  );
}

const health = { ok: "In Ordnung", warn: "Auffällig", bad: "Defekt" };
// Zustand der Festplatten auf der Übersicht. Virtuelle melden keinen
export function Health() {
  const { d, can, open } = useApp();
  const { data } = useDisks(can("admin"));
  const disks = data?.disks.filter((x) => x.smart) ?? [];
  if (!disks.length) return null;
  return (
    <section className="panel">
      <h2>Zustand der Festplatten</h2>
      <div className="health">
        {disks.map((x) => {
          const s = x.smart!;
          const store = d.stores.find((v) => x.storages.includes(v.id));
          const facts = [
            !!s.sectors && number(s.sectors) + " fehlerhafte Sektoren",
            s.worn != null && s.worn + " % abgenutzt",
            !!s.temperature && s.temperature + " °C",
            s.hours != null && uptime(s.hours),
          ];
          const text = (
            <>
              <span>{title(x)}</span>
              <State tone={s.state}>{health[s.state]}</State>
              <small>{facts.filter(Boolean).join(" · ")}</small>
            </>
          );
          return store ? (
            <button
              key={x.name}
              onClick={() => open({ name: "volume", id: store.id })}
            >
              {text}
            </button>
          ) : (
            <div key={x.name}>{text}</div>
          );
        })}
      </div>
    </section>
  );
}
export function StoreDisks({ store }: { store: Volume }) {
  const { can, open } = useApp();
  const wanted =
    can("admin") && ["local", "disk", "iscsi"].includes(store.kind);
  const { data } = useDisks(wanted);
  const disks = data?.disks.filter((d) => d.storages.includes(store.id)) ?? [];
  const raid = data?.raids[disks.find((d) => d.raid)?.raid ?? ""];
  return (
    <>
      {raid && raid.missing > 0 && raid.action !== "recover" && (
        <Note tone="bad">
          Eine Festplatte ist ausgefallen. Die Backups sind noch da, aber beim
          nächsten Ausfall droht Datenverlust.
          <button onClick={() => open({ name: "replace", store })}>
            Platte ersetzen
          </button>
        </Note>
      )}
      {raid && (
        <Facts
          rows={[
            ["Aufteilung", raid.level.toUpperCase().replace("RAID", "RAID ")],
            raid.action !== "idle" && [
              "Abgleich",
              raid.percent == null ? "Läuft" : Math.floor(raid.percent) + " %",
            ],
          ]}
        />
      )}
      <div className="blocks">
        {disks.map((d) => (
          <section className="block" key={d.name}>
            <h3>{title(d)}</h3>
            <Facts
              rows={[
                ["Seriennummer", d.serial],
                !!d.smart && [
                  "Zustand",
                  <State tone={d.smart.state}>{health[d.smart.state]}</State>,
                ],
                !!d.smart?.sectors && [
                  "Fehlerhafte Sektoren",
                  String(d.smart.sectors),
                ],
                d.smart?.worn != null && ["Abnutzung", d.smart.worn + " %"],
                !!d.smart?.temperature && [
                  "Temperatur",
                  d.smart.temperature + " °C",
                ],
                d.smart?.hours != null && [
                  "Betriebszeit",
                  uptime(d.smart.hours),
                ],
              ]}
            />
          </section>
        ))}
      </div>
    </>
  );
}

export function ReplaceDialog({ store }: { store: Volume }) {
  const { act } = useApp();
  const { data, error } = useDisks();
  const [name, pick] = useState("");
  // Eine kleinere Platte nimmt das RAID nicht an
  const need = Math.min(
    ...(data?.disks ?? [])
      .filter((d) => d.storages.includes(store.id))
      .map((d) => d.size),
  );
  const disks =
      data?.disks.filter((d) => usable(d) && d.size > need * 0.99) ?? [],
    chosen = disks.find((d) => d.name === name);
  return (
    <Modal title="Platte ersetzen">
      <Form
        label="Ersetzen"
        danger
        off={!chosen}
        submit={() => act.replaceDisk(store, ident(chosen!))}
      >
        {error && <Note tone="bad">{error}</Note>}
        {data && !disks.length && (
          <Note>
            Keine passende freie Festplatte gefunden. Sie muss mindestens so
            groß sein wie die anderen im RAID.
          </Note>
        )}
        <fieldset className="drives">
          {disks.map((d) => (
            <DiskRow
              key={d.name}
              d={d}
              single
              on={name === d.name}
              toggle={() => pick(d.name)}
            />
          ))}
        </fieldset>
        {chosen && <Erase key={name} disks={[chosen]} />}
      </Form>
    </Modal>
  );
}
