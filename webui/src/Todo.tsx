import { alerts } from "./Alerts";
import { useApp } from "./app";
import { dueSince, imageable } from "./inventory";
import { date, now, type Data } from "./model";
import { State } from "./ui";

// Der Server meldet nur Systeme mit Agent ohne aktuelle Sicherung. Für die
// Aussage über alle Systeme zählen hier auch die VMs
function covered(d: Data) {
  const list = d.agents.filter(imageable);
  return (
    list.length > 0 &&
    list.every(
      (a) => (a.last_backup ?? 0) > (dueSince(d, a) || now() - 3 * 86400),
    )
  );
}
export default function Todo() {
  const { d, go } = useApp();
  const list = alerts(d);
  return (
    <div className="scroll blocks">
      <section className="block">
        <h3>Zu erledigen</h3>
        {list.length ? (
          <ul className="rows alerts">
            {list.map((a) => (
              <li key={a.id}>
                <button onClick={() => go(...a.page)}>
                  <State tone={a.tone}>{a.text}</State>
                  {a.detail && <small>{a.detail}</small>}
                </button>
              </li>
            ))}
          </ul>
        ) : (
          <State tone={d.last ? "ok" : "off"}>
            {!d.last
              ? "Noch kein Backup vorhanden"
              : covered(d)
                ? "Alle Systeme gesichert"
                : "Keine offenen Meldungen"}
          </State>
        )}
        {d.last > 0 && <p>Letztes erfolgreiches Backup: {date(d.last)}</p>}
      </section>
    </div>
  );
}
