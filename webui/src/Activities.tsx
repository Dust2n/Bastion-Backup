import { useEffect, useState } from "react";
import { Ban, Download, Gauge, Pause, Play, RotateCcw } from "lucide-react";
import { server } from "./api";
import { useApp, useRun } from "./app";
import {
  csv,
  date,
  duration,
  gigabytes,
  isActive,
  machine,
  model,
  now,
  number,
  planOf,
  size,
  storeOf,
  title,
  type Data,
  type Hardware,
  type Job,
  type Restore,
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
// Ältere Agents und kurze Vorgänge kennen weder Pause noch Bandbreite
const adjustable = (j: Job) =>
  ["running", "paused"].includes(j.status) && (!server || !!j.control);
const mbit = (j: Job) =>
  j.kbps ? Math.max(1, Math.round((j.kbps * 8.192) / 1000)) : 0;
function useJobActions() {
  const { act, can, open, notify } = useApp();
  const { run, error, busy } = useRun();
  useEffect(() => {
    if (error) notify(error);
  }, [error]);
  const items = (j: Job) => [
    can("operator") &&
      adjustable(j) && {
        name: j.status === "paused" ? "Fortsetzen" : "Pausieren",
        icon: j.status === "paused" ? Play : Pause,
        run: () => void run(() => act.pause(j)),
      },
    can("operator") &&
      adjustable(j) &&
      !["verify", "storage_check"].includes(j.type) && {
        name: "Bandbreite ändern",
        icon: Gauge,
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
            text:
              `${title(j)} für ${machine(j)} abbrechen?` +
              (j.type === "backup"
                ? " Bereits übertragene Daten ergeben keinen Backup-Stand."
                : ""),
            label: "Vorgang abbrechen",
            back: "Nicht abbrechen",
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
// In der Leiste oben: was gerade läuft, sonst der jüngste Vorgang
export function Latest() {
  const { d, open } = useApp();
  const j =
    d.jobs.find((x) => ["running", "paused"].includes(x.status)) ??
    d.jobs[0] ??
    d.latest;
  if (!j) return null;
  const name = title(j) + " · " + machine(j);
  return (
    <button
      className="latest"
      title={name}
      onClick={() => open({ name: "job", id: j.id })}
    >
      <span>{name}</span>
      <small>
        <Status s={j.status} />
        {j.status === "running"
          ? Math.round(j.percent) + " %"
          : !isActive(j) && date(j.finished)}
      </small>
    </button>
  );
}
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
// Datenmenge und Tempo stehen schon in der Tabelle
const step = (j: Job) =>
  (j.message ?? "")
    .split(" · ")
    .filter(
      (x) =>
        !(j.total && /^[\d.,]+ [KMGT]?i?B von [\d.,]+ [KMGT]?i?B$/.test(x)) &&
        !(j.speed && /^[\d.,]+ [KMGT]?i?B\/s$/.test(x)),
    )
    .join(" · ");
// Was gerade gelesen wird: Ordner und Dateiname, gekürzt wird der Ordner
function Current({ text }: { text: string }) {
  const cut = text.lastIndexOf("/") + 1;
  if (!text) return null;
  return (
    <p className="current" title={text}>
      <span>{text.slice(0, cut) || text}</span>
      {cut > 0 && <span>{text.slice(cut)}</span>}
    </p>
  );
}
const kindsOf: Record<string, (j: Job) => boolean> = {
  Backups: (j) => j.type === "backup",
  Wiederherstellungen: (j) => j.type.startsWith("restore_"),
  Prüfungen: (j) => ["verify", "test_vm", "storage_check"].includes(j.type),
};
// Kleine Sicherungen melden keinen Zwischenstand: Größe aus dem Ergebnis
const bytesOf = (d: Data, j: Job) =>
  j.bytes || d.snapshots?.find((x) => x.id === j.snapshot_id)?.bytes;
// Wohin auf dem Zielrechner
const place = (r: Restore) =>
  (r.report?.target ?? "").replace(/^.*PhysicalDrive(\d+)$/, "Datenträger $1");
const route = (r?: Restore) =>
  r
    ? [
        r.source + " → " + r.target_host,
        r.type !== "restore_files" && model(r.report?.hardware),
      ]
        .filter(Boolean)
        .join(" · ")
    : "";
// Protokoll einer Wiederherstellung: Quelle und Ziel nebeneinander
function Record({ r }: { r: Restore }) {
  const { report = {}, source_info: from } = r;
  const boot = report.first_boot;
  const host = (h?: { name?: string; kind?: string }) =>
    h?.name && [h.name, h.kind].filter(Boolean).join(" · ");
  const machine = (h: Hardware = {}) => [
    model(h),
    h.serial,
    h.cpu,
    h.memory && number(gigabytes(h.memory), 0) + " GB",
    h.disks
      ?.map((x) => [x.model || x.name, x.size && size(x.size)])
      .map((x) => x.filter(Boolean).join(", "))
      .join(" · "),
  ];
  const source = [r.source, r.source_os, host(from?.host)].concat(
    machine(from?.hardware) as string[],
  );
  const target = [
    r.target_host,
    r.type === "restore_files" ? report.environment : boot?.environment,
    host(report.host),
  ].concat(machine(report.hardware) as string[]);
  const names = [
    "System",
    "Betriebssystem",
    "Host",
    "Modell",
    "Seriennummer",
    "Prozessor",
    "Arbeitsspeicher",
    "Datenträger",
  ];
  return (
    <>
      <h4>Quelle und Ziel</h4>
      <table className="compare">
        <thead>
          <tr>
            <td />
            <th scope="col">Quelle</th>
            <th scope="col">Ziel</th>
          </tr>
        </thead>
        <tbody>
          {names.map(
            (name, i) =>
              (source[i] || target[i]) && (
                <tr key={name}>
                  <th scope="row">{name}</th>
                  <td>{source[i]}</td>
                  <td>{target[i]}</td>
                </tr>
              ),
          )}
        </tbody>
      </table>
      <Facts
        rows={[
          !!r.snapshot_time && ["Backup-Stand", date(r.snapshot_time)],
          ["Inhalt", report.items?.join(", ")],
          ["Zielort", place(r)],
          !!boot && [
            "Erster Start",
            date(boot.time) + (boot.guessed ? " (vermutet)" : ""),
          ],
        ]}
      />
      {from?.current && (
        <p className="hint">
          Die Hardware der Quelle ist der Stand bei der Wiederherstellung, das
          Backup enthält dazu keine Angabe.
        </p>
      )}
    </>
  );
}
function Past() {
  const { d, open } = useApp();
  const { items } = useJobActions();
  const [state, filter] = useState(""),
    [kind, sort] = useState("");
  const list = (d.history ?? []).filter(
    (j) =>
      !isActive(j) &&
      (!state || j.status === state) &&
      (!kind || kindsOf[kind](j)),
  );
  const records = new Map(d.restores?.map((r) => [r.job_id, r]));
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
        "Quelle",
        "Backup-Stand",
        "Ziel",
        "Ziel-Hardware",
        "Ziel-Seriennummer",
        "Quell-Hardware",
        "Quell-Seriennummer",
        "Inhalt",
        "Erster Start",
        "Benutzer",
      ],
      ...list.map((j) => {
        const r = records.get(j.id);
        const target = r?.report?.hardware;
        const origin = r?.source_info?.hardware;
        const boot = r?.report?.first_boot;
        return [
          machine(j),
          j.plan_name ?? "",
          j.status,
          j.started ? new Date(j.started * 1000).toISOString() : "",
          j.started && j.finished ? j.finished - j.started : "",
          j.bytes || (sizes.get(j.snapshot_id ?? "") ?? ""),
          j.message ?? "",
          title(j),
          r?.source ?? "",
          r?.snapshot_time
            ? new Date(r.snapshot_time * 1000).toISOString()
            : "",
          r ? [r.target_host, place(r)].filter(Boolean).join(" · ") : "",
          model(target),
          target?.serial ?? "",
          model(origin),
          origin?.serial ?? "",
          r?.report?.items?.join(", ") ?? "",
          boot ? new Date(boot.time * 1000).toISOString() : "",
          j.created_by ?? "",
        ];
      }),
    ]);
  };
  return (
    <List
      heads={["System", "Vorgang", "Ergebnis", "Start", "Aktionen"]}
      find={(q) =>
        list.filter((j) =>
          [machine(j), label(j), route(records.get(j.id))]
            .join(" ")
            .toLowerCase()
            .includes(q),
        )
      }
      empty={
        kind || state
          ? "Keine Treffer."
          : "Noch keine abgeschlossenen Vorgänge."
      }
      tools={
        <>
          <select
            aria-label="Art"
            value={kind}
            onChange={(e) => sort(e.target.value)}
          >
            <option value="">Alle Vorgänge</option>
            {Object.keys(kindsOf).map((k) => (
              <option key={k}>{k}</option>
            ))}
          </select>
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
          <td>
            <Two a={label(j)} b={route(records.get(j.id))} />
          </td>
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
  const record =
    full?.restore ?? d.restores?.find((r) => r.job_id === id && !isActive(j));
  return (
    <Modal side title={title(j)}>
      <h3>{machine(j)}</h3>
      <Status s={j.status} />
      {["running", "paused"].includes(j.status) && (
        <>
          <div className="progress large">
            <Progress j={j} />
          </div>
          <Current text={step(j)} />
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
          !!j.kbps && ["Bandbreite", "max. " + number(mbit(j)) + " Mbit/s"],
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
      {record && <Record r={record} />}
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
            defaultValue={mbit(job)}
            required
          />
        </Field>
      </Form>
    </Modal>
  );
}
