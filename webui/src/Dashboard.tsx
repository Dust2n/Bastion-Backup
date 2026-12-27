import { useState } from "react";
import { useApp } from "./app";
import { Health } from "./Disks";
import { Infrastructure } from "./Infrastructure";
import Load from "./Load";
import { number, share, size, used, warnAt, type Day } from "./model";
import { Bar, State } from "./ui";

export default function Dashboard() {
  return (
    <div className="dashboard">
      <Infrastructure />
      <Usage />
      <History />
      <Load />
      <Health />
    </div>
  );
}
function Usage() {
  const { d, open } = useApp();
  return (
    <section className="panel">
      <h2>Speicherbelegung</h2>
      <div className="disks">
        {d.stores.map((s) => {
          const u = used(s);
          return (
            <button
              key={s.id}
              className="disk"
              onClick={() => open({ name: "volume", id: s.id })}
            >
              <span>{s.name}</span>
              <small>
                {u !== null
                  ? size(u) + " von " + size(s.total)
                  : s.online
                    ? "Keine Daten"
                    : "Offline"}
              </small>
              <Bar value={share(s) ?? 0} warn={warnAt(s)} />
            </button>
          );
        })}
        {!d.stores.length && <p>Keine Speicherziele eingerichtet.</p>}
      </div>
    </section>
  );
}
const full = (day: string) =>
  new Date(day + "T12:00").toLocaleDateString("de-DE", {
    weekday: "short",
    day: "2-digit",
    month: "2-digit",
  });
// Zwei Reihen mit gemeinsamer Zeitachse, damit wenige Fehler neben vielen
// Erfolgen sichtbar bleiben und nicht allein die Farbe unterscheidet
function History() {
  const { d } = useApp();
  const [at, hover] = useState<number>();
  const days = d.days ?? [];
  const sum = (value: (x: Day) => number) =>
    days.reduce((n, x) => n + value(x), 0);
  const ok = (x: Day) => x.ok,
    failed = (x: Day) => x.failed;
  const day = at === undefined ? undefined : days[at];
  const row = (tone: "ok" | "bad", value: (x: Day) => number) => {
    const max = Math.max(1, ...days.map(value));
    return (
      <div className={"plot " + tone} aria-hidden="true">
        {days.map((x, i) => (
          <span
            key={x.day}
            data-on={i === at || undefined}
            onMouseEnter={() => hover(i)}
          >
            <i
              style={{
                height: value(x)
                  ? Math.max(4, (100 * value(x)) / max) + "%"
                  : 0,
              }}
            />
          </span>
        ))}
      </div>
    );
  };
  return (
    <section className="panel">
      <h2>
        Backups
        <small>{day ? full(day.day) : "Letzte 30 Tage"}</small>
      </h2>
      {d.days && !sum((x) => x.ok + x.failed) ? (
        <p>In den letzten 30 Tagen lief kein Backup.</p>
      ) : (
        <figure className="columns" onMouseLeave={() => hover(undefined)}>
          <figcaption>
            <State tone="ok">
              {number(day ? day.ok : sum(ok))} erfolgreich
            </State>
            <State tone="bad">
              {number(day ? day.failed : sum(failed))} fehlgeschlagen
            </State>
          </figcaption>
          {row("ok", ok)}
          {row("bad", failed)}
          <div className="scale" aria-hidden="true">
            <span>{days[0] && full(days[0].day)}</span>
            <span>{days.length > 1 && full(days[days.length - 1].day)}</span>
          </div>
          <div className="hidden">
            <table>
              <caption>Backups je Tag</caption>
              <thead>
                <tr>
                  <th>Tag</th>
                  <th>Erfolgreich</th>
                  <th>Fehlgeschlagen</th>
                </tr>
              </thead>
              <tbody>
                {days.map((x) => (
                  <tr key={x.day}>
                    <td>{full(x.day)}</td>
                    <td>{number(x.ok)}</td>
                    <td>{number(x.failed)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </figure>
      )}
    </section>
  );
}
