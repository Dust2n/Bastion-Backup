import { useEffect, useState } from "react";
import { request, server, upload } from "./api";
import { useApp, useRun } from "./app";
import { date, size } from "./model";
import { Facts, Field, Note } from "./ui";

type State = {
  version: string;
  obstacle?: string | null;
  running: boolean;
  uploaded?: { version: string; sha256: string; size: number } | null;
  last?: {
    ok: boolean;
    from: string;
    to: string;
    time: number;
    message: string;
  } | null;
};
const example = { version: "9.9.9", sha256: "0".repeat(64), size: 15e6 };

export default function ServerUpdate() {
  const { d, open, can } = useApp();
  const { busy, error, run } = useRun();
  const [state, set] = useState<State>({
      version: d.user.version ?? "",
      running: false,
    }),
    [percent, sent] = useState(0),
    [waiting, wait] = useState(false),
    [problem, report] = useState("");
  const load = async () => {
    if (!server) return;
    const now = await request<State>("server-update");
    set(now);
    return now;
  };
  useEffect(() => {
    load()
      .then((now) => now?.running && wait(true))
      .catch((e) => report(e.message));
  }, []);
  // Der Server startet dabei neu und antwortet eine Weile nicht
  useEffect(() => {
    if (!waiting) return;
    const timer = setInterval(async () => {
      const now = await load().catch(() => undefined);
      if (!now || now.running || !now.last) return;
      // Die neue Version bringt ihre eigene Oberfläche mit
      if (now.last.ok) return location.reload();
      wait(false);
    }, 2000);
    return () => clearInterval(timer);
  }, [waiting]);

  const { uploaded, last } = state;
  if (state.obstacle) return <Note>{state.obstacle}</Note>;
  if (waiting)
    return (
      <Note>
        <b>Update läuft</b>
        <br />
        Der Server startet dabei neu. Diese Seite lädt danach von selbst neu.
      </Note>
    );
  return (
    <>
      {last && (
        <Note tone={last.ok ? "info" : "bad"}>
          <b>
            {last.ok
              ? `Server auf ${last.to} aktualisiert`
              : `Update auf ${last.to} gescheitert`}
          </b>
          <br />
          {date(last.time)}
          {last.message && " · " + last.message}
        </Note>
      )}
      {!can("super") ? (
        <p>Ein Server-Update spielt nur ein Superadministrator ein.</p>
      ) : uploaded ? (
        <>
          <Facts
            rows={[
              ["Neue Version", uploaded.version],
              ["Größe", size(uploaded.size)],
              [
                "SHA-256",
                <code className="wrap" key="sha256">
                  {uploaded.sha256}
                </code>,
              ],
            ]}
          />
          <p>
            Die Prüfsumme muss mit der in SHA256SUMS.txt beim Download
            übereinstimmen.
          </p>
          <div className="actions left">
            <button
              disabled={busy}
              onClick={() =>
                run(async () => {
                  if (server) await request("server-update", "DELETE");
                  set({ ...state, uploaded: null });
                })
              }
            >
              Verwerfen
            </button>
            <button
              className="primary"
              disabled={busy}
              onClick={() =>
                open({
                  name: "confirm",
                  title: "Server aktualisieren",
                  text: `Von ${state.version} auf ${uploaded.version} aktualisieren? Der Server ist kurz nicht erreichbar. Startet die neue Version nicht, kommt die alte mit allen Daten zurück.`,
                  label: "Aktualisieren",
                  run: async () => {
                    if (!server) return "Demo · Keine Installation";
                    await request("server-update/install", "POST", {
                      sha256: uploaded.sha256,
                    });
                    wait(true);
                    return "Update gestartet";
                  },
                })
              }
            >
              Server aktualisieren
            </button>
          </div>
        </>
      ) : (
        <div className="grid">
          <Field
            label="Server-Update (.deb)"
            hint={busy ? `Wird übertragen: ${percent} %` : undefined}
          >
            <input
              type="file"
              accept=".deb"
              disabled={busy}
              onChange={(e) => {
                const file = e.target.files?.[0];
                e.target.value = "";
                if (!file) return;
                sent(0);
                void run(async () => {
                  if (!server) return set({ ...state, uploaded: example });
                  await upload("server-update", file, "", sent);
                  await load();
                });
              }}
            />
          </Field>
        </div>
      )}
      {(error || problem) && <Note tone="bad">{error || problem}</Note>}
    </>
  );
}
