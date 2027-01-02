import { useState } from "react";
import { useApp } from "./app";
import { bareMetal, isOffline, nodesOf } from "./inventory";
import { number, type Agent } from "./model";
import { PlatformLabel, platformName } from "./Platform";
import { State } from "./ui";

type Group = {
  key: string;
  name: string;
  platform: string;
  cluster: boolean;
  hosts: Agent[];
  // Öffnet die Zeile: der Host selbst oder sein vCenter
  system: Agent;
};
// Je Cluster eine Zeile, Hosts ohne Cluster stehen einzeln. VMs zählen nicht
function groups(agents: Agent[]) {
  const result = new Map<string, Group>();
  // Ein vCenter steht mit seinen ESXi-Hosts da
  const all = agents.flatMap((system) => {
    const nodes = nodesOf(system);
    return (nodes.length ? nodes : [system]).map((a) => ({ a, system }));
  });
  for (const { a, system } of all) {
    if (
      system.removed ||
      a.parentId ||
      a.removed ||
      a.imported ||
      a.machine_type === "vm" ||
      (!a.hypervisor && !a.proxy && !a.cluster_id)
    )
      continue;
    const platform = platformName(a);
    const id = a.cluster_id?.trim();
    const key = JSON.stringify([platform, id || null, id ? null : a.id]);
    const group = result.get(key) ?? {
      key,
      platform,
      cluster: !!id,
      name: id ? a.cluster_name?.trim() || id : a.hostname,
      hosts: [],
      system,
    };
    group.hosts.push(a);
    result.set(key, group);
  }
  return [...result.values()].sort(
    (a, b) =>
      Number(b.cluster) - Number(a.cluster) ||
      a.name.localeCompare(b.name, "de", { numeric: true }),
  );
}
function condition({ cluster, hosts }: Group): ["ok" | "bad", string] {
  const online = hosts.filter((a) => a.online).length;
  const tone = online === hosts.length ? "ok" : "bad";
  if (!cluster) return [tone, online ? "Online" : "Offline"];
  return [
    tone,
    tone === "ok"
      ? online + (online === 1 ? " Node online" : " Nodes online")
      : online + " von " + hosts.length + " Nodes online",
  ];
}
export function Infrastructure() {
  const { d, go, open } = useApp();
  const [all, expand] = useState(false);
  const list = groups(d.agents);
  const metal = d.agents.filter(bareMetal);
  const metalOnline = metal.filter((a) => a.online).length;
  // Gestörtes darf nicht hinter „Weitere anzeigen“ verschwinden
  const sorted = [...list].sort(
    (a, b) =>
      Number(condition(b)[0] === "bad") - Number(condition(a)[0] === "bad"),
  );
  const shown = all ? sorted : sorted.slice(0, 5);
  return (
    <section className="panel">
      <h2>Infrastruktur</h2>
      {list.length || metal.length ? (
        <ul className="rows nodes">
          {shown.map((g) => {
            const [tone, text] = condition(g);
            return (
              <li key={g.key}>
                <button
                  title={g.platform}
                  onClick={() =>
                    g.cluster
                      ? go("Systeme")
                      : open({ name: "system", agent: g.system })
                  }
                >
                  <PlatformLabel name={g.platform} label={g.name} />
                  <State tone={tone}>{text}</State>
                </button>
              </li>
            );
          })}
          {metal.length > 0 && (
            <li>
              <button onClick={() => go("Systeme", "Bare Metal")}>
                <PlatformLabel name="Bare Metal" />
                {/* Ein Laptop unterwegs ist keine Störung */}
                <State tone={metal.some(isOffline) ? "bad" : "ok"}>
                  {metalOnline < metal.length && number(metalOnline) + " von "}
                  {number(metal.length)}
                  {metal.length === 1
                    ? " System online"
                    : metalOnline < metal.length
                      ? " Systemen online"
                      : " Systeme online"}
                </State>
              </button>
            </li>
          )}
        </ul>
      ) : (
        <p>Noch kein Cluster, Node oder Bare-Metal-System hinzugefügt.</p>
      )}
      {list.length > shown.length && (
        <button className="more" onClick={() => expand(true)}>
          Weitere anzeigen ({list.length - shown.length})
        </button>
      )}
    </section>
  );
}
