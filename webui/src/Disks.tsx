import { useEffect, useState } from "react";
import { useApp } from "./app";
import {
  layouts,
  size,
  suggest,
  type Disk,
  type DiskList,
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

export function DiskSetup({ change }: { change: (s?: Setup) => void }) {
  const { data, error } = useDisks();
  const [picked, pick] = useState<string[]>([]),
    [level, choose] = useState(""),
    [fs, format] = useState("ext4"),
    [keep, retain] = useState("");
  const disks = data?.disks.filter(usable) ?? [];
  useEffect(() => {
    if (data) pick(suggest(data.disks).map((d) => d.name));
  }, [data]);
  const mine = disks.filter((d) => picked.includes(d.name)),
    options = layouts(mine),
    chosen = options.find((o) => o.level === level) ?? options[0];
  useEffect(() => {
    change(
      keep
        ? { keep }
        : chosen && { level: chosen.level, fs, disks: mine.map(ident) },
    );
  }, [keep, chosen?.level, fs, picked, data]);
  if (error) return <Note tone="bad">{error}</Note>;
  if (!data) return <p>Festplatten werden gelesen</p>;
  if (!disks.length)
    return (
      <Note>
        Keine freie Festplatte gefunden. Die Platte mit dem Betriebssystem und
        eingehängte Platten lassen sich nicht auswählen.
      </Note>
    );
  return (
    <>
      {data.keep.length > 0 && (
        <div className="grid">
          <Choice
            on={!keep}
            title="Neu einrichten"
            hint="Löscht die gewählten Platten"
            pick={() => retain("")}
          />
          {data.keep.map((k) => (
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
            <legend>Festplatten</legend>
            {disks.map((d) => (
              <DiskRow
                key={d.name}
                d={d}
                on={picked.includes(d.name)}
                toggle={() =>
                  pick(
                    picked.includes(d.name)
                      ? picked.filter((n) => n !== d.name)
                      : [...picked, d.name],
                  )
                }
              />
            ))}
          </fieldset>
          {options.length > 0 && (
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
export function StoreDisks({ store }: { store: Volume }) {
  const { can, open } = useApp();
  const wanted = can("admin") && ["local", "disk"].includes(store.kind);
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
                  "Betriebsstunden",
                  d.smart.hours.toLocaleString("de-DE"),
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
