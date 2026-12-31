import { useState } from "react";
import { CirclePlay, Pause, Pencil, Play, Trash2 } from "lucide-react";
import { useApp, useQuick } from "./app";
import { keeps, starts } from "./JobWizard";
import { byName, date, kinds, number, storeOf, type PlanRow } from "./model";
import { startsOn, weekdays } from "./schedule";
import { Actions, Facts, List, Menu, Modal, State, Tabs, useSort } from "./ui";

export const planTabs = ["Liste", "Zeitplan"];
export default function Plans({ tab }: { tab: string }) {
  const { go, open, can } = useApp();
  return (
    <section className="panel list">
      <Actions>
        {can("admin") && (
          <button className="primary" onClick={() => open({ name: "plan" })}>
            Auftrag erstellen
          </button>
        )}
      </Actions>
      <Tabs tabs={planTabs} tab={tab} go={(t) => go("Aufträge", t, true)} />
      {tab === "Zeitplan" ? <Calendar /> : <PlanList />}
    </section>
  );
}
// `next` liefert der Server je nach Stand als Text oder als Zeitstempel
const upcoming = (n: PlanRow["next"]) =>
  typeof n === "number" ? date(n) : n || "–";
function usePlanActions() {
  const { act, can, open } = useApp();
  const run = useQuick();
  return (r: PlanRow) => {
    const p = r.plan;
    return [
      can("operator") && {
        name: "Jetzt starten",
        icon: CirclePlay,
        run: () =>
          open({
            name: "confirm",
            title: "Auftrag starten",
            text: `„${p.name}“ jetzt für ${number(r.agents)} ${r.agents === 1 ? "System" : "Systeme"} starten?`,
            label: "Jetzt starten",
            run: () => act.runPlan(p),
          }),
      },
      can("admin") && {
        name: "Bearbeiten",
        icon: Pencil,
        run: () => open({ name: "plan", row: r }),
      },
      can("admin") && {
        name: p.enabled ? "Zeitplan anhalten" : "Zeitplan aktivieren",
        icon: p.enabled ? Pause : Play,
        run: () =>
          void run(async () => {
            await act.savePlan({ ...p, enabled: !p.enabled });
            return p.enabled ? "Zeitplan angehalten" : "Zeitplan aktiviert";
          }),
      },
      can("admin") && {
        name: "Löschen",
        icon: Trash2,
        danger: true,
        run: () =>
          open({
            name: "confirm",
            title: "Auftrag löschen",
            text: `„${p.name}“ löschen? Vorhandene Backups bleiben erhalten, bis du sie löschst.`,
            label: "Löschen",
            danger: true,
            run: () => act.deletePlan(p),
          }),
      },
    ];
  };
}
const Active = ({ on }: { on: boolean }) => (
  <State tone={on ? "ok" : "off"}>{on ? "Aktiv" : "Angehalten"}</State>
);
function PlanList() {
  const { d, open } = useApp();
  const items = usePlanActions();
  const sort = useSort("Name", { Name: 1, Systeme: -1, Status: 1 });
  return (
    <List
      sort={sort}
      heads={["Name", "Systeme", "Zeitplan", "Status", "Aktionen"]}
      find={(q) =>
        d.plans
          .filter((p) => p.plan.name.toLowerCase().includes(q))
          .sort((a, b) => {
            const names = byName(a.plan.name, b.plan.name);
            return sort.head === "Name"
              ? sort.sign * names
              : sort.sign *
                  (sort.head === "Systeme"
                    ? a.agents - b.agents
                    : +b.plan.enabled - +a.plan.enabled) || names;
          })
      }
      empty="Noch kein Auftrag angelegt."
      row={(r) => (
        <tr key={r.plan.id}>
          <td>
            <button onClick={() => open({ name: "planinfo", id: r.plan.id })}>
              {r.plan.name}
            </button>
          </td>
          <td>{number(r.agents)}</td>
          <td>{starts(r.plan, d.plans)}</td>
          <td>
            <Active on={r.plan.enabled} />
          </td>
          <td>
            <Menu label={"Aktionen " + r.plan.name} items={items(r)} />
          </td>
        </tr>
      )}
    />
  );
}
export function PlanDetails({ id }: { id: number }) {
  const { d } = useApp();
  const items = usePlanActions();
  const r = d.plans.find((x) => x.plan.id === id);
  if (!r)
    return (
      <Modal side title="Auftrag">
        <p>Dieser Auftrag ist nicht mehr vorhanden.</p>
      </Modal>
    );
  const p = r.plan;
  return (
    <Modal side title={p.name}>
      <div className="summary">
        <Active on={p.enabled} />
        <Menu label={"Weitere Aktionen " + p.name} items={items(r)} />
      </div>
      <Facts
        rows={[
          ["Art", kinds[p.kind] ?? p.kind],
          ["Systeme", number(r.agents)],
          ["Zeitplan", starts(p, d.plans)],
          p.enabled && ["Nächster Start", upcoming(r.next)],
          ["Aufbewahrung", keeps(p)],
          ["Speicherziel", storeOf(d, p.storage_id)?.name],
        ]}
      />
    </Modal>
  );
}
function Calendar() {
  const { d, open } = useApp();
  const [shift, move] = useState(0);
  const monday = new Date();
  monday.setHours(0, 0, 0, 0);
  monday.setDate(monday.getDate() - ((monday.getDay() + 6) % 7) + shift * 7);
  const days = Array.from({ length: 7 }, (_, i) => {
    const day = new Date(monday);
    day.setDate(monday.getDate() + i);
    return day;
  });
  const last = days[6];
  const short: Intl.DateTimeFormatOptions = {
    day: "2-digit",
    month: "2-digit",
  };
  const active = d.plans.filter((r) => r.plan.enabled);
  const today = new Date().toDateString();
  // Einmalige und nicht vorausberechenbare Pläne haben keinen festen Platz
  const loose = active.filter(
    (r) => r.plan.schedule && startsOn(r.plan.schedule, monday) === null,
  );
  return (
    <>
      <div className="tools">
        <button onClick={() => move(shift - 1)}>Vorherige Woche</button>
        <button disabled={!shift} onClick={() => move(0)}>
          Heute
        </button>
        <button onClick={() => move(shift + 1)}>Nächste Woche</button>
        <b>
          {days[0].toLocaleDateString(
            "de-DE",
            // Über den Jahreswechsel steht das Jahr an beiden Enden
            days[0].getFullYear() === last.getFullYear()
              ? short
              : { ...short, year: "numeric" },
          )}{" "}
          – {last.toLocaleDateString("de-DE", { ...short, year: "numeric" })}
        </b>
        {d.zone && <small>Serverzeit ({d.zone})</small>}
      </div>
      <div className="scroll">
        <div className="calendar">
          {days.map((day) => {
            const items = active
              .flatMap((r) => {
                const once = r.plan.extra?.once;
                const times = once
                  ? new Date(once).toDateString() === day.toDateString()
                    ? [once.slice(11, 16)]
                    : []
                  : (startsOn(r.plan.schedule, day) ?? []);
                return times.length > 4
                  ? [{ r, time: times.sort()[0], many: times.length }]
                  : times.map((time) => ({ r, time, many: 0 }));
              })
              .sort((a, b) => a.time.localeCompare(b.time));
            return (
              <section
                key={+day}
                aria-current={day.toDateString() === today ? "date" : undefined}
              >
                <h4>
                  {weekdays[day.getDay()]} {day.getDate()}.
                </h4>
                {items.map(({ r, time, many }) => (
                  <button
                    key={r.plan.id + time}
                    onClick={() => open({ name: "planinfo", id: r.plan.id })}
                  >
                    <b>{many ? "Ab " + time : time}</b>
                    {r.plan.name}
                    {many > 0 && <small>{many} Starts</small>}
                  </button>
                ))}
                {!items.length && <p>–</p>}
              </section>
            );
          })}
        </div>
        {loose.length > 0 && (
          <p>
            Eigener Zeitplan:{" "}
            {loose.map((r) => `${r.plan.name} (${r.plan.schedule})`).join(", ")}
          </p>
        )}
      </div>
    </>
  );
}
