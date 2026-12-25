import { useEffect, useState } from "react";
import { Ban, Download, Gauge, Pause, Play, RotateCcw } from "lucide-react";
import { server } from "./api";
import { useApp, useRun } from "./app";
import {
  csv,
  date,
  duration,
  isActive,
  machine,
  now,
  number,
  planOf,
  size,
  storeOf,
  title,
  type Data,
  type Job,
} from "./model";
import {
  Bar,
  Facts,
  Field,
  Form,
  List,
  Menu,
  Modal,
  Note,
  Status,
  Tabs,
  Two,
} from "./ui";

const elapsed = (j: Job) =>
  j.started ? (j.finished || now()) - j.started : undefined;
function useJobActions() {
  const { act, can, open, notify } = useApp();
  const { run, error, busy } = useRun();
  useEffect(() => {
    if (error) notify(error);
  }, [error]);
  const items = (j: Job) => [
    can("operator") &&
      ["running", "paused"].includes(j.status) && {
        name: j.status === "paused" ? "Fortsetzen" : "Pausieren",
        icon: j.status === "paused" ? Play : Pause,
        off: server && "Im Server noch nicht verfügbar",
        run: () => void run(() => act.pause(j)),
      },
    can("operator") &&
      ["running", "paused"].includes(j.status) && {
        name: "Bandbreite ändern",
        icon: Gauge,
        off: server && "Im Server noch nicht verfügbar",
        run: () => open({ name: "limit", job: j }),
      },
    can("operator") &&
      j.type === "backup" &&
      j.status === "failed" &&
      !j.retry_id && {
        name: "Wiederholen",
        icon: RotateCcw,
        run: () => void run(() => act.retry(j)),
      },
    can(j.type.startsWith("restore_") ? "files" : "operator") &&
      ["running", "paused", "queued", "waiting"].includes(j.status) && {
        name: "Abbrechen",
        icon: Ban,
        danger: true,
        off: j.cancel && "Abbruch läuft",
        run: () =>
          open({
            name: "confirm",
            title: "Vorgang abbrechen",
            text: `${title(j)} für ${machine(j)} abbrechen? Bereits übertragene Daten ergeben keinen Backup-Stand.`,
            label: "Vorgang abbrechen",
            danger: true,
            run: () => act.cancel(j),
          }),
      },
  ];
  return { items, busy };
}
export const activityTabs = ["Laufend", "Verlauf"];
export default function Activities({ tab }: { tab: string }) {
  const { go } = useApp();
  return (
    <section className="panel list">
      <Tabs tabs={activityTabs} tab={tab} go={(t) => go("Aktivitäten", t)} />
      {tab === "Verlauf" ? <Past key={tab} /> : <Running key="Laufend" />}
    </section>
  );
}
const label = (j: Job) => j.plan_name || title(j);
function Running() {
  const { d, open } = useApp();
  const { items } = useJobActions();
  return (
    <List
      heads={["Vorgang", "System", "Fortschritt", "Restzeit", "Aktionen"]}
      find={(q) =>
        d.jobs.filter((j) =>
          [j.plan_name, title(j), machine(j)]
            .join(" ")
            .toLowerCase()
            .includes(q),
        )
      }
      empty="Zurzeit läuft kein Vorgang."
      row={(j) => (
        <tr key={j.id}>
          <td>
            <Two
              a={
                <button onClick={() => open({ name: "job", id: j.id })}>
                  {label(j)}
                </button>
              }
              b={j.plan_name ? title(j) : ""}
            />
          </td>
          <td>{machine(j)}</td>
          <td className="progress">
            {j.cancel ? (
              "Wird abgebrochen"
            ) : j.status === "running" ? (
              <Progress j={j} />
            ) : (
              <Status s={j.status} />
            )}
          </td>
          <td>{j.eta && j.status === "running" ? duration(j.eta) : "–"}</td>
          <td>
            <Menu
              label={"Aktionen " + machine(j) + " " + j.id}
              items={items(j)}
            />
          </td>
        </tr>
      )}
    />
  );
}
const Progress = ({ j }: { j: Job }) => (
  <div>
    <Bar value={j.percent} />
    <b>{Math.round(j.percent)} %</b>
  </div>
);
// Was gerade gelesen wird: Ordner und Dateiname, gekürzt wird der Ordner
function Current({ text }: { text: string }) {
  const cut = text.lastIndexOf("/") + 1;
  return (
    <p className="current" title={text}>
      <span>{text.slice(0, cut) || text}</span>
      {cut > 0 && <span>{text.slice(cut)}</span>}
    </p>
  );
}
// Der Server führt nur erfolgreiche Wiederherstellungen im Nachweis. Diese
// stehen dort, fehlgeschlagene und abgebrochene bleiben im Verlauf sichtbar
const recorded = (j: Job) =>
  j.status === "success" &&
  ["restore_files", "restore_image", "restore_vm", "test_vm"].includes(j.type);
// Kleine Sicherungen melden keinen Zwischenstand: Größe aus dem Ergebnis
const bytesOf = (d: Data, j: Job) =>
  j.bytes || d.snapshots?.find((x) => x.id === j.snapshot_id)?.bytes;
