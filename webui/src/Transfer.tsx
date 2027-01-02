import { useEffect, useState } from "react";
import { server } from "./api";
import { useApp, useRun } from "./app";
import type { Volumes } from "./actions";
import { date, distinct, size, type Snapshot } from "./model";
import { Check, Field, Form, Modal, Note } from "./ui";

// Eine Sicherung als Datei: für Rechner ohne Verbindung zum
// Server, für einen anderen Server oder zum Weglegen
const least = 12;
export function ExportDialog({ snapshot: s }: { snapshot: Snapshot }) {
  const { act, can } = useApp();
  const { run, error } = useRun();
  const [vms, know] = useState<Volumes>(),
    [folder, store] = useState(false),
    [locked, lock] = useState(true);
  const vm = s.kind === "vm";
  useEffect(() => {
    if (vm) void run(async () => know(await act.volumes(s)));
  }, []);
  return (
    <Modal title="Backup exportieren">
      <Form
        label="Exportieren"
        off={vm && !vms}
        submit={async (f) => {
          if (locked && f.password !== f.password2)
            throw Error("Die Passwörter stimmen nicht überein.");
          return act.exportFile(s, {
            passphrase: locked ? f.password : "",
            open: !locked,
            volume: f.volume ?? "",
            folder: folder ? f.folder : "",
          });
        }}
      >
        <p>
          {s.hostname}, {date(s.time)}, {size(s.bytes)} vor der Komprimierung
        </p>
        {error && <Note tone="bad">{error}</Note>}
        {vm && (
          <Field label="Umfang">
            <select name="volume">
              <option value="">Alle VMs dieses Backups</option>
              {vms?.map((v) => (
                <option key={v.key} value={v.key}>
                  {v.key} ({size(v.bytes)})
                </option>
              ))}
            </select>
          </Field>
        )}
        {can("admin") && (
          <Field label="Ziel">
            <select
              value={folder ? "folder" : ""}
              onChange={(e) => store(!!e.target.value)}
            >
              <option value="">Mit dem Browser herunterladen</option>
              <option value="folder">In einen Ordner des Servers</option>
            </select>
          </Field>
        )}
        {folder && (
          <Field
            label="Ordner auf dem Server"
            hint="Zum Beispiel eine USB-Platte am Server. Der Ordner muss vorhanden sein."
          >
            <input name="folder" required />
          </Field>
        )}
        <Check checked={locked} onChange={(e) => lock(e.target.checked)}>
          Mit Passwort schützen
        </Check>
        {locked && (
          <>
            <Field label="Passwort" hint={`Mindestens ${least} Zeichen`}>
              <input
                name="password"
                type="password"
                minLength={least}
                required
                autoComplete="new-password"
              />
            </Field>
            <Field label="Passwort wiederholen">
              <input
                name="password2"
                type="password"
                minLength={least}
                required
                autoComplete="new-password"
              />
            </Field>
          </>
        )}
        <Note tone="warn">
          {locked
            ? "Ohne dieses Passwort lässt sich die Datei nicht wiederherstellen."
            : "Jeder, der die Datei bekommt, kann alle Daten darin lesen, auch gespeicherte Anmeldungen und Schlüssel."}
        </Note>
      </Form>
    </Modal>
  );
}
const tools = {
  windows: {
    file: "windows-amd64/bastion-agent.exe",
    text: ".\\bastion-agent.exe backup-file --to E:\\",
  },
  linux: {
    file: "linux-amd64/bastion-agent",
    text: "sudo sh -c 'chmod +x bastion-agent && ./bastion-agent backup-file --to /mnt/usb'",
  },
};
export function ImportDialog() {
  const { d, act } = useApp();
  const [remote, choose] = useState(false),
    [file, pick] = useState<File>(),
    [percent, show] = useState(-1),
    [os, turn] = useState<keyof typeof tools>("windows");
  return (
    <Modal title="Exportdatei importieren">
      <Form
        label="Importieren"
        submit={async (f) => {
          show(-1);
          return act.importFile(
            remote ? f.path : file!,
            f.password,
            f.target,
            show,
          );
        }}
      >
        <Field label="Quelle">
          <select
            value={remote ? "path" : ""}
            onChange={(e) => choose(!!e.target.value)}
          >
            <option value="">Datei von diesem Computer</option>
            <option value="path">Datei auf dem Server</option>
          </select>
        </Field>
        {remote ? (
          <Field label="Pfad auf dem Server">
            <input name="path" required />
          </Field>
        ) : (
          <Field label="Exportdatei">
            <input
              type="file"
              accept=".bastion"
              required
              onChange={(e) => pick(e.target.files?.[0])}
            />
          </Field>
        )}
        <Field
          label="Passwort der Datei"
          hint="Leer lassen, wenn sie ohne Passwort gesichert wurde"
        >
          <input name="password" type="password" autoComplete="off" />
        </Field>
        <Field label="System">
          <select name="target">
            <option value="">Automatisch zuordnen</option>
            {d.agents
              .filter((a) => !a.parentId)
              .map((a) => (
                <option key={a.id} value={a.id}>
                  {distinct(a, d.agents)}
                </option>
              ))}
          </select>
        </Field>
        {percent >= 0 && (
          <Note>
            {percent} % übertragen. Dieses Browserfenster bitte geöffnet lassen.
          </Note>
        )}
      </Form>
      <details className="offline">
        <summary>Rechner ohne Verbindung zum Server sichern</summary>
        <p>
          Programm auf einen Datenträger mit NTFS oder exFAT kopieren und auf
          dem Rechner{" "}
          {os === "windows"
            ? "in einer PowerShell als Administrator"
            : "im Terminal"}{" "}
          ausführen. Die entstandene Datei hier importieren.
        </p>
        <Field label="Betriebssystem">
          <select
            value={os}
            onChange={(e) => turn(e.target.value as keyof typeof tools)}
          >
            <option value="windows">Windows</option>
            <option value="linux">Linux</option>
          </select>
        </Field>
        <pre className="command">{tools[os].text}</pre>
        {server && (
          <a className="button" href={"/dl/agents/" + tools[os].file} download>
            Programm herunterladen
          </a>
        )}
      </details>
    </Modal>
  );
}
