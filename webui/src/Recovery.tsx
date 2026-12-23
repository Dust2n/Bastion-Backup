import { useState } from "react";
import {
  Download,
  FileDown,
  History,
  Lock,
  LockOpen,
  ShieldCheck,
  Trash2,
} from "lucide-react";
import { server } from "./api";
import { useApp, useQuick } from "./app";
import { csv, date, kinds, now, size, title, type Snapshot } from "./model";
import { Verified } from "./Restore";
import { Facts, List, Menu, Modal, Note, Tabs, Two } from "./ui";

export const recoveryTabs = ["Sicherungsstände", "Durchgeführt"];
export default function Recovery({ tab }: { tab: string }) {
  const { go, open, can } = useApp();
  return (
    <section className="panel list">
      <h2>
        Wiederherstellung
        <div className="tools">
          {can("admin") && (
            <button onClick={() => open({ name: "import" })}>
              Datei importieren …
            </button>
          )}
          {can("files") && (
            <button
              className="primary"
              onClick={() => open({ name: "restore" })}
            >
              Wiederherstellen …
            </button>
          )}
        </div>
      </h2>
      <Tabs
        tabs={recoveryTabs}
        tab={tab}
        go={(t) => go("Wiederherstellung", t)}
      />
      {tab === "Durchgeführt" ? (
        <Done key={tab} />
      ) : (
        <Snapshots key="Sicherungsstände" />
      )}
    </section>
  );
}
const locked = (s: Snapshot) => (s.locked_until ?? 0) > now();
function useSnapshotActions() {
  const { d, act, open, can } = useApp();
  const approval = d.user.delete_approval;
  const run = useQuick();
  const remove = (s: Snapshot) =>
    open({
      name: "confirm",
      title: approval ? "Löschung beantragen" : "Sicherung löschen",
      text: approval
        ? `Löschung der Sicherung von ${s.hostname} vom ${date(s.time)} beantragen? Ein zweiter Administrator muss zustimmen.`
        : `Sicherung von ${s.hostname} vom ${date(s.time)} endgültig löschen? Sie lässt sich danach nicht wiederherstellen.`,
      label: approval ? "Löschung beantragen" : "Endgültig löschen",
      danger: true,
      run: () => act.drop(s),
    });
  return (s: Snapshot) => [
    can("files") && {
      name: "Wiederherstellen …",
      icon: History,
      run: () => open({ name: "restore", snapshot: s }),
    },
    can("files") && {
      name: "Integrität prüfen",
      icon: ShieldCheck,
      run: () => void run(() => act.verify(s)),
    },
    can("restore") && {
      name: "Exportieren …",
      icon: FileDown,
      run: () => open({ name: "export", snapshot: s }),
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
function Snapshots() {
  const { d, open } = useApp();
  const items = useSnapshotActions();
  const [state, filter] = useState("");
  const list = (d.snapshots ?? []).filter(
    (s) =>
      !state ||
      (state === "keep"
        ? s.keep
        : state === "bad"
          ? !!s.verified && !s.verify_ok
          : !s.verified),
  );
  return (
    <List
      heads={["System", "Zeitpunkt", "Größe", "Prüfung", "Aktionen"]}
      find={(q) =>
        list.filter((s) =>
          (s.hostname + " " + s.plan_name).toLowerCase().includes(q),
        )
      }
      empty="Noch keine Sicherungen vorhanden."
      tools={
        <select
          aria-label="Prüfstatus"
          value={state}
          onChange={(e) => filter(e.target.value)}
        >
          <option value="">Alle Sicherungen</option>
          <option value="keep">Dauerhaft aufbewahrt</option>
          <option value="open">Nicht geprüft</option>
          <option value="bad">Beschädigt</option>
        </select>
      }
      row={(s) => (
        <tr key={s.id}>
          <td>
            <button onClick={() => open({ name: "snapshot", snapshot: s })}>
              {s.hostname}
            </button>
          </td>
          <td>{date(s.time)}</td>
          <td>{size(s.bytes)}</td>
          <td>
            <Verified s={s} />
          </td>
          <td>
            <Menu
              label={"Aktionen " + s.hostname + " " + date(s.time)}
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
    <Modal side title={s.hostname}>
      <div className="summary">
        <Verified s={s} />
        <Menu
          label={"Weitere Aktionen " + s.hostname}
          items={items(s).slice(1)}
        />
      </div>
      {can("files") && (
        <div className="actions left">
          <button
            className="primary"
            onClick={() => open({ name: "restore", snapshot: s })}
          >
            Wiederherstellen …
          </button>
        </div>
      )}
      {!!s.verified && !s.verify_ok && s.verify_msg && (
        <Note tone="bad">{s.verify_msg}</Note>
      )}
      <Facts
        rows={[
          ["Zeitpunkt", date(s.time)],
          ["Art", kinds[s.kind] ?? s.kind],
          ["Größe", size(s.bytes)],
          ["Auftrag", s.plan_name],
          !!s.verified && ["Zuletzt geprüft", date(s.verified)],
          !!s.keep && ["Aufbewahrung", "Dauerhaft"],
          locked(s) && ["Löschen gesperrt bis", date(s.locked_until!)],
        ]}
      />
    </Modal>
  );
}
function Done() {
  const { d } = useApp();
  const list = d.restores ?? [];
  const save = () =>
    csv("wiederherstellungen.csv", [
      [
        "Zeit",
        "Art",
        "Quelle",
        "Ziel",
        "Sicherungsstand",
        "Benutzer",
        "Ergebnis",
      ],
      ...list.map((r) => [
        new Date(r.time * 1000).toISOString(),
        title(r),
        r.source,
        r.target_host,
        r.snapshot_time ? new Date(r.snapshot_time * 1000).toISOString() : "",
        r.user,
        r.message,
      ]),
    ]);
  return (
    <List
      heads={["Zeitpunkt", "Art", "Quelle", "Ziel", "Ergebnis"]}
      find={(q) =>
        list.filter((r) =>
          [r.source, r.target_host, r.user, r.message, title(r)]
            .join(" ")
            .toLowerCase()
            .includes(q),
        )
      }
      empty="Noch keine Wiederherstellung durchgeführt."
      tools={
        server ? (
          <a className="button end" href="/api/restores.csv" download>
            <Download /> CSV exportieren
          </a>
        ) : (
          <button className="end" disabled={!list.length} onClick={save}>
            <Download /> CSV exportieren
          </button>
        )
      }
      row={(r) => (
        <tr key={r.id}>
          <td>
            <Two a={date(r.time)} b={r.user} />
          </td>
          <td>{title(r)}</td>
          <td>
            <Two
              a={<b>{r.source}</b>}
              b={r.snapshot_time ? "Stand " + date(r.snapshot_time) : ""}
            />
          </td>
          <td>{r.target_host}</td>
          <td>{r.message || "–"}</td>
        </tr>
      )}
    />
  );
}