function Past() {
  const { d, open } = useApp();
  const { items } = useJobActions();
  const [state, filter] = useState("");
  const list = (d.history ?? []).filter(
    (j) => !isActive(j) && !recorded(j) && (!state || j.status === state),
  );
  const save = () => {
    const sizes = new Map(d.snapshots?.map((x) => [x.id, x.bytes]));
    csv("verlauf.csv", [
      [
        "System",
        "Auftrag",
        "Status",
        "Start",
        "Dauer (s)",
        "Bytes",
        "Meldung",
        "Art",
      ],
      ...list.map((j) => [
        machine(j),
        j.plan_name ?? "",
        j.status,
        j.started ? new Date(j.started * 1000).toISOString() : "",
        j.started && j.finished ? j.finished - j.started : "",
        j.bytes || (sizes.get(j.snapshot_id ?? "") ?? ""),
        j.message ?? "",
        title(j),
      ]),
    ]);
  };
  return (
    <List
      heads={["System", "Vorgang", "Ergebnis", "Start", "Aktionen"]}
      find={(q) =>
        list.filter((j) =>
          (machine(j) + " " + label(j)).toLowerCase().includes(q),
        )
      }
      empty="Noch keine abgeschlossenen Vorgänge."
      tools={
        <>
          <select
            aria-label="Status"
            value={state}
            onChange={(e) => filter(e.target.value)}
          >
            <option value="">Alle Ergebnisse</option>
            <option value="success">Erfolgreich</option>
            <option value="failed">Fehlgeschlagen</option>
            <option value="canceled">Abgebrochen</option>
          </select>
          <button className="end" disabled={!list.length} onClick={save}>
            <Download /> CSV exportieren
          </button>
        </>
      }
      row={(j) => (
        <tr key={j.id}>
          <td>
            <button onClick={() => open({ name: "job", id: j.id })}>
              {machine(j)}
            </button>
          </td>
          <td>{label(j)}</td>
          <td>
            <Status s={j.status} />
          </td>
          <td>{date(j.started || j.created)}</td>
          <td>
            <Menu
              label={"Aktionen " + machine(j) + " " + j.id}
              items={items(j)}
            />
          </td>
        </tr>
      )}
    />
  );
}
export function JobDetails({ id }: { id: number }) {
  const { d, act } = useApp();
  const { items } = useJobActions();
  const [full, load] = useState<Job>();
  const [error, fail] = useState("");
  const known = [
    ...d.jobs,
    ...(d.history ?? []),
    ...(d.summary.recent ?? []),
  ].find((j) => j.id === id);
  useEffect(() => {
    let closed = false;
    act
      .log(known ?? ({ id } as Job))
      .then((j) => !closed && load(j))
      .catch((e: Error) => !closed && fail(e.message));
    return () => {
      closed = true;
    };
  }, [id, known?.status]);
  const j = known ?? (full?.type ? full : undefined);
  if (!j)
    return (
      <Modal side title="Vorgang">
        {error ? <Note tone="bad">{error}</Note> : <p>Wird geladen …</p>}
      </Modal>
    );
  const store =
    j.type === "backup" && storeOf(d, planOf(d, j.plan_id)?.storage_id)?.name;
  const actions = items(j).filter((i) => !!i);
  return (
    <Modal side title={title(j)}>
      <h3>{machine(j)}</h3>
      <Status s={j.status} />
      {["running", "paused"].includes(j.status) && (
        <>
          <div className="progress large">
            <Progress j={j} />
          </div>
          <Current text={j.message ?? ""} />
        </>
      )}
      {j.message && !["running", "paused"].includes(j.status) && (
        <Note tone={j.status === "failed" ? "bad" : "info"}>{j.message}</Note>
      )}
      <Facts
        rows={[
          !!j.plan_name && ["Auftrag", j.plan_name],
          !!store && ["Speicherziel", store],
          [
            "Datenmenge",
            isActive(j)
              ? j.total
                ? size(j.bytes ?? 0) + " von " + size(j.total)
                : ""
              : size(bytesOf(d, j)),
          ],
          !!j.speed && ["Tempo", size(j.speed) + "/s"],
          !!j.limit && ["Bandbreite", "max. " + number(j.limit) + " Mbit/s"],
          ["Start", date(j.started || j.created)],
          !!j.finished && ["Ende", date(j.finished)],
          ["Laufzeit", duration(elapsed(j))],
          !!j.eta && ["Restzeit", duration(j.eta)],
          ["Ausgelöst von", j.created_by],
        ]}
      />
      {actions.length > 0 && (
        <div className="actions left">
          {actions.map((i) => (
            <button
              key={i.name}
              disabled={!!i.off}
              title={i.off || undefined}
              className={i.danger ? "danger" : undefined}
              onClick={i.run}
            >
              {i.name}
            </button>
          ))}
        </div>
      )}
      <h4>Protokoll</h4>
      {error ? (
        <Note tone="bad">{error}</Note>
      ) : (
        <pre>{full ? full.log || "Keine Einträge" : "Wird geladen …"}</pre>
      )}
    </Modal>
  );
}
export function LimitDialog({ job }: { job: Job }) {
  const { act } = useApp();
  return (
    <Modal title="Bandbreite ändern">
      <Form
        label="Übernehmen"
        submit={(f) => act.limit(job, Number(f.limit) || 0)}
      >
        <p>
          {title(job)} · {machine(job)}
        </p>
        <Field label="Höchstens (Mbit/s)" hint="0 = unbegrenzt">
          <input
            name="limit"
            type="number"
            min={0}
            max={100000}
            defaultValue={job.limit ?? 0}
            required
          />
        </Field>
      </Form>
    </Modal>
  );
}
