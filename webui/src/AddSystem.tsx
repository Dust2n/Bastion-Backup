import { useEffect, useState } from "react";
import { ArrowLeft, Copy, Network } from "lucide-react";
import { ApiError, server } from "./api";
import { vmwareState } from "./actions";
import { useApp, useRun } from "./app";
import { distinct, type Agent, type VmwareHost } from "./model";
import { Check, Field, Form, Modal, Note } from "./ui";

const choices = [
  { name: "Windows", icon: "windows11", hint: "PowerShell", os: "Windows" },
  { name: "Linux", icon: "linux", hint: "Terminal", os: "Linux" },
  { name: "Windows GPO", icon: "", hint: "Gruppenrichtlinie", os: "Windows" },
  {
    name: "Proxmox",
    icon: "proxmox",
    hint: "Host oder Cluster",
    os: "Proxmox VE",
  },
  {
    name: "Hyper-V",
    icon: "hyperv",
    hint: "Host oder Cluster",
    os: "Windows Server",
  },
  {
    name: "VMware ESXi",
    icon: "esxi",
    hint: "Host oder vCenter",
    os: "VMware ESXi",
  },
];
export default function AddSystem() {
  const [index, pick] = useState(-1),
    [manual, setManual] = useState(false);
  const choice = choices[index];
  const back = () => pick(-1);
  const role = ["windows", "linux", "", "proxmox", "hyperv"][index];
  return (
    <Modal className="add-system" title={choice?.name ?? "System hinzufügen"}>
      {!choice ? (
        <>
          <p>Wie möchtest du das System anbinden?</p>
          <div className="choices">
            {choices.map((item, i) => (
              <button key={item.name} onClick={() => pick(i)}>
                {item.icon ? (
                  <img alt="" src={"/platforms/" + item.icon + ".svg"} />
                ) : (
                  <Network />
                )}
                <strong>{item.name}</strong>
                <small>{item.hint}</small>
              </button>
            ))}
          </div>
          {!server && (
            <p className="hint">
              Demomodus · Keine Verbindung zu echten Systemen
            </p>
          )}
        </>
      ) : !server ? (
        <Demo index={index} back={back} />
      ) : index === 5 ? (
        <Vmware back={back} />
      ) : role && !manual ? (
        <Remote role={role} back={back} manual={() => setManual(true)} />
      ) : (
        <Install index={index} back={role ? () => setManual(false) : back} />
      )}
    </Modal>
  );
}
const Back = ({ run }: { run: () => void }) => (
  <button type="button" onClick={run}>
    <ArrowLeft /> Zurück
  </button>
);
// Der Server meldet sich auf dem Rechner an und installiert dort den Agent
function Remote({
  role,
  back,
  manual,
}: {
  role: string;
  back: () => void;
  manual: () => void;
}) {
  const { act, go } = useApp();
  const { busy, error, run } = useRun();
  const [status, show] = useState(""),
    [unverified, ask] = useState(false);
  const windows = role === "windows" || role === "hyperv",
    host = role === "proxmox" || role === "hyperv";
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        const f = new FormData(e.currentTarget);
        show("Zugang wird geprüft");
        void run(
          () =>
            act
              .connect(
                {
                  role,
                  targets: String(f.get("host")).split(/[\s,;]+/),
                  user: String(f.get("user")).trim(),
                  password: String(f.get("password")),
                  unverified: f.get("unverified") === "on",
                },
                show,
              )
              .catch((e: unknown) => {
                if (e instanceof ApiError && e.status === 409) ask(true);
                throw e;
              }),
          () => go("Systeme"),
        );
      }}
    >
      <p>
        Der Backup-Server meldet sich einmal an und richtet alles ein. Das
        Passwort wird nicht gespeichert.
      </p>
      <Field
        label="Hostname oder IP-Adresse"
        hint={
          role === "hyperv"
            ? "Bei einem Cluster genügt sein Name"
            : host
              ? "Bei einem Cluster alle Hosts, mit Komma getrennt"
              : "Mehrere mit Komma trennen"
        }
      >
        <input name="host" required maxLength={3000} autoComplete="off" />
      </Field>
      <div className="grid">
        <Field label="Benutzer">
          <input
            name="user"
            required
            autoComplete="off"
            defaultValue={windows ? "Administrator" : "root"}
          />
        </Field>
        <Field label="Passwort">
          <input
            name="password"
            type="password"
            required
            autoComplete="new-password"
          />
        </Field>
      </div>
      {busy && <Note>{status}</Note>}
      {error && (
        <Note tone={unverified ? "warn" : "bad"}>
          <span className="lines">{error}</span>
        </Note>
      )}
      {unverified && (
        <Check name="unverified">
          Ich vertraue diesem Netz. Trotzdem verbinden
        </Check>
      )}
      <div className="tools">
        <Back run={back} />
        <button type="button" onClick={manual}>
          Mit Befehl installieren
        </button>
        <button className="primary" disabled={busy}>
          Verbinden
        </button>
      </div>
    </form>
  );
}
// Befehl und Installationscode stehen nur in diesem Fenster und werden
// nirgends im Browser gespeichert
function Install({ index, back }: { index: number; back: () => void }) {
  const { act, close, notify } = useApp();
  const { busy, error, run } = useRun();
  const [commands, show] = useState<Record<string, string>>();
  const linux = index === 1 || index === 3,
    gpo = index === 2;
  const command =
    commands &&
    (linux
      ? commands.linux
      : gpo
        ? commands.gpo
        : (commands.windows_download ?? commands.windows));
  // Ohne Agent-Datei auf dem Server gibt es nur den Befehl ohne Download
  const manual = !!commands && !linux && !gpo && !commands.windows_download;
  if (command)
    return (
      <div className="form">
        <p>
          {linux
            ? "Auf dem Zielsystem im Terminal ausführen:"
            : gpo
              ? "Agent-Datei auf eine Freigabe legen und diesen Befehl als Startskript der Gruppenrichtlinie eintragen. SERVER und Freigabe anpassen:"
              : manual
                ? "bastion-agent.exe auf das Zielsystem kopieren und dort als Administrator ausführen:"
                : "Auf dem Zielsystem in einer PowerShell als Administrator ausführen:"}
        </p>
        <pre className="command">{command}</pre>
        <Note tone="warn">
          Der Befehl enthält einen Installationscode. Nach dem Schließen wird er
          nicht mehr angezeigt.
        </Note>
        <div className="tools">
          <button
            type="button"
            onClick={() =>
              navigator.clipboard.writeText(command).then(
                () => notify("Befehl kopiert"),
                () => notify("Kopieren nicht möglich. Bitte markieren."),
              )
            }
          >
            <Copy /> Befehl kopieren
          </button>
          <button className="primary" onClick={close}>
            Fertig
          </button>
        </div>
      </div>
    );
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        const f = new FormData(e.currentTarget);
        void run(async () => {
          const r = await act.token(
            String(f.get("label")).trim(),
            Number(f.get("days")),
            Number(f.get("uses")),
          );
          show(r.commands);
        });
      }}
    >
      <p>
        {index === 3 || index === 4
          ? "Der Agent wird auf jedem Host des Clusters installiert und meldet Cluster und VMs selbst."
          : gpo
            ? "Verteilt den Agent über eine Gruppenrichtlinie an mehrere Rechner."
            : "Installiert den Agent mit einem Befehl auf dem Zielsystem."}
      </p>
      <Field label="Bezeichnung" hint="Erscheint nur im Protokoll">
        <input
          name="label"
          required
          maxLength={80}
          defaultValue={choices[index].name}
        />
      </Field>
      <div className="grid">
        <Field label="Gültig (Tage)">
          <input
            name="days"
            type="number"
            min={1}
            max={365}
            defaultValue={gpo ? 30 : 1}
            required
          />
        </Field>
        <Field label="Installationen" hint="0 = unbegrenzt">
          <input
            name="uses"
            type="number"
            min={0}
            max={10000}
            defaultValue={gpo ? 0 : 1}
            required
          />
        </Field>
      </div>
      {error && <Note tone="bad">{error}</Note>}
      <div className="tools">
        <Back run={back} />
        <button className="primary" disabled={busy}>
          Befehl erzeugen
        </button>
      </div>
    </form>
  );
}
function Vmware({ back }: { back: () => void }) {
  const { act, go, open } = useApp();
  const { busy, error, run } = useRun();
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        const f = new FormData(e.currentTarget);
        // Der Host ist schon angelegt. Nach einem Fehler geht es deshalb dort
        // weiter und nicht mit einem zweiten Versuch hier
        let failed: VmwareHost | undefined;
        void run(
          async () => {
            const row = await act.vmware(
              connection((k) => String(f.get(k) ?? "")),
            );
            if (row.attach_status !== "failed") return vmwareState(row);
            failed = row;
          },
          () =>
            failed
              ? open({
                  name: "connection",
                  agent: { id: failed.id, hostname: failed.name },
                })
              : go("Systeme"),
        );
      }}
    >
      <p>
        Der Backup-Server verbindet sich direkt mit dem Host. Dort muss nichts
        installiert werden.
      </p>
      <VmwareFields />
      {error && <Note tone="bad">{error}</Note>}
      <div className="tools">
        <Back run={back} />
        <button className="primary" disabled={busy}>
          Verbinden
        </button>
      </div>
    </form>
  );
}
// So nennt der Server sich selbst als Verbindung zu einem VMware-Host
const direct = "@server";
const connection = (read: (key: string) => string) => ({
  name: read("name").trim() || read("host").trim(),
  host: read("host").trim(),
  user: read("user").trim(),
  password: read("password"),
  proxy: read("proxy"),
});
function VmwareFields({ row }: { row?: VmwareHost }) {
  const { d } = useApp();
  const proxies = d.agents.filter(
    (a) => !a.parentId && !a.proxy && !a.imported && !/vmware/i.test(a.os),
  );
  return (
    <>
      <div className="grid">
        <Field label="ESXi-Host oder vCenter">
          <input
            name="host"
            required
            maxLength={200}
            autoComplete="off"
            defaultValue={row?.host}
          />
        </Field>
        <Field label="Name" hint="Leer lassen, um die Adresse zu verwenden">
          <input name="name" maxLength={80} defaultValue={row?.name} />
        </Field>
        <Field label="Benutzer">
          <input
            name="user"
            required
            autoComplete="off"
            defaultValue={row?.user ?? "root"}
          />
        </Field>
        <Field label="Passwort" hint={row && "Leer lassen, um es zu behalten."}>
          <input
            name="password"
            type="password"
            required={!row}
            autoComplete="new-password"
          />
        </Field>
      </div>
      <Field
        label="Verbindung über"
        hint="Einen Agent nur wählen, wenn der Server den Host nicht erreicht"
      >
        <select name="proxy" defaultValue={row?.proxy ?? direct}>
          <option value={direct}>Backup-Server (direkt)</option>
          {proxies.map((a) => (
            <option
              key={a.id}
              value={a.id}
              disabled={!a.online && a.id !== row?.proxy}
            >
              {distinct(a, d.agents)}
              {a.online ? "" : " (offline)"}
            </option>
          ))}
        </select>
      </Field>
    </>
  );
}
export function ConnectionDialog({
  agent,
}: {
  agent: Pick<Agent, "id" | "hostname">;
}) {
  const { act } = useApp();
  const [row, load] = useState<VmwareHost>(),
    [error, fail] = useState("");
  useEffect(() => {
    act.vmwareHost(agent.id).then(load, (e: Error) => fail(e.message));
  }, [agent.id]);
  return (
    <Modal title={"Verbindung zu " + agent.hostname}>
      {!row ? (
        error ? (
          <Note tone="bad">{error}</Note>
        ) : (
          <p>Wird geladen …</p>
        )
      ) : (
        <Form
          label="Speichern"
          submit={(f) =>
            act.connection(agent.id, {
              ...connection((k) => f[k] ?? ""),
              reset_thumbprint: f.reset === "on",
            })
          }
        >
          {row.attach_status === "failed" && (
            <Note tone="bad">{row.attach_message}</Note>
          )}
          <VmwareFields row={row} />
          <Check name="reset">
            Zertifikat des Hosts wurde erneuert (danach unter „Systeme“
            bestätigen)
          </Check>
        </Form>
      )}
    </Modal>
  );
}
function Demo({ index, back }: { index: number; back: () => void }) {
  const { d, act, go } = useApp();
  const { run } = useRun();
  const [cluster, group] = useState(false),
    [error, fail] = useState("");
  const choice = choices[index],
    hyper = index >= 3,
    gpo = index === 2;
  function submit(e: React.FormEvent<HTMLFormElement>) {
    e.preventDefault();
    const fields = new FormData(e.currentTarget);
    const read = (key: string) => String(fields.get(key) ?? "").trim();
    const names = read("host")
      .split(/[\n,;]+/)
      .map((x) => x.trim())
      .filter(Boolean);
    if (
      !names.length ||
      names.some((n) => n.length > 120 || /\s/.test(n)) ||
      (!gpo && !cluster && names.length > 1)
    )
      return fail("Bitte gültige Hostnamen oder IP-Adressen eingeben.");
    const known = new Set(d.agents.map((a) => a.hostname.toLowerCase()));
    for (const name of names) {
      if (known.has(name.toLowerCase()))
        return fail(name + " ist bereits vorhanden.");
      known.add(name.toLowerCase());
    }
    const clusterName = read("cluster");
    if (cluster && !clusterName)
      return fail("Bitte einen Clusternamen angeben.");
    const clusterId = cluster
      ? (d.agents.find(
          (a) => a.platform === choice.name && a.cluster_name === clusterName,
        )?.cluster_id ?? crypto.randomUUID())
      : undefined;
    const guests = Number(read("guests"));
    const entries: Agent[] = [];
    for (const hostname of names) {
      const id = crypto.randomUUID();
      const host: Agent = {
        id,
        hostname,
        os: choice.os,
        ips: [],
        platform: hyper ? choice.name : "Bare Metal",
        version: hyper ? "" : "Demo",
        online: true,
        hypervisor: hyper,
        cluster_id: clusterId,
        cluster_name: clusterName || undefined,
      };
      entries.push(host);
      for (let i = 1; i <= guests; i++) {
        const vm = hostname + "-VM" + String(i).padStart(2, "0");
        if (known.has(vm.toLowerCase()))
          return fail(vm + " ist bereits vorhanden.");
        known.add(vm.toLowerCase());
        entries.push({
          id: crypto.randomUUID(),
          parentId: id,
          hostname: vm,
          os: i % 2 ? "Debian 13" : "Windows Server 2025",
          ips: [],
          version: "",
          online: true,
          platform: choice.name,
          machine_type: "vm",
        });
      }
    }
    void run(
      () => act.addDemo(entries),
      () => go("Systeme"),
    );
  }
  return (
    <form onSubmit={submit}>
      <p>
        {hyper
          ? "Erfasse einen Host oder mehrere Hosts eines Clusters."
          : gpo
            ? "Verteilung des Windows-Agenten per PowerShell-Startskript über eine Gruppenrichtlinie."
            : "Installation des Agenten über " +
              choice.hint +
              " auf dem Zielsystem."}
      </p>
      {hyper && (
        <label>
          Anbindung
          <select
            value={cluster ? "cluster" : "host"}
            onChange={(e) => {
              group(e.target.value === "cluster");
              fail("");
            }}
          >
            <option value="host">Einzelner Host</option>
            <option value="cluster">
              {index === 5 ? "Cluster über vCenter" : "Cluster"}
            </option>
          </select>
        </label>
      )}
      {cluster && (
        <label>
          Clustername
          <input
            required
            name="cluster"
            maxLength={70}
            placeholder="Produktion"
          />
        </label>
      )}
      {cluster || gpo ? (
        <label>
          Hostnamen (ein Name pro Zeile)
          <textarea
            required
            name="host"
            maxLength={3000}
            rows={3}
            placeholder={"SRV-01\nSRV-02"}
          />
        </label>
      ) : (
        <label>
          Hostname oder IP-Adresse
          <input name="host" required maxLength={120} placeholder="SRV-01" />
        </label>
      )}
      {hyper && (
        <label>
          Beispiel-VMs pro Host
          <input
            name="guests"
            type="number"
            min={0}
            max={100}
            defaultValue={2}
            required
          />
        </label>
      )}
      <small>
        Nur Simulation. Es wird keine Software installiert. Einträge bleiben bis
        zum Neuladen erhalten.
      </small>
      {error && <Note tone="bad">{error}</Note>}
      <div className="tools">
        <Back run={back} />
        <button className="primary">
          {cluster
            ? "Demo-Cluster hinzufügen"
            : gpo
              ? "Verteilung simulieren"
              : "Demo-System hinzufügen"}
        </button>
      </div>
    </form>
  );
}
