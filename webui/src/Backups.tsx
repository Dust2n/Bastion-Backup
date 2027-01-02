import { useState } from "react";
import {
  FileDown,
  History,
  Lock,
  LockOpen,
  ShieldCheck,
  StickyNote,
  Trash2,
} from "lucide-react";
import { server } from "./api";
import { useApp, useQuick } from "./app";
import {
  byName,
  date,
  distinct,
  from,
  kinds,
  now,
  size,
  type Snapshot,
} from "./model";
import { Verified } from "./Restore";
import {
  Actions,
  Facts,
  Field,
  Form,
  List,
  Menu,
  Modal,
  Note,
  Tabs,
  Two,
  useSort,
} from "./ui";

// Adresse der Liste mit den Backups eines Speicherziels
const prefix = "Speicherziel ";
export const storeTab = (id: number) => prefix + id;
export default function Backups({ tab }: { tab: string }) {
  const { open, can, go } = useApp();
  return (
    <section className="panel list">
      <Actions>
        <>
          {can("admin") && (
            <button onClick={() => open({ name: "import" })}>
              Datei importieren
            </button>
          )}
          {can("files") && (
            <button
              className="primary"
              onClick={() => open({ name: "restore" })}
            >
              Wiederherstellen
            </button>
          )}
        </>
      </Actions>
      {/* Die Reiter Tests und Acronis-Import hängt der Server an */}
      {server && can("admin") && (
        <Tabs tabs={["Liste"]} tab="Liste" go={() => go("Backups", "", true)} />
      )}
      <Snapshots store={Number(tab.slice(prefix.length)) || 0} />
    </section>
  );
}
// Das Backup eines Hosts heißt nach seinen VMs, sonst sähen alle gleich aus
const titleOf = (s: Snapshot) => {
  const vms = s.vms ?? [];
  return vms.length > 2
    ? `${vms[0]} und ${vms.length - 1} weitere`
    : vms.join(", ") || s.hostname;
};
const locked = (s: Snapshot) => (s.locked_until ?? 0) > now();
function useSnapshotActions() {
  const { d, act, open, can } = useApp();
  const approval = d.user.delete_approval;
  const run = useQuick();
  const remove = (s: Snapshot) =>
    open({
      name: "confirm",
      title: approval ? "Löschung beantragen" : "Backup löschen",
      text: approval
        ? `Löschung des Backups von ${titleOf(s)} ${from(s.time)} beantragen? Ein zweiter Administrator muss zustimmen.`
        : `Backup von ${titleOf(s)} ${from(s.time)} endgültig löschen? Es lässt sich danach nicht wiederherstellen.`,
      label: approval ? "Löschung beantragen" : "Endgültig löschen",
      danger: true,
      run: () => act.drop(s),
    });
  return (s: Snapshot) => [
    can("files") && {
      name: "Wiederherstellen",
      icon: History,
      run: () => open({ name: "restore", snapshot: s }),
    },
    can("files") && {
      name: "Integrität prüfen",
      icon: ShieldCheck,
      run: () => void run(() => act.verify(s)),
    },
    can("restore") && {
      name: "Exportieren",
      icon: FileDown,
      run: () => open({ name: "export", snapshot: s }),
    },
    can("operator") && {
      name: s.note ? "Notiz bearbeiten" : "Notiz hinzufügen",
      icon: StickyNote,
      run: () => open({ name: "note", snapshot: s }),
    },
    can("operator") && {
      name: s.keep ? "Aufbewahrung aufheben" : "Dauerhaft aufbewahren",
      icon: s.keep ? LockOpen : Lock,
      run: () => void run(() => act.keep(s, !s.keep)),
    },
    can("admin") && {
      name: approval ? "Löschung beantragen" : "Löschen",
      icon: Trash2,
      danger: true,
      off: s.keep
        ? "Wird dauerhaft aufbewahrt"
        : locked(s) && "Gesperrt bis " + date(s.locked_until!),
      run: () => remove(s),
    },
  ];
}
function Snapshots({ store }: { store: number }) {
  const { d, open, go, filters, filter } = useApp();
  const items = useSnapshotActions();
  const state = filters.status ?? "";
  const sort = useSort("Zeitpunkt", { System: 1, Zeitpunkt: -1, Größe: -1 });
  const list = (d.snapshots ?? []).filter(
    (s) =>
      (!store || s.storage_id === store) &&
      (!state ||
        (state === "keep"
          ? s.keep
          : state === "bad"
            ? !!s.verified && !s.verify_ok
            : !s.verified)),
  );
  const name = (s: Snapshot) => {
    const agent = d.agents.find((a) => a.id === s.agent_id);
    if (s.vms?.length) return titleOf(s);
    return agent?.hostname === s.hostname
      ? distinct(agent, d.agents)
      : s.hostname;
  };
  return (
    <List
      heads={["System", "Zeitpunkt", "Größe", "Prüfung", "Aktionen"]}
      sort={sort}
      find={(q) =>
        list
          .filter((s) =>
            [s.hostname, s.plan_name, s.note, ...(s.vms ?? [])]
              .join(" ")
              .toLowerCase()
              .includes(q),
          )
          .sort(
            (a, b) =>
              sort.sign *
                (sort.head === "System"
                  ? byName(titleOf(a), titleOf(b))
                  : sort.head === "Größe"
                    ? (a.new_bytes ?? 0) - (b.new_bytes ?? 0)
                    : a.time - b.time) || b.time - a.time,
          )
      }
      empty={
        state || store ? "Keine Treffer." : "Noch keine Backups vorhanden."
      }
      tools={
        <>
          <select
            aria-label="Prüfstatus"
            value={state}
            onChange={(e) => filter({ status: e.target.value })}
          >
            <option value="">Alle Backups</option>
            <option value="keep">Dauerhaft aufbewahrt</option>
            <option value="open">Nicht geprüft</option>
            <option value="bad">Beschädigt</option>
          </select>
          {(d.stores.length > 1 || store > 0) && (
            <select
              aria-label="Speicherziel"
              value={store || ""}
              onChange={(e) =>
                go("Backups", e.target.value && storeTab(+e.target.value), true)
              }
            >
              <option value="">Alle Speicherziele</option>
              {d.stores.map((v) => (
                <option key={v.id} value={v.id}>
                  {v.name}
                </option>
              ))}
            </select>
          )}
        </>
      }
      row={(s) => (
        <tr key={s.id}>
          <td>
            <Two
              a={
                <button onClick={() => open({ name: "snapshot", snapshot: s })}>
                  {name(s)}
                </button>
              }
              b={[s.vms?.length && s.hostname, s.note]
                .filter(Boolean)
                .join(" · ")}
            />
          </td>
          <td>{date(s.time)}</td>
          <td>{size(s.new_bytes ?? 0)}</td>
          <td>
            <Verified s={s} />
          </td>
          <td>
            <Menu
              label={"Aktionen " + titleOf(s) + " " + date(s.time)}
              items={items(s)}
            />
          </td>
        </tr>
      )}
    />
  );
}
export function SnapshotDetails({ snapshot }: { snapshot: Snapshot }) {
  const { d, open, can } = useApp();
  const items = useSnapshotActions();
  const s = d.snapshots?.find((x) => x.id === snapshot.id) ?? snapshot;
  return (
    <Modal side title={titleOf(s)}>
      <div className="summary">
        <Verified s={s} />
        <Menu
          label={"Weitere Aktionen " + titleOf(s)}
          items={items(s).slice(1)}
        />
      </div>
      {can("files") && (
        <div className="actions left">
          <button
            className="primary"
            onClick={() => open({ name: "restore", snapshot: s })}
          >
            Wiederherstellen
          </button>
        </div>
      )}
      {!!s.verified && !s.verify_ok && s.verify_msg && (
        <Note tone="bad">{s.verify_msg}</Note>
      )}
      <Facts
        rows={[
          !!s.vms?.length && ["Host", s.hostname],
          (s.vms?.length ?? 0) > 2 && ["VMs", s.vms!.join(", ")],
          !!s.note && ["Notiz", s.note],
          ["Zeitpunkt", date(s.time)],
          ["Art", kinds[s.kind] ?? s.kind],
          ["Größe", size(s.new_bytes ?? 0)],
          [
            s.kind === "vm" ? "Größe der Platten" : "Größe der Dateien",
            size(s.bytes),
          ],
          ["Auftrag", s.plan_name],
          !!s.verified && ["Zuletzt geprüft", date(s.verified)],
          !!s.verify_ok && !!s.verify_msg && ["Ergebnis", s.verify_msg],
          !!s.keep && ["Aufbewahrung", "Dauerhaft"],
          locked(s) && ["Löschen gesperrt bis", date(s.locked_until!)],
        ]}
      />
    </Modal>
  );
}
export function NoteDialog({ snapshot: s }: { snapshot: Snapshot }) {
  const { act } = useApp();
  return (
    <Modal title="Notiz zum Backup">
      <p>
        {titleOf(s)} · {date(s.time)}
      </p>
      <Form label="Speichern" submit={({ note }) => act.note(s, note)}>
        <Field label="Notiz">
          <input
            name="note"
            defaultValue={s.note}
            maxLength={200}
            autoFocus
            autoComplete="off"
          />
        </Field>
      </Form>
    </Modal>
  );
}
