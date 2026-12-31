import { useEffect, useRef, useState } from "react";
import {
  ArrowRightLeft,
  FolderSearch,
  Pencil,
  PlugZap,
  Star,
  Trash2,
} from "lucide-react";
import { server } from "./api";
import { useApp, useQuick } from "./app";
import { DiskSetup, StoreDisks, TargetSetup, type Setup } from "./Disks";
import {
  kinds,
  number,
  share,
  size,
  used,
  warnAt,
  type Data,
  type Portal,
  type Volume,
  byName,
} from "./model";
import {
  Actions,
  Bar,
  Choice,
  Facts,
  Field,
  Form,
  List,
  Menu,
  Modal,
  Note,
  Online,
  Two,
  useSort,
} from "./ui";
import { storeTab } from "./Backups";

function plansOn(d: Data, store: Volume) {
  const fallback = d.stores.find((s) => s.is_default) ?? d.stores[0];
  return d.plans.filter(
    (p) => (p.plan.storage_id || fallback?.id) === store.id,
  );
}
function useStoreActions() {
  const { d, act, can, open, go } = useApp();
  const run = useQuick();
  const admin = can("admin");
  return (v: Volume) => [
    {
      name: "Verbindung testen",
      icon: PlugZap,
      run: () => void run(() => act.test(v)),
    },
    {
      name: "Backups anzeigen",
      icon: FolderSearch,
      run: () => go("Backups", storeTab(v.id)),
    },
    admin && {
      name: "Bearbeiten",
      icon: Pencil,
      run: () => open({ name: "store", store: v }),
    },
    admin && {
      name: "Als Standard festlegen",
      icon: Star,
      off: v.is_default && "Ist bereits Standard",
      run: () => void run(() => act.standard(v)),
    },
    admin && {
      name: "Backups verschieben",
      icon: ArrowRightLeft,
      off:
        d.stores.length < 2
          ? "Kein weiteres Speicherziel"
          : !plansOn(d, v).length &&
            !v.unplanned &&
            "Kein Auftrag verwendet dieses Speicherziel",
      run: () => open({ name: "move", store: v }),
    },
    admin && {
      name: "Entfernen",
      icon: Trash2,
      danger: true,
      off: v.is_default
        ? "Das Standardziel kann nicht entfernt werden"
        : v.snapshots > 0 && "Enthält noch Backups",
      run: () =>
        open({
          name: "confirm",
          title: "Speicherziel entfernen",
          text: `${v.name} aus Bastion Backup entfernen? Die Dateien ${v.kind === "disk" ? "auf den Festplatten" : v.kind === "iscsi" ? "auf dem NAS" : "unter " + v.path} bleiben erhalten.`,
          label: "Entfernen",
          danger: true,
          run: () => act.removeStore(v),
        }),
    },
  ];
}
const occupied = (v: Volume) => {
  const u = used(v);
  return u === null ? "–" : size(u) + " von " + size(v.total);
};
export default function Storage() {
  const { d, can, open } = useApp();
  const items = useStoreActions();
  const sort = useSort("Name", {
    Name: 1,
    Belegung: -1,
    Backups: -1,
    Status: 1,
  });
  // Ohne Angabe zur Belegung steht ein Ziel wie ein leeres
  const value = (v: Volume) =>
    sort.head === "Belegung"
      ? (share(v) ?? -1)
      : sort.head === "Backups"
        ? v.snapshots
        : +!v.online;
  return (
    <section className="panel list">
      <Actions>
        {can("admin") && (
          <button className="primary" onClick={() => open({ name: "store" })}>
            Speicherziel hinzufügen
          </button>
        )}
      </Actions>
      <List
        sort={sort}
        heads={["Name", "Belegung", "Backups", "Status", "Aktionen"]}
        find={(q) =>
          d.stores
            .filter((v) => (v.name + " " + v.path).toLowerCase().includes(q))
            .sort((a, b) => {
              const names = byName(a.name, b.name);
              return sort.head === "Name"
                ? sort.sign * names
                : sort.sign * (value(a) - value(b)) || names;
            })
        }
        empty="Noch kein Speicherziel eingerichtet."
        row={(v) => (
          <tr key={v.id}>
            <td>
              <Two
                a={
                  <button onClick={() => open({ name: "volume", id: v.id })}>
                    {v.name}
                  </button>
                }
                b={v.is_default ? "Standard" : ""}
              />
            </td>
            <td className="progress">
              {used(v) === null ? (
                "–"
              ) : (
                <div>
                  <Bar value={share(v)!} warn={warnAt(v)} />
                  <span>{occupied(v)}</span>
                </div>
              )}
            </td>
            <td>{number(v.snapshots)}</td>
            <td>
              <Online on={v.online} />
            </td>
            <td>
              <Menu label={"Aktionen " + v.name} items={items(v)} />
            </td>
          </tr>
        )}
      />
    </section>
  );
}
export function StoreDetails({ id }: { id: number }) {
  const { d } = useApp();
  const items = useStoreActions();
  const v = d.stores.find((x) => x.id === id);
  if (!v)
    return (
      <Modal side title="Speicherziel">
        <p>Dieses Speicherziel ist nicht mehr vorhanden.</p>
      </Modal>
    );
  return (
    <Modal side title={v.name}>
      <div className="summary">
        <Online on={v.online} />
        <Menu label={"Weitere Aktionen " + v.name} items={items(v)} />
      </div>
      {v.error && <Note tone="bad">{v.error}</Note>}
      <Facts
        rows={[
          ["Typ", kinds[v.kind] ?? v.kind],
          v.kind !== "disk" && [v.kind === "iscsi" ? "Ziel" : "Pfad", v.path],
          [
            "Frei",
            used(v) === null ? "–" : size(v.free) + " von " + size(v.total),
          ],
          ["Warnung ab", warnAt(v) + " %"],
          ["Backups", number(v.snapshots)],
          !!v.is_default && ["Verwendung", "Standard für neue Aufträge"],
        ]}
      />
      {server && <StoreDisks store={v} />}
    </Modal>
  );
}
const types = [
  ...(server ? [["disk", "Festplatten", "Eingebaute Platten einrichten"]] : []),
  ["local", "Ordner", "Bereits eingehängt"],
  ["smb", "SMB/CIFS", "Windows-Freigabe"],
  ["nfs", "NFS", "Netzwerkfreigabe"],
  ...(server ? [["iscsi", "iSCSI", "Laufwerk auf einem NAS"]] : []),
];
export function StoreDialog({ store }: { store?: Volume }) {
  const { act } = useApp();
  const [kind, pick] = useState(store?.kind ?? "local"),
    [path, write] = useState(store?.path ?? ""),
    [browsing, browse] = useState(false),
    [setup, prepare] = useState<Setup>();
  const target = useRef<Portal>(undefined);
  const disk = ["disk", "iscsi"].includes(kind);
  return (
    <Modal
      title={store ? store.name + " bearbeiten" : "Speicherziel hinzufügen"}
    >
      <Form
        label={
          store
            ? "Speichern"
            : disk && !setup?.path
              ? "Einrichten"
              : "Hinzufügen"
        }
        off={disk && !store && !setup}
        submit={(f) =>
          disk && !store && !setup?.path
            ? act.setupDisks(f.name, setup!).then((done) => {
                target.current = undefined;
                return done;
              })
            : act.saveStore({
                id: store?.id,
                name: f.name,
                kind: setup?.path ? "local" : kind,
                path: setup?.path ?? path.trim(),
                username: f.username ?? "",
                password: f.password ?? "",
                warn: Number(f.warn) || 85,
              })
        }
      >
        {!store && (
          <div className="grid three">
            {types.map(([key, name, hint]) => (
              <Choice
                key={key}
                on={kind === key}
                title={name}
                hint={hint}
                pick={() => {
                  pick(key);
                  write("");
                  prepare(undefined);
                }}
              />
            ))}
          </div>
        )}
        <Field label="Name">
          <input
            name="name"
            required
            maxLength={80}
            defaultValue={store?.name}
            placeholder="NAS 01"
          />
        </Field>
        {!store && kind === "disk" && <DiskSetup change={prepare} />}
        {!store && kind === "iscsi" && (
          <TargetSetup change={prepare} open={target} />
        )}
        {!disk && (
          <Field
            label={kind === "local" ? "Pfad auf dem Server" : "Netzwerkpfad"}
            hint={
              store && server
                ? "Der Pfad lässt sich nachträglich nicht ändern."
                : undefined
            }
          >
            <span className="join">
              <input
                name="path"
                required
                disabled={!!store && server}
                value={path}
                onChange={(e) => write(e.target.value)}
                placeholder={
                  { local: "/mnt/backup", smb: "\\\\nas01\\backup" }[kind] ??
                  "nas01:/volume1/backup"
                }
              />
              {server && !store && kind === "local" && (
                <button type="button" onClick={() => browse(!browsing)}>
                  Durchsuchen
                </button>
              )}
            </span>
          </Field>
        )}
        {browsing && kind === "local" && <Folders path={path} pick={write} />}
        {kind === "smb" && (!store || server) && (
          <div className="grid">
            <Field label="Benutzer">
              <input
                name="username"
                autoComplete="off"
                defaultValue={store?.username}
              />
            </Field>
            <Field label="Passwort">
              <input
                name="password"
                type="password"
                autoComplete="new-password"
                placeholder={store && "Unverändert"}
              />
            </Field>
          </div>
        )}
        {!server && (
          <Field label="Warnen ab Belegung (%)">
            <input
              name="warn"
              type="number"
              min={1}
              max={100}
              defaultValue={store?.warn ?? 85}
              required
            />
          </Field>
        )}
      </Form>
    </Modal>
  );
}
function Folders({ path, pick }: { path: string; pick: (p: string) => void }) {
  const { act } = useApp();
  const [data, load] = useState<Awaited<ReturnType<typeof act.browse>>>(),
    [error, fail] = useState("");
  async function show(p: string) {
    fail("");
    try {
      const r = await act.browse(p);
      load(r);
      if (p) pick(r.path);
    } catch (e) {
      fail((e as Error).message);
    }
  }
  useEffect(() => {
    void show(path.startsWith("/") ? path : "");
  }, []);
  return (
    <div className="folders">
      {error && <Note tone="bad">{error}</Note>}
      {data?.path && (
        <button type="button" onClick={() => show(data.parent ?? "")}>
          ↑ Übergeordneter Ordner
        </button>
      )}
      {data?.entries.map((e) => (
        <button type="button" key={e.path} onClick={() => show(e.path)}>
          {e.name}
        </button>
      ))}
      {data && !data.entries.length && <p>Keine Unterordner</p>}
    </div>
  );
}
export function MoveDialog({ store }: { store: Volume }) {
  const { d, act } = useApp();
  const plans = plansOn(d, store);
  const others = d.stores.filter((s) => s.id !== store.id);
  // Backups ohne Auftrag verschiebt der Server nur gesammelt
  const loose = !!store.unplanned;
  return (
    <Modal title="Backups verschieben">
      <Form
        label="Verschieben"
        off={!plans.length && !loose}
        submit={(f) =>
          act.move(
            plans.find((p) => String(p.plan.id) === f.plan)?.plan ?? null,
            Number(f.to),
          )
        }
      >
        <Field label={"Backups auf " + store.name}>
          <select name="plan">
            {plans.map(({ plan }) => (
              <option key={plan.id} value={plan.id}>
                {plan.name}
              </option>
            ))}
            {loose && <option value="0">Backups ohne Auftrag</option>}
          </select>
        </Field>
        <Field label="Neues Speicherziel">
          <select name="to">
            {others.map((s) => (
              <option key={s.id} value={s.id} disabled={!s.online}>
                {s.name} · {size(s.free)} frei
              </option>
            ))}
          </select>
        </Field>
        {!plans.length && !loose ? (
          <Note>Kein Auftrag verwendet dieses Speicherziel.</Note>
        ) : (
          <Note>
            Der Auftrag sichert künftig auf das neue Ziel. Vorhandene Backups
            werden im Hintergrund übertragen.
          </Note>
        )}
      </Form>
    </Modal>
  );
}
